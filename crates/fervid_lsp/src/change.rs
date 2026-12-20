use std::sync::Arc;

use crate::{
    offset_to_position,
    structs::{Backend, DocumentAnalysis, TextDocumentItem},
};
use fervid_core::{SfcDescriptor, compute_scope_id};
use fervid_parser::{ParseError, parse_sfc};
use fervid_transform::{ScriptComments, TransformSfcOptions, transform_sfc_with_script_comments};
use ropey::Rope;
use swc_core::common::{Span, Spanned};
use tokio::task;
use tower_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, Range};

pub async fn on_change<'a>(backend: &Backend, params: TextDocumentItem<'a>) {
    let uri_key = params.uri.to_string();

    // 1. Store rope immediately (fast path)
    let rope = Rope::from_str(params.text);
    backend.document_map.insert(uri_key.clone(), rope.clone());

    // 2. Parse SFC (sync) and publish diagnostics immediately
    let (sfc_opt, mut diagnostics) = parse(params.text, &rope);

    backend
        .client
        .publish_diagnostics(params.uri.clone(), diagnostics.clone(), params.version)
        .await;

    // 3.1. If parse failed, do NOT overwrite previous ast/analysis
    let Some((sfc, script_comments)) = sfc_opt else {
        return;
    };

    // 3.2. Store the initial unprocessed descriptor for finding cursor locations
    backend.ast_map.insert(uri_key.clone(), sfc.clone());

    // 4. Do SFC transformation in the background to not block CPU
    let client = backend.client.clone();
    let analysis_map = backend.analysis_map.clone();
    let version = params.version;
    let file_hash = compute_scope_id(params.text);

    task::spawn(async move {
        // TODO: Evaluate the use of `rayon` here - `transform_sfc` is already incredibly fast
        let transform_result = task::spawn_blocking(move || {
            let mut transform_errors = Vec::new();
            let transform_options = TransformSfcOptions {
                is_prod: true,
                is_ce: false,
                inline_template: sfc.script_setup.is_some(),
                props_destructure: fervid_transform::PropsDestructureConfig::True,
                scope_id: &file_hash,
                filename: &uri_key,
                transform_asset_urls: fervid_transform::TransformAssetUrlsConfig::Disabled,
                directive_transforms: Default::default(),
                node_transforms: Default::default(),
            };
            (
                transform_sfc_with_script_comments(
                    sfc,
                    transform_options,
                    script_comments,
                    &mut transform_errors,
                ),
                transform_errors,
            )
        })
        .await;

        let Ok((transform_result, transform_errors)) = transform_result else {
            // join error (panic inside blocking task)
            let _ = client
                .log_message(
                    tower_lsp::lsp_types::MessageType::ERROR,
                    "transform_sfc task panicked",
                )
                .await;
            return;
        };

        if !transform_errors.is_empty() {
            // Publishing replaces the previous diagnostics, including parser warnings
            diagnostics.extend(transform_errors.into_iter().filter_map(|error| {
                Some(Diagnostic {
                    range: span_to_range(error.span(), &rope)?,
                    severity: Some(DiagnosticSeverity::ERROR),
                    message: error.to_string(),
                    ..Diagnostic::default()
                })
            }));

            client
                .publish_diagnostics(params.uri.clone(), diagnostics, params.version)
                .await;
        }

        let analysis = DocumentAnalysis {
            version,
            bindings: Arc::new(transform_result.bindings_helper),
            template_block: transform_result.template_block,
        };

        analysis_map.insert(params.uri.to_string(), Arc::new(analysis));

        // backend.semantic_token_map
        //     .insert(params.uri.to_string(), semantic_tokens);
    });
}

fn parse(input: &str, rope: &Rope) -> (Option<(SfcDescriptor, ScriptComments)>, Vec<Diagnostic>) {
    let (descriptor, errors, warnings) = match parse_sfc(input) {
        Ok(parsed) => (
            Some((
                parsed.descriptor,
                parsed
                    .script_comments
                    .into_iter()
                    .map(|block| block.comments)
                    .collect(),
            )),
            Vec::new(),
            parsed.warnings,
        ),
        Err(mut failure) => {
            failure.diagnostics.extend(failure.stopped_by);
            (None, failure.diagnostics, failure.partial.warnings)
        }
    };

    let diagnostic = |error: ParseError, severity| {
        Some(Diagnostic {
            range: span_to_range(error.span, rope)?,
            severity: Some(severity),
            message: error.kind.to_string(),
            ..Diagnostic::default()
        })
    };
    let diagnostics = errors
        .into_iter()
        .filter_map(|error| diagnostic(error, DiagnosticSeverity::ERROR))
        .chain(
            warnings
                .into_iter()
                .filter_map(|warning| diagnostic(warning, DiagnosticSeverity::WARNING)),
        )
        .collect();
    (descriptor, diagnostics)
}

fn span_to_range(span: Span, rope: &Rope) -> Option<Range> {
    if span.is_dummy() {
        return Some(Range::default());
    }

    // `parse_sfc` uses one-based SWC byte positions
    Some(Range::new(
        offset_to_position(span.lo.0.checked_sub(1)? as usize, rope)?,
        offset_to_position(span.hi.0.checked_sub(1)? as usize, rope)?,
    ))
}

#[cfg(test)]
mod tests {
    use fervid_parser::ParseErrorKind;
    use tower_lsp::lsp_types::Position;

    use super::*;

    #[test]
    fn recoverable_error_uses_utf16_columns_and_blocks_transform() {
        let source = "<template>\n  😀<div v-html/>\n</template>";
        let (descriptor, errors) = parse(source, &Rope::from_str(source));
        assert!(descriptor.is_none());
        let [error] = errors.as_slice() else {
            panic!("expected one parser diagnostic, got {errors:?}");
        };
        assert_eq!(
            error.message,
            ParseErrorKind::DirectiveMissingValue.to_string()
        );
        assert_eq!(error.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            error.range,
            Range::new(Position::new(1, 9), Position::new(1, 15))
        );
    }

    #[test]
    fn warning_uses_utf16_columns_without_blocking_transform() {
        let source = "<template>\n  😀<div :id.typo=\"id\"/>\n</template>";
        let (descriptor, diagnostics) = parse(source, &Rope::from_str(source));
        assert!(descriptor.is_some());
        let [warning] = diagnostics.as_slice() else {
            panic!("expected one parser warning, got {diagnostics:?}");
        };
        assert_eq!(
            warning.message,
            ParseErrorKind::VBindUnknownModifier.to_string()
        );
        assert_eq!(warning.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(
            warning.range,
            Range::new(Position::new(1, 13), Position::new(1, 17))
        );
    }

    #[test]
    fn stopping_error_keeps_earlier_errors_and_warnings() {
        let source =
            "<template><div :id.typo=\"id\"/></template><template/><style lang=\"unfinished";
        let (descriptor, diagnostics) = parse(source, &Rope::from_str(source));
        assert!(descriptor.is_none());
        assert_eq!(
            diagnostics
                .into_iter()
                .map(|diagnostic| (diagnostic.message, diagnostic.severity))
                .collect::<Vec<_>>(),
            [
                (
                    ParseErrorKind::DuplicateTemplate.to_string(),
                    Some(DiagnosticSeverity::ERROR),
                ),
                (
                    ParseErrorKind::UnexpectedEof.to_string(),
                    Some(DiagnosticSeverity::ERROR),
                ),
                (
                    ParseErrorKind::VBindUnknownModifier.to_string(),
                    Some(DiagnosticSeverity::WARNING),
                ),
            ]
        );
    }
}
