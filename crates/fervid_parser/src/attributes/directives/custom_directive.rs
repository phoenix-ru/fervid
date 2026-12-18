use std::ops::Range;

use fervid_core::{FervidAtom, VCustomDirective};

use crate::{
    attributes::directives::directive::{ParsedArgument, ParsedDirectiveName},
    structs::{DirectiveKind, LocatedAttribute, ParseResult, SfcParser},
};

use super::directive::ParsedDirectiveExpr;

impl SfcParser<'_> {
    pub(crate) fn parse_custom_directive(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<VCustomDirective>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );

        // Custom directives only use the long form. The runtime name excludes `v-`
        let name =
            self.slice_or_error(parsed_name.range.start + "v-".len(), parsed_name.range.end)?;

        let modifiers = modifiers
            .iter()
            .map(|range| {
                self.slice_or_error(range.start, range.end)
                    .map(FervidAtom::from)
            })
            .collect::<ParseResult<_>>()?;

        let mut value = None;
        if let Some((trimmed, value_spans)) = self.directive_value(attr) {
            let parse_result = self.parse_directive_expr(
                DirectiveKind::Custom,
                spans.whole,
                trimmed,
                value_spans.trimmed,
            )?;

            value = match parse_result {
                ParsedDirectiveExpr::Valid(expr) => Some(expr),
                ParsedDirectiveExpr::Empty => None,
                ParsedDirectiveExpr::Invalid => return Ok(None),
            };

            spans.value = Some(value_spans);
        };

        Ok(Some(VCustomDirective {
            name: FervidAtom::from(name),
            argument: argument.map(|v| v.value),
            modifiers,
            value,
            span: spans.whole,
            spans: Some(Box::new(spans)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::{StrOrExpr, VCustomDirective};

    use super::super::test_utils::{at, element, parse, test_parse_into_vue_directive};

    #[test]
    fn it_parses_custom_directive() {
        fn test_parse_into_custom(name: &str, value: &str) -> VCustomDirective {
            let mut directives = test_parse_into_vue_directive(name, value);
            let directive = directives
                .custom
                .pop()
                .expect("Custom directive should exist");
            assert!(directives.custom.is_empty());
            let source = format!(r#"{name}="{value}""#);
            assert_eq!(at(&source, directive.span), source);
            assert!(directive.spans.is_some());
            directive
        }

        assert!(matches!(
            test_parse_into_custom("v-custom-dir", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                ..
            } if name == "custom-dir" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg-name", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.value == "arg-name" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg-name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.is_bin() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg.name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.is_member() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg[name]]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.is_member() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg[name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.value == "arg[name]" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom.mod1.mod2", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && v.is_ident()
                && modifiers.iter().map(|name| name.as_str()).eq(["mod1", "mod2"])
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom.[mod1.mod2]", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && v.is_ident()
                && modifiers.iter().map(|name| name.as_str()).eq(["[mod1", "mod2]"])
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg.mod1", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.value == "arg" && v.is_ident() && modifiers.len() == 1
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg].mod1", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                ..
            } if name == "custom" && arg.is_ident() && v.is_ident() && modifiers.len() == 1
        ));
    }

    #[test]
    fn custom_directives_accept_blank_values_without_diagnostics() {
        for content in ["", "&nbsp;"] {
            let source = format!(r#"<template><p v-foo="{content}"/></template>"#);
            let outcome = parse(&source);
            assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
            let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
            let [directive] = directives.custom.as_slice() else {
                panic!("expected one custom directive");
            };
            assert!(directive.value.is_none());
            let spans = directive.spans.as_ref().unwrap().value.as_ref().unwrap();
            assert_eq!(at(&source, spans.content), content);
        }
    }

    #[test]
    fn custom_directives_keep_runtime_names_and_located_syntax() {
        let source = r#"<template><p v-test:[keys[i]].first.second=" x &amp;&amp; y " v-test:plain/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let directives = element(&outcome).starting_tag.directives.as_ref().unwrap();
        let [dynamic, bare] = directives.custom.as_slice() else {
            panic!("expected two custom directives");
        };
        assert_eq!(dynamic.name, "test");
        assert_eq!(bare.name, "test");
        assert!(
            matches!(dynamic.argument.as_ref(), Some(StrOrExpr::Expr(expr)) if expr.is_member())
        );
        assert!(
            matches!(bare.argument.as_ref(), Some(StrOrExpr::Str(arg)) if arg.value == "plain")
        );
        assert!(dynamic.value.as_ref().is_some_and(|expr| expr.is_bin()));
        assert!(bare.value.is_none());
        assert!(bare.spans.as_ref().unwrap().value.is_none());
        assert_eq!(dynamic.modifiers, ["first", "second"]);

        let spans = dynamic.spans.as_ref().unwrap();
        assert_eq!(dynamic.span, spans.whole);
        assert_eq!(
            at(source, spans.whole),
            r#"v-test:[keys[i]].first.second=" x &amp;&amp; y ""#
        );
        assert_eq!(at(source, spans.prefix), "v-test");
        assert_eq!(at(source, spans.name), "v-test:[keys[i]].first.second");
        let argument = spans.argument.as_ref().unwrap();
        assert_eq!(at(source, argument.outer), "[keys[i]]");
        assert_eq!(at(source, argument.content), "keys[i]");
        assert_eq!(at(source, spans.modifiers[0]), "first");
        assert_eq!(at(source, spans.modifiers[1]), "second");
        assert_eq!(
            at(source, spans.value.as_ref().unwrap().trimmed),
            "x &amp;&amp; y"
        );
    }
}
