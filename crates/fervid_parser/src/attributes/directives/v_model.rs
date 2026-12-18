use std::ops::Range;

use fervid_core::{FervidAtom, VModelDirective};

use super::directive::ParsedArgument;
use crate::attributes::directives::directive::{ParsedDirectiveExpr, ParsedDirectiveName};
use crate::structs::{DirectiveKind, LocatedAttribute, ParseResult, SfcParser};
use crate::{ParseContext, ParseError, ParseErrorKind};

impl SfcParser<'_> {
    /// Parses v-model directive
    pub(super) fn parse_v_model(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<VModelDirective>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );
        let outer_span = spans.whole;

        let Some((trimmed, value_spans)) = self.directive_value(attr) else {
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: spans.name,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::Model)),
                outer_span: Some(outer_span),
                inner_span: None,
            });
            return Ok(None);
        };

        let value = match self.parse_directive_expr(
            DirectiveKind::Model,
            outer_span,
            trimmed,
            value_spans.trimmed,
        )? {
            ParsedDirectiveExpr::Valid(expr) => expr,
            ParsedDirectiveExpr::Empty => {
                self.report_error(ParseError {
                    kind: ParseErrorKind::DirectiveMissingValue,
                    span: value_spans.content,
                    context: Some(ParseContext::DirectiveValue(DirectiveKind::Model)),
                    outer_span: Some(spans.whole),
                    inner_span: Some(value_spans.content),
                });
                return Ok(None);
            }
            ParsedDirectiveExpr::Invalid => return Ok(None),
        };

        spans.value = Some(value_spans);

        let modifiers = modifiers
            .iter()
            .map(|range| {
                self.slice_or_error(range.start, range.end)
                    .map(FervidAtom::from)
            })
            .collect::<ParseResult<_>>()?;

        Ok(Some(VModelDirective {
            argument: argument.map(|v| v.value),
            value,
            // Part of transform
            update_handler: None,
            modifiers,
            span: spans.whole,
            spans: Some(Box::new(spans)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::StrOrExpr;
    use swc_core::{common::Spanned, ecma::ast::MemberProp};

    use super::super::test_utils::{at, directive_diags, element, parse};
    use super::{DirectiveKind, ParseErrorKind};

    #[test]
    fn model_without_argument_or_modifiers() {
        let source = r#"<template><input v-model="message"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        let [model] = directives.v_model.as_slice() else {
            panic!("expected one v-model directive");
        };
        assert!(model.argument.is_none());
        assert!(model.modifiers.is_empty());
        assert_eq!(model.value.as_ident().unwrap().sym, "message");
        assert!(model.update_handler.is_none());
        let spans = model.spans.as_ref().unwrap();
        assert_eq!(model.span, spans.whole);
        assert_eq!(at(source, spans.whole), r#"v-model="message""#);
        assert!(spans.argument.is_none());
        assert!(spans.modifiers.is_empty());
    }

    #[test]
    fn models_preserve_arguments_modifiers_and_original_value_spans() {
        let source = r#"<template><Field v-model:first="first" v-model:[keys[i]].trim.lazy=" form[&quot;last&quot;] "/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        let [first, last] = directives.v_model.as_slice() else {
            panic!("expected two v-model directives in source order");
        };
        assert!(matches!(&first.argument, Some(StrOrExpr::Str(arg)) if arg.value == "first"));
        assert_eq!(first.value.as_ident().unwrap().sym, "first");
        assert!(matches!(&last.argument, Some(StrOrExpr::Expr(arg)) if arg.is_member()));
        assert_eq!(last.modifiers, ["trim", "lazy"]);

        let member = last.value.as_member().expect("computed member expression");
        let object = member.obj.as_ident().expect("model object identifier");
        assert_eq!(object.sym, "form");
        assert_eq!(at(source, object.span), "form");
        let MemberProp::Computed(property) = &member.prop else {
            panic!("expected computed property");
        };
        let key = property
            .expr
            .as_lit()
            .and_then(|literal| literal.as_str())
            .expect("decoded string key");
        assert_eq!(key.value.as_str(), Some("last"));
        assert_eq!(at(source, key.span), "&quot;last&quot;");
        assert_eq!(at(source, property.span), "[&quot;last&quot;]");

        let spans = last.spans.as_ref().unwrap();
        assert_eq!(last.span, spans.whole);
        assert_eq!(
            at(source, spans.whole),
            r#"v-model:[keys[i]].trim.lazy=" form[&quot;last&quot;] ""#
        );
        assert_eq!(at(source, spans.name), "v-model:[keys[i]].trim.lazy");
        assert_eq!(at(source, spans.prefix), "v-model");
        let argument = spans.argument.as_ref().unwrap();
        assert_eq!(at(source, argument.outer), "[keys[i]]");
        assert_eq!(at(source, argument.content), "keys[i]");
        assert_eq!(at(source, spans.modifiers[0]), "trim");
        assert_eq!(at(source, spans.modifiers[1]), "lazy");
        let value = spans.value.as_ref().unwrap();
        assert_eq!(at(source, value.syntax), r#"" form[&quot;last&quot;] ""#);
        assert_eq!(at(source, value.content), " form[&quot;last&quot;] ");
        assert_eq!(at(source, value.trimmed), "form[&quot;last&quot;]");
        assert_eq!(last.value.span(), value.trimmed);
    }

    #[test]
    fn model_requires_a_complete_value_expression() {
        for (directive, kind) in [
            ("v-model", ParseErrorKind::DirectiveMissingValue),
            (r#"v-model="""#, ParseErrorKind::DirectiveMissingValue),
            (r#"v-model="  ""#, ParseErrorKind::DirectiveMissingValue),
            (r#"v-model="&nbsp;""#, ParseErrorKind::DirectiveMissingValue),
            (
                r#"v-model="first; last""#,
                ParseErrorKind::UnexpectedTrailingTokens,
            ),
        ] {
            let source = format!(r#"<template><Field {directive} v-model:ok="value"/></template>"#);
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                [(DirectiveKind::Model, kind)],
                "{directive}: {:?}",
                outcome.diagnostics
            );
            let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
            let [model] = directives.v_model.as_slice() else {
                panic!("expected only the valid sibling binding for {directive}");
            };
            assert!(matches!(&model.argument, Some(StrOrExpr::Str(arg)) if arg.value == "ok"));
        }
    }
}
