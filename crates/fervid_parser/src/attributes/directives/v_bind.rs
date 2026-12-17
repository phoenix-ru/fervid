use std::ops::Range;

use fervid_core::{AttributeOrBinding, ConstantTypes, FervidAtom, StrOrExpr, VBindDirective};
use swc_core::ecma::ast::{Expr, Ident};

use crate::{
    DirectiveKind, ParseContext, ParseError, ParseErrorKind,
    attributes::directives::directive::{ParsedArgument, ParsedDirectiveExpr, ParsedDirectiveName},
    structs::{LocatedAttribute, ParseResult, SfcParser},
    utils::to_camel_case,
};

impl SfcParser<'_> {
    /// Parses v-bind directive
    pub(crate) fn parse_v_bind(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<AttributeOrBinding>> {
        let mut is_camel = false;
        let mut is_prop = parsed_name.prop_prefix;
        let mut is_attr = false;
        let outer_span = self.to_swc_span(attr.whole.start, attr.whole.end);
        for modifier in modifiers {
            let name = self.slice_or_error(modifier.start, modifier.end)?;
            let known = match name {
                "camel" => {
                    is_camel = true;
                    true
                }
                "prop" => {
                    is_prop = true;
                    true
                }
                "attr" => {
                    is_attr = true;
                    true
                }
                _ => false,
            };
            let kind = if argument.is_none() {
                // `v-bind.attr` is really unused, regardless if it is known
                ParseErrorKind::VBindUnusedArgumentlessModifier
            } else if !known {
                // Unknown modifier, only the 3 above are supported
                ParseErrorKind::VBindUnknownModifier
            } else {
                continue;
            };
            let modifier_span = self.to_swc_span(modifier.start, modifier.end);
            self.warn(ParseError {
                kind,
                span: modifier_span,
                context: Some(ParseContext::DirectiveModifier(DirectiveKind::Bind)),
                outer_span: Some(outer_span),
                inner_span: Some(modifier_span),
            });
        }

        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );

        let value = match self.directive_value(attr) {
            Some((trimmed, value_spans)) => {
                let value = match self.parse_directive_expr(
                    DirectiveKind::Bind,
                    spans.whole,
                    trimmed,
                    value_spans.trimmed,
                )? {
                    ParsedDirectiveExpr::Valid(expr) => expr,
                    ParsedDirectiveExpr::Invalid => return Ok(None),

                    // Empty value in this branch means e.g. `:foo=""` or `:foo=" &nbsp; "`,
                    // both are missing value and are not accepted
                    ParsedDirectiveExpr::Empty => {
                        self.report_error(ParseError {
                            kind: ParseErrorKind::DirectiveMissingValue,
                            span: value_spans.content,
                            context: Some(ParseContext::DirectiveValue(DirectiveKind::Bind)),
                            outer_span: Some(spans.whole),
                            inner_span: Some(value_spans.content),
                        });
                        return Ok(None);
                    }
                };

                spans.value = Some(value_spans);
                value
            }

            None => {
                let Some(StrOrExpr::Str(arg)) = argument.as_ref().map(|arg| &arg.value) else {
                    if let Some(argument) = &argument {
                        // Bare `:[foo]` is invalid
                        let inner_span = argument.spans.content;
                        self.report_inner_errors(
                            ParseContext::DirectiveArgument(parsed_name.kind.clone()),
                            spans.whole,
                            Some(inner_span),
                            [crate::ParseError::new(
                                ParseErrorKind::DirectiveSyntaxInvalidSameNameArgument,
                                inner_span,
                            )],
                        );
                    } else {
                        // Bare `v-bind` is invalid
                        self.report_inner_errors(
                            ParseContext::DirectiveValue(DirectiveKind::Bind),
                            spans.whole,
                            None,
                            [self.error_at(
                                ParseErrorKind::DirectiveMissingValue,
                                attr.name.end,
                                attr.name.end,
                            )],
                        );
                    }
                    return Ok(None);
                };

                // Shorthand, e.g. `:foo-bar` -> `:foo-bar="fooBar"`
                let mut sym = String::with_capacity(arg.value.len());
                to_camel_case(arg.value.as_str(), &mut sym);
                spans.shorthand_synthetic = true;

                Box::new(Expr::Ident(Ident {
                    span: arg.span,
                    ctxt: Default::default(),
                    sym: FervidAtom::from(sym),
                    optional: false,
                }))
            }
        };

        Ok(Some(AttributeOrBinding::VBind(VBindDirective {
            argument: argument.map(|a| a.value),
            value,
            is_camel,
            is_prop,
            is_attr,
            span: outer_span,
            const_type: ConstantTypes::NotConstant,
            spans: Some(Box::new(spans)),
        })))
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::{AttributeOrBinding, StrOrExpr, VBindDirective};
    use swc_core::{
        common::{BytePos, Span, Spanned},
        ecma::ast::BinaryOp,
    };

    use super::super::test_utils::{
        at, directive_diags, element, parse, parse_binding_attribute,
        test_parse_into_attr_or_binding,
    };
    use crate::structs::DirectiveKind;
    use crate::tests::ParseInspection;
    use crate::{ParseContext, ParseErrorKind, parse_sfc};
    use swc_ecma_parser::error::SyntaxError;

    #[test]
    fn v_bind_modifier_warnings_do_not_fail_parsing() {
        let cases = [
            (
                r#":[key].camel.typo="value""#,
                "typo",
                ParseErrorKind::VBindUnknownModifier,
            ),
            (
                r#"v-bind.camel="attrs""#,
                "camel",
                ParseErrorKind::VBindUnusedArgumentlessModifier,
            ),
            (
                r#"v-bind.typo="attrs""#,
                "typo",
                ParseErrorKind::VBindUnusedArgumentlessModifier,
            ),
        ];
        for (binding, modifier, kind) in cases {
            let source = format!("<template><div {binding}/></template>");
            let parsed = parse_sfc(&source).expect("warnings allow a successful parse");
            let [warning] = parsed.warnings.as_slice() else {
                panic!("{binding}: expected one warning, got {:?}", parsed.warnings);
            };
            assert_eq!(warning.kind, kind);
            assert_eq!(at(&source, warning.span), modifier);
            assert_eq!(warning.inner_span, Some(warning.span));
            assert_eq!(
                warning.context,
                Some(ParseContext::DirectiveModifier(DirectiveKind::Bind)),
            );
            assert_eq!(
                at(&source, warning.outer_span.expect("binding span")),
                binding
            );
        }
    }

    #[test]
    fn v_bind_modifier_warning_survives_parse_failure() {
        let source = r#"<template><div :id.typo=""/></template>"#;
        let failure = parse_sfc(source).expect_err("empty binding is an error");
        assert_eq!(failure.diagnostics.len(), 1);
        assert_eq!(
            failure.diagnostics[0].kind,
            ParseErrorKind::DirectiveMissingValue
        );
        let [warning] = failure.partial.warnings.as_slice() else {
            panic!("expected the modifier warning in the partial parse");
        };
        assert_eq!(warning.kind, ParseErrorKind::VBindUnknownModifier);
        assert_eq!(at(source, warning.span), "typo");
    }

    #[test]
    fn it_parses_v_bind() {
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: None,
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind:arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.mod1", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.prop", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.attr", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel.attr.prop.mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: true,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(".foo", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "foo"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg.name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg[name]]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg].mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg[name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg[name]"
        ));
    }

    #[test]
    fn it_supports_shorthand_v_bind() {
        fn test_parse_into_bind(name: &str) -> Option<AttributeOrBinding> {
            parse_binding_attribute(name)
        }

        assert!(matches!(
            test_parse_into_bind(":msg"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "msg" && value.as_ident().is_some_and(|v| v.sym == "msg")
        ));
        assert!(matches!(
            test_parse_into_bind(":foo-bar"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "foo-bar" && value.as_ident().is_some_and(|v| v.sym == "fooBar")
        ));
    }

    #[test]
    fn it_tracks_static_argument_span() {
        const SOURCE: &str = r#"v-bind:argument="value""#;

        let Some(AttributeOrBinding::VBind(VBindDirective {
            argument: Some(StrOrExpr::Str(argument)),
            ..
        })) = parse_binding_attribute(SOURCE)
        else {
            panic!("Expected v-bind with a static argument")
        };

        assert_eq!(
            argument.span,
            Span {
                lo: BytePos(8),
                hi: BytePos(16),
            }
        );
        assert_eq!(at(SOURCE, argument.span), "argument");
    }

    #[test]
    fn bind_forms_carry_located_syntax() {
        let source = r#"<template><div v-bind:a="v" :b="v" .c="v" ::foo="v"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let expected = [
            ("v-bind:a=\"v\"", "v-bind", "a"),
            (":b=\"v\"", ":", "b"),
            (".c=\"v\"", ".", "c"),
            ("::foo=\"v\"", ":", ":foo"),
        ];
        assert_eq!(attrs.len(), expected.len());
        for (attr, (whole, prefix, arg)) in attrs.iter().zip(expected) {
            let AttributeOrBinding::VBind(bind) = attr else {
                panic!("expected typed bind, got {attr:?}");
            };
            let source_meta = bind.spans.as_deref().expect("directive source");
            assert_eq!(at(source, source_meta.whole), whole);
            assert_eq!(
                at(source, source_meta.name),
                whole.split('=').next().unwrap()
            );
            assert_eq!(at(source, source_meta.prefix), prefix);
            let arg_src = source_meta.argument.as_ref().expect("argument");
            assert_eq!(at(source, arg_src.outer), arg);
            assert_eq!(at(source, arg_src.content), arg);
            let Some(StrOrExpr::Str(argument)) = &bind.argument else {
                panic!("expected static argument for {whole}");
            };
            assert_eq!(argument.value, arg);
            let value = bind.value.as_ident().expect("ident value");
            assert_eq!(value.sym, "v");
            // Synthetic shorthand flag stays false for real values
            assert!(!source_meta.shorthand_synthetic);
        }
        // `.c` implies the prop flag
        let AttributeOrBinding::VBind(prop_bind) = &attrs[2] else {
            unreachable!()
        };
        assert!(prop_bind.is_prop);
    }

    #[test]
    fn bind_spacing_contract_matches_design_doc() {
        // Design doc section 4's exact fragment inside a real tag. The
        // fragment starts at local byte 15 (`<template><div `), so the
        // doc's local ranges gain 15, and the one-based `BytePos` base
        // gains 1 more. `some value` is INVALID JavaScript: correct
        // locations do not authorize accepting it, but every range in the
        // diagnostic must still be exact and the element must survive.
        let source = "<template><div :attribute-name   = \n \"   some value\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::UnexpectedTrailingTokens
            )]
        );
        let diag = &outcome.diagnostics[0];
        let outer = diag.outer_span.expect("whole attribute");
        assert_eq!(
            at(source, outer),
            ":attribute-name   = \n \"   some value\""
        );
        assert_eq!(
            at(source, diag.inner_span.expect("trimmed value")),
            "some value"
        );
        // `some value` parses as an ident with leftover tokens: the
        // leftover is the whole failure, no separate SWC error exists.
        assert_eq!((diag.span.lo.0, diag.span.hi.0), (47, 47));
        assert!(element(&outcome).starting_tag.attributes.is_empty());

        // The same spacing shape with a VALID expression: located syntax
        // and a single parse over the TRIMMED raw range — the trim cannot
        // drift the expression span.
        let source = source.replace("some value", "some_value");
        let outcome = parse(&source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let bind = only_bind(&outcome);
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!((meta.name.lo.0, meta.name.hi.0), (16, 31));
        assert_eq!((meta.prefix.lo.0, meta.prefix.hi.0), (16, 17));
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!((arg.outer.lo.0, arg.outer.hi.0), (17, 31));
        assert_eq!((arg.content.lo.0, arg.content.hi.0), (17, 31));
        let value = meta.value.as_ref().expect("value");
        assert_eq!((value.syntax.lo.0, value.syntax.hi.0), (38, 53));
        assert_eq!((value.content.lo.0, value.content.hi.0), (39, 52));
        assert_eq!((value.trimmed.lo.0, value.trimmed.hi.0), (42, 52));
        assert_eq!(at(&source, value.trimmed), "some_value");
        assert_eq!(at(&source, bind.value.span()), "some_value");

        // CRLF instead of LF: ranges after the newline shift by one byte,
        // the ranges before it do not change.
        let crlf = source.replace("= \n", "= \r\n");
        let outcome = parse(&crlf);
        let bind = only_bind(&outcome);
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!((meta.name.lo.0, meta.name.hi.0), (16, 31));
        let value = meta.value.as_ref().expect("value");
        assert_eq!((value.syntax.lo.0, value.syntax.hi.0), (39, 54));
        assert_eq!((value.content.lo.0, value.content.hi.0), (40, 53));
        assert_eq!((value.trimmed.lo.0, value.trimmed.hi.0), (43, 53));
        assert_eq!(at(&crlf, value.trimmed), "some_value");
    }

    #[test]
    fn same_name_shorthand_is_synthetic_anchored_to_argument() {
        let source = "<template><div :msg :foo-bar .baz v-bind:qux-x/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        assert_eq!(attrs.len(), 4);
        let expected = [
            ("msg", "msg", false),
            ("foo-bar", "fooBar", false),
            ("baz", "baz", true),
            ("qux-x", "quxX", false),
        ];
        for (attr, (arg, sym, prop)) in attrs.iter().zip(expected) {
            let AttributeOrBinding::VBind(bind) = attr else {
                panic!("expected typed bind, got {attr:?}");
            };
            assert_eq!(bind.is_prop, prop);
            let value = bind.value.as_ident().expect("synthetic ident");
            assert_eq!(value.sym, sym);
            let meta = bind.spans.as_deref().expect("directive source");
            // Explicit synthetic provenance, anchored to the static
            // argument: the span is the ARGUMENT's bytes, never a fake
            // slice of the camelized spelling.
            assert!(meta.shorthand_synthetic);
            let arg_src = meta.argument.as_ref().expect("argument");
            assert_eq!(value.span, arg_src.content);
            assert_eq!(at(source, value.span), arg);
            assert!(
                meta.value.is_none(),
                "valueless shorthand has no value syntax"
            );
        }
    }

    #[test]
    fn nested_dynamic_arguments_use_the_grammar_boundary() {
        // Only a `]` token AFTER the complete expression closes the
        // argument: member chains, arrays and strings keep their inner
        // `]` inside the expression.
        let cases = [
            (":[foo[bar].baz]=\"v\"", "[foo[bar].baz]", "foo[bar].baz"),
            (":[foo[bar]].camel=\"v\"", "[foo[bar]]", "foo[bar]"),
            (":[\"a]b\"]=\"v\"", "[\"a]b\"]", "\"a]b\""),
            (":[[1,2][0]]=\"v\"", "[[1,2][0]]", "[1,2][0]"),
            (":[a[b]]=\"v\"", "[a[b]]", "a[b]"),
            // A JS sequence parses fully, then `]` closes it (Vue parity)
            (":[a,b]=\"v\"", "[a,b]", "a,b"),
        ];
        for (attrs, syntax, content) in cases {
            let source = format!("<template><div {attrs}/></template>");
            let outcome = parse(&source);
            assert!(
                outcome.diagnostics.is_empty(),
                "{attrs}: {:?}",
                outcome.diagnostics
            );
            let bind = only_bind(&outcome);
            assert!(
                matches!(bind.argument, Some(StrOrExpr::Expr(_))),
                "{attrs} must carry an expression argument"
            );
            let meta = bind.spans.as_deref().expect("directive source");
            let arg = meta.argument.as_ref().expect("argument");
            assert_eq!(at(&source, arg.outer), syntax, "{attrs}");
            assert_eq!(at(&source, arg.content), content, "{attrs}");
            // Modifiers after a dynamic argument stay ordered and located
            if attrs.ends_with(".camel") {
                assert!(bind.is_camel);
                assert_eq!(meta.modifiers.len(), 1);
                assert_eq!(at(&source, meta.modifiers[0]), "camel");
            }
        }
    }

    #[test]
    fn malformed_dynamic_names_diagnose_and_keep_neighbors() {
        // Unclosed inside the HTML-bounded name: the parse never reaches
        // the neighboring attribute, which survives as a regular one.
        let source = "<template><div :[foo bar=\"x\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveSyntaxDynamicArgument
            )]
        );
        let diag = &outcome.diagnostics[0];
        assert_eq!(
            at(source, diag.outer_span.expect("whole attribute")),
            ":[foo"
        );
        assert_eq!(at(source, diag.inner_span.expect("argument")), "foo");
        let attrs = &element(&outcome).starting_tag.attributes;
        let [AttributeOrBinding::RegularAttribute { name, .. }] = attrs.as_slice() else {
            panic!("neighbor attribute must survive: {attrs:?}");
        };
        assert_eq!(name, "bar");

        // Junk after the matched `]` and a JS error inside the argument
        // both stay inside the name bounds. A comma is NOT junk: JS
        // sequences parse fully and a `]` token follows, which is also
        // what the old parser and Vue produce for `:[a,b]`.
        for (bad, what) in [
            (
                ":[a]x=\"v\"",
                ParseErrorKind::DirectiveSyntaxUnexpectedCharacterAfterDynamicArgument,
            ),
            (
                ":[a+=\"v\"",
                ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::TS1109)),
            ),
        ] {
            let source = format!("<template><div {bad}/></template>");
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                vec![(DirectiveKind::Bind, what)],
                "{bad}"
            );
            assert!(
                element(&outcome).starting_tag.attributes.is_empty(),
                "{bad}"
            );
        }
    }

    #[test]
    fn invalid_bind_value_reports_error_and_keeps_element() {
        let source = "<template><div :foo=\"a +\" ok=1/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::TS1109))
            )]
        );
        let diag = &outcome.diagnostics[0];
        assert_eq!(
            at(source, diag.outer_span.expect("whole attribute")),
            ":foo=\"a +\""
        );
        assert_eq!(at(source, diag.inner_span.expect("value")), "a +");
        assert_eq!(at(source, diag.span), "a", "primary SWC error must survive");
        // Owning element survives; the invalid binding is not in IR and
        // never degraded into a regular attribute.
        let attrs = &element(&outcome).starting_tag.attributes;
        let [AttributeOrBinding::RegularAttribute { name, .. }] = attrs.as_slice() else {
            panic!("only `ok` must remain: {attrs:?}");
        };
        assert_eq!(name, "ok");

        // Leftover tokens after a parseable prefix.
        let source = "<template><div :foo=\"a b\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::UnexpectedTrailingTokens
            )]
        );
    }

    #[test]
    fn empty_and_valueless_binds_diagnose() {
        // `:foo=""` is a directive with an EMPTY expression, distinct
        // from the valueless same-name shorthand: always diagnosed.
        for (binding, error) in [
            (r#":foo="""#, ParseErrorKind::DirectiveMissingValue),
            (r#":foo="  ""#, ParseErrorKind::DirectiveMissingValue),
            (r#":foo="&nbsp;""#, ParseErrorKind::DirectiveMissingValue),
            (r#"v-bind="""#, ParseErrorKind::DirectiveMissingValue),
            (
                ":[foo]",
                ParseErrorKind::DirectiveSyntaxInvalidSameNameArgument,
            ),
        ] {
            let source = format!("<template><div {binding}/></template>");
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                [(DirectiveKind::Bind, error)],
                "{binding}: {:?}",
                outcome.diagnostics
            );
            assert!(
                element(&outcome).starting_tag.attributes.is_empty(),
                "{binding}"
            );
        }
        // The spread form genuinely needs a value.
        let source = "<template><div v-bind=\"obj\"/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty());
        let bind = only_bind(&outcome);
        assert!(bind.argument.is_none());
        let meta = bind.spans.as_deref().expect("directive source");
        assert!(meta.argument.is_none());
    }

    #[test]
    fn decoded_and_crlf_directive_values_keep_source_bounds() {
        // Entities decode for JS semantics (attribute context), physical
        // CRLF is NOT folded for expressions, and every remapped span
        // still slices to the original bytes.
        let source = "<template><div :ok=\"a &amp;&amp; b\" :x=\"a\r\n && b\"/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let AttributeOrBinding::VBind(ok) = &attrs[0] else {
            unreachable!()
        };
        assert!(
            ok.value
                .as_bin()
                .is_some_and(|bin| matches!(bin.op, BinaryOp::LogicalAnd))
        );
        assert_eq!(at(source, ok.value.span()), "a &amp;&amp; b");
        let AttributeOrBinding::VBind(x) = &attrs[1] else {
            unreachable!();
        };
        let bin = x.value.as_bin().expect("binary after raw CRLF");
        assert_eq!(at(source, bin.right.span()), "b");
        assert_eq!(at(source, x.value.span()), "a\r\n && b");
    }

    #[test]
    fn dynamic_arguments_keep_entity_spellings_in_attribute_names() {
        // The argument is part of the attribute name; only values decode entities.
        let source = r#"<template><div :['&amp;']="v"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let bind = only_bind(&outcome);
        let expr = match &bind.argument {
            Some(StrOrExpr::Expr(expr)) => expr,
            other => panic!("expected expression argument, got {other:?}"),
        };
        let key = expr
            .as_lit()
            .and_then(|literal| literal.as_str())
            .expect("string key");
        assert_eq!(key.value.as_str(), Some("&amp;"));
        let meta = bind.spans.as_deref().expect("directive source");
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!(at(source, arg.content), "'&amp;'");
        assert_eq!(at(source, expr.span()), "'&amp;'");
    }

    #[test]
    fn unicode_names_and_arguments_keep_byte_offsets() {
        // Byte ranges, not char counts: `é` and astral text before a
        // directive must not shift its located syntax.
        // cspell:disable-next-line
        let source = "<template><div ünïcödé=\"é\" :é-foo/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let AttributeOrBinding::VBind(bind) = &attrs[1] else {
            unreachable!()
        };
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!(at(source, meta.name), ":é-foo");
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!(at(source, arg.content), "é-foo");
        let value = bind.value.as_ident().expect("synthetic ident");
        assert_eq!(value.sym, "éFoo");
        assert!(meta.shorthand_synthetic);
    }

    fn only_bind(outcome: &ParseInspection) -> &VBindDirective {
        let [AttributeOrBinding::VBind(bind)] = element(outcome).starting_tag.attributes.as_slice()
        else {
            panic!("{:?}", element(outcome).starting_tag.attributes);
        };
        bind
    }
}
