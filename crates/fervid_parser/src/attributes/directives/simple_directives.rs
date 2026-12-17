use std::ops::Range;

use fervid_core::{DirectiveValueSpans, NameOnlyDirective, SimpleDirective, SimpleDirectiveSpans};

use super::directive::ParsedArgument;
use crate::attributes::directives::directive::ParsedDirectiveExpr;
use crate::structs::{DirectiveKind, LocatedAttribute, ParseResult, SfcParser};
use crate::{ParseContext, ParseError, ParseErrorKind};

impl SfcParser<'_> {
    /// Parses simple directives which consist of name and value only.
    /// This includes: v-html, v-text, v-show, v-memo
    pub(super) fn parse_simple_directive(
        &mut self,
        attr: &LocatedAttribute,
        kind: DirectiveKind,
        argument: Option<&ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<SimpleDirective>> {
        let mut spans = self.create_simple_directive_spans(attr, None);
        let outer_span = spans.whole;

        self.warn_on_unused_argument(argument, kind.clone(), outer_span);
        self.warn_on_unused_modifiers(modifiers, kind.clone(), outer_span);

        let Some((trimmed, value_spans)) = self.directive_value(attr) else {
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: spans.name,
                context: Some(ParseContext::DirectiveValue(kind)),
                outer_span: Some(outer_span),
                inner_span: None,
            });
            return Ok(None);
        };

        let value = match self.parse_directive_expr(
            kind.clone(),
            outer_span,
            trimmed,
            value_spans.trimmed,
        )? {
            ParsedDirectiveExpr::Valid(expr) => expr,
            ParsedDirectiveExpr::Empty => {
                self.report_error(ParseError {
                    kind: ParseErrorKind::DirectiveMissingValue,
                    span: value_spans.content,
                    context: Some(ParseContext::DirectiveValue(kind)),
                    outer_span: Some(spans.whole),
                    inner_span: Some(value_spans.content),
                });
                return Ok(None);
            }
            ParsedDirectiveExpr::Invalid => return Ok(None),
        };

        spans.value = Some(value_spans);

        Ok(Some(SimpleDirective {
            value,
            spans: Some(Box::new(spans)),
        }))
    }

    pub(crate) fn parse_name_only_directive(
        &mut self,
        attr: &LocatedAttribute,
        kind: DirectiveKind,
        name: Range<usize>,
        argument: Option<&ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> NameOnlyDirective {
        let outer = self.to_swc_span(attr.whole.start, attr.whole.end);
        self.warn_on_unused_argument(argument, kind.clone(), outer);
        self.warn_on_unused_modifiers(modifiers, kind.clone(), outer);

        if let Some(content) = &attr.value_content {
            let value = attr.value_outer.as_ref().unwrap_or(content);
            let span = self.to_swc_span(value.start, value.end);
            self.warn(ParseError {
                kind: ParseErrorKind::DirectiveUnsupportedValue,
                span,
                context: Some(ParseContext::DirectiveValue(kind)),
                outer_span: Some(outer),
                inner_span: Some(span),
            });
        }

        NameOnlyDirective {
            name_span: self.to_swc_span(name.start, name.end),
        }
    }

    fn create_simple_directive_spans(
        &self,
        attr: &LocatedAttribute,
        value: Option<DirectiveValueSpans>,
    ) -> SimpleDirectiveSpans {
        SimpleDirectiveSpans {
            whole: self.to_swc_span(attr.whole.start, attr.whole.end),
            name: self.to_swc_span(attr.name.start, attr.name.end),
            value,
        }
    }
}

#[cfg(test)]
mod tests {
    use swc_core::{
        common::Spanned,
        ecma::ast::{BinaryOp, Expr},
    };

    use super::super::test_utils::{at, directive_diags, element, parse};
    use super::{DirectiveKind, ParseContext, ParseErrorKind};

