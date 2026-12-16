use std::sync::Arc;

use crate::{
    offset_to_position,
    structs::{Backend, DocumentAnalysis, TextDocumentItem},
};
use fervid_core::{SfcDescriptor, compute_scope_id};
use fervid_parser::{ParseError, parse_sfc};
use fervid_transform::{TransformSfcOptions, transform_sfc};
use ropey::Rope;
use swc_core::common::{Span, Spanned};
use tokio::task;
use tower_lsp::lsp_types::{Diagnostic, Range};

pub async fn on_change<'a>(backend: &Backend, params: TextDocumentItem<'a>) {
    let uri_key = params.uri.to_string();

    // 1. Store rope immediately (fast path)
    let rope = Rope::from_str(params.text);
    backend.document_map.insert(uri_key.clone(), rope.clone());

    // 2. Parse SFC (sync) and publish diagnostics immediately
    let (sfc_opt, sfc_parsing_errors) = parse(params.text);

    let diagnostics = sfc_parsing_errors
        .into_iter()
        .filter_map(|parse_error| {
            Some(Diagnostic::new_simple(
                span_to_range(parse_error.span, &rope)?,
                parse_error.kind.to_string(),
            ))
        })
        .collect::<Vec<_>>();

    backend
        .client
        .publish_diagnostics(params.uri.clone(), diagnostics, params.version)
        .await;

    // 3.1. If parse failed, do NOT overwrite previous ast/analysis
    let Some(sfc) = sfc_opt else {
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
                transform_sfc(sfc, transform_options, &mut transform_errors),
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
            let diagnostics = transform_errors
                .into_iter()
                .filter_map(|transform_error| {
                    Some(Diagnostic::new_simple(
                        span_to_range(transform_error.span(), &rope)?,
                        transform_error.to_string(),
                    ))
                })
                .collect::<Vec<_>>();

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

fn parse(input: &str) -> (Option<SfcDescriptor>, Vec<ParseError>) {
    match parse_sfc(input) {
        Ok(parsed) => (Some(parsed.descriptor), Vec::new()),
        Err(mut failure) => {
            failure.diagnostics.extend(failure.stopped_by);
            (None, failure.diagnostics)
        }
    }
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
        let (descriptor, errors) = parse(source);
        assert!(descriptor.is_none());
        let [error] = errors.as_slice() else {
            panic!("expected one parser diagnostic, got {errors:?}");
        };
        assert_eq!(error.kind, ParseErrorKind::DirectiveMissingValue);
        assert_eq!(
            span_to_range(error.span, &Rope::from_str(source)),
            Some(Range::new(Position::new(1, 9), Position::new(1, 15)))
        );
    }

    #[test]
    fn stopping_error_keeps_earlier_diagnostics() {
        let (descriptor, errors) = parse("<template/><template/><style lang=\"unfinished");
        assert!(descriptor.is_none());
        assert_eq!(
            errors
                .into_iter()
                .map(|error| error.kind)
                .collect::<Vec<_>>(),
            [
                ParseErrorKind::DuplicateTemplate,
                ParseErrorKind::UnexpectedEof
            ]
        );
    }
}
