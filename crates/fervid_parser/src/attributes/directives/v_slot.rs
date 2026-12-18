use std::ops::Range;

use fervid_core::{DirectiveSpans, VSlotDirective, is_js_space};
use fxhash::FxHashSet;
use swc_core::common::comments::SingleThreadedComments;
use swc_core::common::{BytePos, DUMMY_SP, Span};
use swc_core::ecma::ast::{ArrowFunctionBody, Expr, Pat};
use swc_core::ecma::utils::for_each_binding_ident;
use swc_core::ecma::visit::VisitMutWith;
use swc_ecma_lexer::common::parser::Parser as _;
use swc_ecma_lexer::common::parser::buffer::Buffer;
use swc_ecma_lexer::token::Token;
use swc_ecma_lexer::{Lexer, Parser, StringInput};

use super::directive::{ParsedArgument, ParsedDirectiveName};
use crate::decode::{DecodeContext, decode_run};
use crate::remap::RemapSpans;
use crate::structs::ParseResult;
use crate::structs::{DirectiveKind, LocatedAttribute, SfcParser};
use crate::{ParseContext, ParseError, ParseErrorKind};

enum SlotValueParseResult {
    Empty,
    Valid(Vec<Pat>),
    Invalid,
}

impl SfcParser<'_> {
    pub(super) fn build_v_slot(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<VSlotDirective>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );

        // Warn on syntax like that: `#[name].unused`,
        // because only static slot (`#foo.bar`) includes dot into its name,
        // the dynamic argument will skip modifiers
        self.warn_on_unused_modifiers(modifiers, DirectiveKind::Slot, spans.whole);

        let value = match self.parse_v_slot_value(attr, &mut spans)? {
            SlotValueParseResult::Empty => Vec::new(),
            SlotValueParseResult::Valid(pat) => pat,
            SlotValueParseResult::Invalid => return Ok(None),
        };

        Ok(Some(VSlotDirective {
            slot_name: argument.map(|a| a.value),
            value,
            spans: Some(Box::new(spans)),
        }))
    }

    /// Parses the value of `v-slot` directive as arrow function params
    fn parse_v_slot_value(
        &mut self,
        attr: &LocatedAttribute,
        directive_spans: &mut DirectiveSpans,
    ) -> Result<SlotValueParseResult, ParseError> {
        let (trimmed, value_spans) = match self.directive_value(attr) {
            Some(v) => v,
            None => return Ok(SlotValueParseResult::Empty),
        };

        let inner_span = value_spans.trimmed;
        let outer_span = directive_spans.whole;
        directive_spans.value = Some(value_spans);

        // Decode value
        let Some(decoded) = decode_run(self.src, trimmed.clone(), DecodeContext::Attribute, false)
        else {
            // Decode only fails on invalid ranges - this is an invariant break
            return Err(ParseError {
                kind: ParseErrorKind::InvalidSourceRange,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::Slot)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
        };

        // Check that value is not empty and not all whitespace
        // (e.g. `&nbsp;` decodes to whitespace).
        // This is accepted by vuejs-core, we also accept it.
        if decoded.as_str().chars().all(is_js_space) {
            return Ok(SlotValueParseResult::Empty);
        }

        // Wrap input as arrow function params
        let input = format!("({})=>{{}}", decoded.as_str());

        // Compute spans with respect to the synthetic arrow around the input,
        // i.e. subtract 1 (`(`) from `lo` and add 5 (`)=>{}`) to `hi`
        let input_len = u32::try_from(input.len())
            .map_err(|_| ParseError::new(ParseErrorKind::SourceTooLarge, DUMMY_SP))?;
        let absolute_span = if decoded.is_borrowed() {
            inner_span.lo.0.checked_sub(1).and_then(|lo| {
                lo.checked_add(input_len).map(|hi| Span {
                    lo: BytePos(lo),
                    hi: BytePos(hi),
                })
            })
        } else {
            None
        };
        let input_span = absolute_span.unwrap_or(Span {
            lo: BytePos(0),
            hi: BytePos(input_len),
        });

        // TODO Comments - correct or can be reused somehow? What to do next with them?
        let comments = SingleThreadedComments::default();

        let lexer = Lexer::new(
            self.options.expression_syntax,
            Default::default(),
            StringInput::new(&input, input_span.lo, input_span.hi),
            Some(&comments),
        );
        let mut parser = Parser::new_from(lexer);

        // Parse the arrow expression
        let result = parser
            .parse_expr()
            .map_err(ParseError::from)
            .and_then(|expr| {
                if *parser.input().cur() != Token::Eof {
                    return Err(ParseError::new(
                        ParseErrorKind::UnexpectedTrailingTokens,
                        parser.input().cur_span(),
                    ));
                }

                match *expr {
                    // Expression we parsed should be an ArrowExpr
                    Expr::Arrow(arrow)
                        if arrow.span == input_span
                            && arrow.return_type.is_none()
                            && matches!(
                                arrow.body.as_ref(),
                                ArrowFunctionBody::FunctionBody(body)
                                    if body.span.lo.0.checked_add(2) == Some(input_span.hi.0)
                                        && body.span.hi == input_span.hi
                            ) =>
                    {
                        Ok(arrow.params)
                    }

                    // If it is not an ArrowExpr, then something was not parsed correctly
                    _ => Err(ParseError::new(ParseErrorKind::DirectiveSyntax, input_span)),
                }
            });

        let (params, hard_error) = match result {
            Ok(params) => (Some(params), None),
            Err(error) => (None, Some(error)),
        };

        // Take errors regardless of the result, including the hard error.
        // This also takes recovered errors like `/foo/gg`, which has a duplicate RegEx flag.
        let mut errors: Vec<ParseError> = parser
            .take_errors()
            .into_iter()
            .map(ParseError::from)
            .chain(hard_error)
            .collect();

        // Do the duplicate params check as in Babel
        // https://github.com/babel/babel/blob/25903a25fcce1692b5ba20906f33d7a66890b39d/packages/babel-parser/src/parser/expression.ts#L2766-L2790
        // https://github.com/babel/babel/blob/25903a25fcce1692b5ba20906f33d7a66890b39d/packages/babel-parser/src/parser/lval.ts#L793-L801
        if let Some(params) = &params
            && !matches!(params.as_slice(), [] | [Pat::Ident(_)])
        {
            let mut seen = FxHashSet::default();
            for param in params {
                for_each_binding_ident(param, |binding| {
                    if !seen.insert(binding.id.sym.clone()) {
                        errors.push(ParseError::new(
                            ParseErrorKind::DuplicateSlotParameter,
                            binding.id.span,
                        ));
                    }
                });
            }
        }

        // Create a remapper when it is needed
        let mut remapper = absolute_span
            .is_none()
            .then(|| RemapSpans::with_input_prefix(&decoded, self.base, 1));

        let errors = errors.into_iter().map(|mut error| {
            error.span = if let Some(ref mut remapper) = remapper {
                remapper.remap_span(error.span)
            } else {
                Span::new(
                    error.span.lo.clamp(inner_span.lo, inner_span.hi),
                    error.span.hi.clamp(inner_span.lo, inner_span.hi),
                )
            };
            error
        });

        self.report_inner_errors(
            ParseContext::DirectiveValue(DirectiveKind::Slot),
            outer_span,
            Some(inner_span),
            errors,
        );

        let Some(mut params) = params else {
            return Ok(SlotValueParseResult::Invalid);
        };

        // Remap param spans
        if let Some(remap) = remapper.as_mut() {
            for param in &mut params {
                param.visit_mut_with(remap);
            }
        }

        Ok(SlotValueParseResult::Valid(params))
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::{Node, StrOrExpr, VSlotDirective};
    use swc_core::ecma::ast::Pat;

    use super::super::test_utils::{
        at, directive_diags, element, parse, test_parse_into_vue_directive,
    };
    use crate::structs::DirectiveKind;
    use crate::{ParseContext, ParseErrorKind};

    #[test]
    fn it_parses_v_slot() {
        fn test_parse_into_slot(name: &str, value: &str) -> VSlotDirective {
            let directives = test_parse_into_vue_directive(name, value);
            let slot = directives.v_slot.expect("Slot directive should exist");
            assert!(slot.spans.is_some());
            slot
        }

        fn is_ident_scope(value: &[Pat]) -> bool {
            matches!(value, [pat] if pat.is_ident())
        }

        assert!(matches!(
            test_parse_into_slot("v-slot", ""),
            VSlotDirective {
                slot_name: None,
                value,
                ..
            } if value.is_empty()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot", "value"),
            VSlotDirective {
                slot_name: None,
                value,
                ..
            } if is_ident_scope(&value)
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:default", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Str(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.value == "default"
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_ident()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot.name]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot[name]]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("#default", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Str(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.value == "default"
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_ident()
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot.name]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot[name]]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value,
                ..
            } if is_ident_scope(&value) && name.is_member()
        ));
    }

    #[test]
    fn static_slot_names_preserve_dots() {
        for name in ["#default.foo", "v-slot:default.foo"] {
            let source = format!("<template><Child {name}/></template>");
            let parsed = crate::parse_sfc(&source).expect("valid dotted slot name");
            assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
            let template = parsed.descriptor.template.expect("template");
            let [Node::Element(child)] = template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice()
            else {
                panic!("expected Child");
            };
            let slot = child
                .starting_tag
                .directives
                .as_ref()
                .and_then(|directives| directives.v_slot.as_ref())
                .expect("slot directive");
            assert!(matches!(
                &slot.slot_name,
                Some(StrOrExpr::Str(name)) if name.value == "default.foo"
            ));
            let spans = slot.spans.as_ref().expect("located slot syntax");
            let argument = spans.argument.as_ref().expect("slot argument");
            assert_eq!(at(&source, argument.content), "default.foo");
            assert!(spans.modifiers.is_empty());
        }
    }

    #[test]
    fn slot_carries_located_syntax() {
        let source = r#"<template><Child #[slot.name]=" { item } "/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let slot = element(&outcome)
            .starting_tag
            .directives
            .as_ref()
            .and_then(|directives| directives.v_slot.as_ref())
            .expect("slot directive");
        let spans = slot.spans.as_ref().expect("located slot syntax");
        let argument = spans.argument.as_ref().expect("slot argument");
        let value = spans.value.as_ref().expect("slot value");
        assert!(matches!(slot.slot_name.as_ref(), Some(StrOrExpr::Expr(expr)) if expr.is_member()));
        assert_eq!(at(source, spans.whole), r#"#[slot.name]=" { item } ""#);
        assert_eq!(at(source, spans.name), "#[slot.name]");
        assert_eq!(at(source, spans.prefix), "#");
        assert_eq!(at(source, argument.outer), "[slot.name]");
        assert_eq!(at(source, argument.content), "slot.name");
        assert_eq!(at(source, value.syntax), r#"" { item } ""#);
        assert_eq!(at(source, value.content), " { item } ");
        assert_eq!(at(source, value.trimmed), "{ item }");
    }

    #[test]
    fn slot_warns_about_unsupported_suffix_and_rejects_malformed_modifier() {
        // Not valid here because `.name` is a modifier.
        // vuejs-core has a bug here - it compiles as <slot content><anything after>,
        // so for this input it becomes `slot.name`, but ...
        let source = "<template><Child #[slot].name/></template>";
        let outcome = parse(source);
        assert!(outcome.hard_error.is_none());
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let [warning] = outcome.warnings.as_slice() else {
            panic!("expected one modifier warning, got {:?}", outcome.warnings);
        };
        assert_eq!(warning.kind, ParseErrorKind::DirectiveUnsupportedModifiers);
        assert_eq!(at(source, warning.span), ".name");
        let slot = element(&outcome)
            .starting_tag
            .directives
            .as_ref()
            .and_then(|directives| directives.v_slot.as_ref())
            .expect("slot directive");
        assert!(matches!(
            &slot.slot_name,
            Some(StrOrExpr::Expr(expr)) if expr.as_ident().is_some_and(|id| id.sym == "slot")
        ));

        // ... for this input it becomes `slot.name.` which is obviously not valid JS
        let outcome = parse("<template><Child #[slot.name]./></template>");
        assert_eq!(
            directive_diags(&outcome),
            [(DirectiveKind::Slot, ParseErrorKind::DirectiveSyntaxModifier)]
        );
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    }

    #[test]
    fn slot_reports_duplicate_parameter_bindings() {
        for (value, duplicate) in [("a, a", "a"), ("a, { [a]: item = a, x: &#97; }", "&#97;")] {
            let source = format!(r#"<template><Child v-slot="{value}"/></template>"#);
            let outcome = parse(&source);
            let [error] = outcome.diagnostics.as_slice() else {
                panic!(
                    "expected one duplicate diagnostic, got {:?}",
                    outcome.diagnostics
                );
            };
            assert_eq!(error.kind, ParseErrorKind::DuplicateSlotParameter);
            assert_eq!(
                error.context,
                Some(ParseContext::DirectiveValue(DirectiveKind::Slot))
            );
            assert_eq!(at(&source, error.span), duplicate);
            let duplicate_start = source.find(value).unwrap() + value.rfind(duplicate).unwrap();
            assert_eq!(error.span.lo.0 as usize - 1, duplicate_start);
        }
    }
}