    #[test]
    fn v_pre_keeps_v_model_as_a_literal_attribute() {
        let outcome = parse(r#"<template><input v-model="broken +" v-pre/></template>"#);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let tag = &element(&outcome).starting_tag;
        let directives = tag.directives.as_ref().unwrap();
        assert!(directives.v_pre.is_some());
        assert!(directives.v_model.is_empty());
        assert!(matches!(
            tag.attributes.as_slice(),
            [fervid_core::AttributeOrBinding::RegularAttribute { name, value: Some(value), .. }]
                if name == "v-model" && value == "broken +"
        ));
    }

    #[test]
    fn simple_directives_preserve_expression_and_source_spans() {
        let source = r#"<template><p v-html=" &quot;x&quot; " v-text="text" v-show="visible" v-memo="deps" v-if="ok" v-else-if="fallback"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        for (name, value, directive) in [
            ("v-html", "&quot;x&quot;", &directives.v_html),
            ("v-text", "text", &directives.v_text),
            ("v-show", "visible", &directives.v_show),
            ("v-memo", "deps", &directives.v_memo),
            ("v-if", "ok", &directives.v_if),
            ("v-else-if", "fallback", &directives.v_else_if),
        ] {
            let directive = directive.as_ref().unwrap();
            let spans = directive.spans.as_ref().unwrap();
            assert_eq!(at(source, spans.name), name);
            assert_eq!(at(source, spans.value.as_ref().unwrap().trimmed), value);
            assert_eq!(at(source, directive.value.span()), value);
        }
        let spans = directives.v_html.as_ref().unwrap().spans.as_ref().unwrap();
        let value = spans.value.as_ref().unwrap();
        assert_eq!(at(source, spans.whole), r#"v-html=" &quot;x&quot; ""#);
        assert_eq!(at(source, value.syntax), r#"" &quot;x&quot; ""#);
        assert_eq!(at(source, value.content), " &quot;x&quot; ");
    }

    #[test]
    fn v_if_parses_unparenthesized_in_expression() {
        let source = r#"<template><p v-if="'id' in row"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let condition = element(&outcome)
            .starting_tag
            .directives
            .as_ref()
            .and_then(|directives| directives.v_if.as_ref())
            .expect("v-if condition");
        let binary = condition.value.as_bin().expect("binary expression");
        assert_eq!(binary.op, BinaryOp::In);
        assert_eq!(at(source, binary.span), "'id' in row");
    }

    #[test]
    fn simple_directives_require_a_value_and_keep_the_first_parsed_expression() {
        for directive in ["v-memo", r#"v-memo="""#, r#"v-memo="  ""#] {
            let source = format!("<template><p {directive}/></template>");
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                [(DirectiveKind::Memo, ParseErrorKind::DirectiveMissingValue)]
            );
            assert!(
                element(&outcome)
                    .starting_tag
                    .directives
                    .as_ref()
                    .is_none_or(|directives| directives.v_memo.is_none())
            );
        }

        let source = r#"<template><p v-text v-text="first" v-text="second"/></template>"#;
        let outcome = parse(source);
        let [missing, duplicate] = outcome.diagnostics.as_slice() else {
            panic!(
                "expected missing-value and duplicate diagnostics: {:?}",
                outcome.diagnostics
            );
        };
        assert_eq!(missing.kind, ParseErrorKind::DirectiveMissingValue);
        assert_eq!(duplicate.kind, ParseErrorKind::DuplicateDirective);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        let Expr::Ident(value) = directives.v_text.as_ref().unwrap().value.as_ref() else {
            panic!("expected identifier value");
        };
        assert_eq!(value.sym.as_ref(), "first");
    }

    #[test]
    fn unused_directive_arguments_warn_without_failing_parsing() {
        for (binding, kind, argument) in [
            (r#"v-html:arg="html""#, DirectiveKind::Html, "arg"),
            (r#"v-text:arg="text""#, DirectiveKind::Text, "arg"),
            (
                r#"v-show:[sideEffect()]="visible""#,
                DirectiveKind::Show,
                "[sideEffect()]",
            ),
            (r#"v-memo:arg="[value]""#, DirectiveKind::Memo, "arg"),
            (r#"v-if:arg="ok""#, DirectiveKind::If, "arg"),
            (r#"v-else-if:arg="ok""#, DirectiveKind::ElseIf, "arg"),
            (r#"v-for:arg="item in items""#, DirectiveKind::For, "arg"),
            ("v-else:arg", DirectiveKind::Else, "arg"),
            ("v-once:arg", DirectiveKind::Once, "arg"),
            ("v-cloak:arg", DirectiveKind::Cloak, "arg"),
        ] {
            let source = format!("<template><p {binding}/></template>");
            let parsed = crate::parse_sfc(&source).expect("unused argument is non-blocking");
            let [warning] = parsed.warnings.as_slice() else {
                panic!("{binding}: expected one warning, got {:?}", parsed.warnings);
            };
            assert_eq!(warning.kind, ParseErrorKind::DirectiveUnsupportedArgument);
            assert_eq!(warning.context, Some(ParseContext::DirectiveArgument(kind)));
            assert_eq!(at(&source, warning.span), argument);
            assert_eq!(
                at(&source, warning.outer_span.expect("directive span")),
                binding
            );
        }
    }

    #[test]
    fn name_only_directives_keep_the_head_and_warn_about_unused_parts() {
        let source = r#"<template><p v-else:arg.mod="value" v-once="" v-cloak/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        assert_eq!(
            at(source, directives.v_else.as_ref().unwrap().name_span),
            "v-else"
        );
        assert_eq!(
            at(source, directives.v_once.as_ref().unwrap().name_span),
            "v-once"
        );
        assert_eq!(
            at(source, directives.v_cloak.as_ref().unwrap().name_span),
            "v-cloak"
        );
        assert_eq!(outcome.warnings.len(), 4);
        for (warning, (kind, part, whole)) in outcome.warnings.iter().zip([
            (
                ParseErrorKind::DirectiveUnsupportedArgument,
                "arg",
                r#"v-else:arg.mod="value""#,
            ),
            (
                ParseErrorKind::DirectiveUnsupportedModifiers,
                ".mod",
                r#"v-else:arg.mod="value""#,
            ),
            (
                ParseErrorKind::DirectiveUnsupportedValue,
                r#""value""#,
                r#"v-else:arg.mod="value""#,
            ),
            (
                ParseErrorKind::DirectiveUnsupportedValue,
                r#""""#,
                r#"v-once="""#,
            ),
        ]) {
            assert_eq!(warning.kind, kind);
            assert_eq!(at(source, warning.span), part);
            assert_eq!(at(source, warning.outer_span.unwrap()), whole);
        }
    }

    #[test]
    fn v_pre_warns_about_a_value_without_changing_suppression() {
        let source = r#"<template><p v-pre="" :title="not +">{{ literal }}</p></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let [warning] = outcome.warnings.as_slice() else {
            panic!("expected one value warning, got {:?}", outcome.warnings);
        };
        assert_eq!(warning.kind, ParseErrorKind::DirectiveUnsupportedValue);
        assert_eq!(
            warning.context,
            Some(ParseContext::DirectiveValue(DirectiveKind::Pre))
        );
        assert_eq!(at(source, warning.span), r#""""#);
        let element = element(&outcome);
        let marker = element
            .starting_tag
            .directives
            .as_ref()
            .unwrap()
            .v_pre
            .as_ref()
            .unwrap();
        assert_eq!(at(source, marker.name_span), "v-pre");
        assert!(matches!(
            element.children.as_slice(),
            [fervid_core::Node::Text(_, _)]
        ));
    }
}
