use std::ops::Range;

use fervid_core::{
    AttributeOrBinding, DirectiveSpans, DirectiveValueSpans, FervidAtom, StrOrExpr, VOnDirective,
    is_js_space,
};
use swc_core::{
    common::{BytePos, DUMMY_SP, Span, comments::SingleThreadedComments},
    ecma::{
        ast::{ArrowFunctionBody, EsVersion, Expr},
        visit::VisitMutWith,
    },
};
use swc_ecma_lexer::{
    Lexer, Parser, StringInput,
    common::parser::{Parser as _, buffer::Buffer as _},
    token::Token,
};

use crate::{
    ParseContext, ParseError, ParseErrorKind,
    attributes::directives::directive::{ParsedArgument, ParsedDirectiveName},
    decode::{DecodeContext, decode_run},
    expression::{js_trim, parse_expr_fast},
    remap::RemapSpans,
    structs::{DirectiveKind, LocatedAttribute, ParseResult, SfcParser},
};

enum ParsedHandler {
    Valid(ArrowFunctionBody),
    Empty,
    Invalid,
}

enum ParseExprResult {
    Valid(Box<Expr>, Vec<ParseError>),
    Invalid(Vec<ParseError>),
    NotEof(Span, Vec<ParseError>),
}

impl SfcParser<'_> {
    pub(crate) fn parse_v_on(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<AttributeOrBinding>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );

        // Warn on the following case: `v-on.stop="listeners"`, as modifiers here
        // do not actually make it to the generated code.
        if argument.is_none() {
            self.warn_on_unused_modifiers(modifiers, DirectiveKind::On, spans.whole);
        }

        let mut handler = None;
        if let Some(value_content) = &attr.value_content {
            handler = match self.parse_v_on_value(
                value_content.to_owned(),
                attr,
                argument.is_some(),
                &mut spans,
            )? {
                ParsedHandler::Valid(arrow_function_body) => Some(arrow_function_body),
                ParsedHandler::Empty => None,
                ParsedHandler::Invalid => return Ok(None),
            }
        } else if argument
            .as_ref()
            .is_none_or(|arg| matches!(&arg.value, StrOrExpr::Expr(_)))
        {
            // Bare `@[foo]` and bare `v-on` are invalid
            self.report_inner_errors(
                ParseContext::DirectiveValue(DirectiveKind::On),
                spans.whole,
                None,
                [self.error_at(
                    ParseErrorKind::DirectiveMissingValue,
                    attr.name.end,
                    attr.name.end,
                )],
            );
            return Ok(None);
        };

        // Prevent the following 3 cases:
        // 1. v-on="" - no handler, no argument and no modifiers;
        // 2. v-on.stop="" - no handler and no argument;
        // 3. @click="" - no handler and no modifiers.
        if handler.is_none() && (argument.is_none() || modifiers.is_empty()) {
            let inner_span = spans.value.as_ref().map(|value| value.trimmed);
            let span = inner_span.unwrap_or_else(|| self.to_swc_span(attr.name.end, attr.name.end));
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::On)),
                outer_span: Some(spans.whole),
                inner_span,
            });
        }

        Ok(Some(AttributeOrBinding::VOn(VOnDirective {
            event: argument.map(|a| a.value),
            handler,
            modifiers: modifiers
                .iter()
                .map(|range| {
                    self.slice_or_error(range.start, range.end)
                        .map(FervidAtom::from)
                })
                .collect::<ParseResult<_>>()?,
            span: spans.whole,
            spans: Some(Box::new(spans)),
        })))
    }

    /// Parses the value of v-on as an ArrowFunctionBody.
    ///
    /// When `has_argument` was passed, it will refuse
    /// to parse as function body and will only parse as Expr.
    /// This is because `v-on="foo(); bar()"` will end up generated
    /// as `toHandlers(foo(); bar())` which is not valid JS.
    /// Fervid therefore considers such combination illegal.
    fn parse_v_on_value(
        &mut self,
        value_content: Range<usize>,
        attr: &LocatedAttribute,
        has_argument: bool,
        spans: &mut DirectiveSpans,
    ) -> ParseResult<ParsedHandler> {
        let trimmed = js_trim(self.src, value_content.clone());
        let inner_span = self.to_swc_span(trimmed.start, trimmed.end);

        // A blank or missing value keeps `handler: None`; that is
        // legal exactly with modifiers (Vue: `@submit.prevent`).
        // The value syntax itself is still recorded: `@x=""` and a
        // valueless `@x` are different inputs.
        spans.value = attr.value_outer.as_ref().map(|syntax| DirectiveValueSpans {
            syntax: self.to_swc_span(syntax.start, syntax.end),
            content: self.to_swc_span(value_content.start, value_content.end),
            trimmed: inner_span,
        });

        if trimmed.is_empty() {
            self.slice_or_error(trimmed.start, trimmed.end)?;
            return Ok(ParsedHandler::Empty);
        }

        // Skip decoding when not needed
        let input = decode_run(self.src, trimmed.clone(), DecodeContext::Attribute, false);

        // HTML-decode the input before passing it to SWC.
        // A failed slice is a broken source-range invariant.
        let decoded = input.ok_or_else(|| {
            self.error_at(
                ParseErrorKind::InvalidSourceRange,
                trimmed.start,
                trimmed.end,
            )
        })?;

        // Decoding has 2 outcomes:
        // 1. Unchanged path when no HTML decoding was needed.
        //    In this case parse the original slice at absolute positions,
        //    avoid extra allocations and re-mapping the spans.
        //
        // 2. Decoded path when HTML decoding had to be done (e.g. `&amp;` was present).
        //    We have to remap spans produced by SWC since they would be different.
        //    E.g. input `bar &amp;&amp; baz` (len 18) decodes to `bar && baz` (len 10),
        //    causing SWC to mis-span everything after the first `&`.
        let decoded_input = decoded.as_str();

        // Check if input is all whitespace and avoid parsing in that case
        if decoded_input.chars().all(is_js_space) {
            return Ok(ParsedHandler::Empty);
        }

        // Decoded path: parse the decoded buffer at its own length,
        // then remap everything.
        // Unchanged path: use absolute positions
        let mut absolute_span = decoded.is_borrowed().then_some(inner_span);
        let mut input_prefix = 0;
        let mut input_span = absolute_span
            .unwrap_or_else(|| Span::new(BytePos(0), BytePos(decoded_input.len() as u32)));

        // Speculatively parse decoded content as Expr.
        // If it doesn't work or leaves trailing tokens,
        // then we have to pay the price and re-parse as ArrowFunctionBody,
        // but we assume that most handlers should be Expressions.
        //
        let parsed_as_expr =
            self.parse_v_on_expr(decoded_input, input_span.lo, input_span.hi, has_argument);

        let reparse_as_arrow =
            has_argument && !matches!(&parsed_as_expr, ParseExprResult::Valid(..));

        // Non-speculative path - re-parse as arrow fn
        let parsed = if reparse_as_arrow {
            const PREFIX: &str = "()=>{\n";
            const SUFFIX: &str = "\n}";
            let arrow = format!("{PREFIX}{decoded_input}{SUFFIX}");

            // Check that length does not overflow when wrapped as arrow
            let input_len = u32::try_from(arrow.len())
                .map_err(|_| ParseError::new(ParseErrorKind::SourceTooLarge, DUMMY_SP))?;

            input_prefix = PREFIX.len();

            if let Some(absolute_span) = absolute_span.as_mut()
                && let Some(lo) = absolute_span.lo.0.checked_sub(input_prefix as u32)
                && let Some(hi) = lo.checked_add(input_len as u32)
            {
                absolute_span.lo = BytePos(lo);
                absolute_span.hi = BytePos(hi);
                input_span.lo = BytePos(lo);
                input_span.hi = BytePos(hi);
            } else {
                absolute_span = None;
                input_span.lo = BytePos(0);
                input_span.hi = BytePos(input_len);
            };

            self.parse_v_on_expr(&arrow, input_span.lo, input_span.hi, false)
        } else {
            parsed_as_expr
        };

        // Create a remapper when it is needed
        let mut remapper = absolute_span
            .is_none()
            .then(|| RemapSpans::with_input_prefix(&decoded, self.base, input_prefix));

        let (mut parsed_handler, errors) = match parsed {
            // Parsed as Expr
            ParseExprResult::Valid(expr, parse_errors) if !reparse_as_arrow => (
                ParsedHandler::Valid(ArrowFunctionBody::Expr(expr)),
                parse_errors,
            ),

            // Parsed as arrow
            ParseExprResult::Valid(expr, parse_errors) => {
                match *expr {
                    // Expression we parsed should be an ArrowExpr
                    Expr::Arrow(arrow)
                        if arrow.span == input_span
                            && arrow.return_type.is_none()
                            && arrow.params.is_empty()
                            && matches!(
                                arrow.body.as_ref(),
                                ArrowFunctionBody::FunctionBody(body)
                                    if Some(body.span.lo.0) == input_span.lo.0.checked_add(input_prefix as u32 - 2)
                                        && body.span.hi == input_span.hi
                            ) =>
                    {
                        (ParsedHandler::Valid(*arrow.body), parse_errors)
                    }

                    // If it is not an ArrowExpr, then something was not parsed correctly
                    _ => (
                        ParsedHandler::Invalid,
                        vec![ParseError::new(ParseErrorKind::DirectiveSyntax, input_span)],
                    ),
                }
            }

            // Hard error
            ParseExprResult::Invalid(parse_errors) => (ParsedHandler::Invalid, parse_errors),

            // Trailing tokens
            ParseExprResult::NotEof(span, mut parse_errors) => {
                parse_errors.push(ParseError::new(
                    ParseErrorKind::UnexpectedTrailingTokens,
                    span,
                ));
                (ParsedHandler::Invalid, parse_errors)
            }
        };

        // Remap error spans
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
            ParseContext::DirectiveValue(DirectiveKind::On),
            spans.whole,
            Some(inner_span),
            errors,
        );

        // Remap handler spans
        if let ParsedHandler::Valid(valid_handler) = &mut parsed_handler {
            if let Some(remapper) = &mut remapper {
                valid_handler.visit_mut_with(remapper);
            }

            // Remap the arrow body span because it includes `{\n` and `\n}`
            if let ArrowFunctionBody::FunctionBody(body) = valid_handler {
                body.span = inner_span;
            }
        }

        Ok(parsed_handler)
    }

    /// Parses the whole input as Expr, returns None
    fn parse_v_on_expr(
        &self,
        content: &str,
        lo: BytePos,
        hi: BytePos,
        skip_non_success_errors: bool,
    ) -> ParseExprResult {
        // TODO: Do we actually need comments here?

        let comments = SingleThreadedComments::default();

        // Try the fast parser first
        if let Some(expr) =
            parse_expr_fast(content, lo, hi, self.options.expression_syntax, &comments)
        {
            return ParseExprResult::Valid(expr, Vec::new());
        }

        let comments = SingleThreadedComments::default();
        let lexer = Lexer::new(
            self.options.expression_syntax,
            EsVersion::latest(),
            StringInput::new(content, lo, hi),
            Some(&comments),
        );
        let mut parser = Parser::new_from(lexer);
        let expr_parse = parser.allow_in_expr(|p| p.parse_expr());

        match expr_parse {
            // When EOF is reached, the whole input was fully parsed as Expr
            Ok(expr) => {
                let is_eof = parser.input().cur() == &Token::Eof;
                let errors = if is_eof || !skip_non_success_errors {
                    parser.take_errors().into_iter().map(From::from).collect()
                } else {
                    Vec::new()
                };

                if is_eof {
                    ParseExprResult::Valid(expr, errors)
                } else {
                    // Not fully parsed - skip
                    ParseExprResult::NotEof(parser.input().cur_span(), errors)
                }
            }

            // Breaking error
            Err(err) => {
                let errors = if skip_non_success_errors {
                    Vec::new()
                } else {
                    std::iter::once(err)
                        .chain(parser.take_errors())
                        .map(From::from)
                        .collect()
                };
                ParseExprResult::Invalid(errors)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::{AttributeOrBinding, StrOrExpr, VOnDirective};
    use swc_core::{
        common::Spanned,
        ecma::ast::{ArrowFunctionBody, BinaryOp},
    };

    use super::super::test_utils::{
        at, directive_diags, element, parse, test_parse_into_attr_or_binding,
    };
    use super::{DirectiveKind, ParseErrorKind};

    #[test]
    fn it_parses_v_on() {
        assert!(matches!(
            test_parse_into_attr_or_binding("v-on", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: None,
                handler: Some(_),
                modifiers,
                ..
            })) if modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("v-on:click", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@click", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@click.mod1.mod2", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.len() == 2
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click.click]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_member() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click[click]]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_member() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click].mod1", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_ident() && modifiers.len() == 1
        ));
    }

    #[test]
    fn on_forms_and_modifier_only_handlers() {
        let source = r#"<template><div @click="h" v-on:click.stop.prevent="h" @[e]="h" @submit.prevent=""/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        assert_eq!(attrs.len(), 4);

        let AttributeOrBinding::VOn(first) = &attrs[0] else {
            unreachable!()
        };
        assert!(matches!(first.event, Some(StrOrExpr::Str(_))));
        assert!(matches!(
            &first.handler,
            Some(ArrowFunctionBody::Expr(expr)) if expr.is_ident()
        ));

        let AttributeOrBinding::VOn(long) = &attrs[1] else {
            unreachable!()
        };
        let mods: Vec<String> = long.modifiers.iter().map(|m| m.to_string()).collect();
        assert_eq!(mods, vec!["stop", "prevent"]);
        let meta = long.spans.as_deref().expect("directive source");
        assert_eq!(at(source, meta.prefix), "v-on");
        assert_eq!(at(source, meta.modifiers[0]), "stop");
        assert_eq!(at(source, meta.modifiers[1]), "prevent");

        let AttributeOrBinding::VOn(dynamic) = &attrs[2] else {
            unreachable!()
        };
        assert!(matches!(dynamic.event, Some(StrOrExpr::Expr(_))));

        // Modifier-only handler: accepted with `handler: None` and the
        // blank value syntax still recorded.
        let AttributeOrBinding::VOn(blank) = &attrs[3] else {
            unreachable!()
        };
        assert!(blank.handler.is_none());
        let meta = blank.spans.as_deref().expect("directive source");
        let value = meta.value.as_ref().expect("blank value syntax");
        assert_eq!(at(source, value.content), "");
        assert_eq!(value.trimmed.hi, value.trimmed.lo);
    }

    #[test]
    fn on_parses_unparenthesized_in_expressions() {
        let source = r#"<template><input @change="'value' in $event.target && save($event.target.value)" v-on="'value' in field ? editableListeners : readOnlyListeners"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let [AttributeOrBinding::VOn(named), AttributeOrBinding::VOn(map)] =
            element(&outcome).starting_tag.attributes.as_slice()
        else {
            panic!("expected a named listener and a listener map");
        };
        let Some(ArrowFunctionBody::Expr(handler)) = &named.handler else {
            panic!("expected an expression handler");
        };
        let guard = handler.as_bin().expect("logical expression");
        assert_eq!(guard.op, BinaryOp::LogicalAnd);
        let membership = guard.left.as_bin().expect("membership test");
        assert_eq!(membership.op, BinaryOp::In);
        assert_eq!(at(source, membership.span), "'value' in $event.target");

        assert!(map.event.is_none());
        let Some(ArrowFunctionBody::Expr(listeners)) = &map.handler else {
            panic!("expected a listener map expression");
        };
        let choice = listeners.as_cond().expect("conditional expression");
        let membership = choice.test.as_bin().expect("membership test");
        assert_eq!(membership.op, BinaryOp::In);
        assert_eq!(at(source, membership.span), "'value' in field");
    }

    #[test]
    fn on_without_handler_or_modifiers_diagnoses() {
        let source = "<template><div @click @click=\"\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![
                (DirectiveKind::On, ParseErrorKind::DirectiveMissingValue),
                (DirectiveKind::On, ParseErrorKind::DirectiveMissingValue),
            ]
        );
        let [
            AttributeOrBinding::VOn(bare),
            AttributeOrBinding::VOn(blank),
        ] = element(&outcome).starting_tag.attributes.as_slice()
        else {
            panic!("expected both directives in the partial tree");
        };
        assert!(bare.handler.is_none());
        assert!(blank.handler.is_none());
        assert!(bare.spans.as_ref().unwrap().value.is_none());
        let blank_value = blank.spans.as_ref().unwrap().value.as_ref().unwrap();
        assert_eq!(at(source, blank_value.syntax), r#""""#);
        assert_eq!(at(source, blank_value.content), "");
    }

    #[test]
    fn multi_statement_handlers_keep_all_statements_and_source_spans() {
        for first in ["a(&quot;x&quot;)", "a()"] {
            let source = format!(r#"<template><div @click="{first}; b() "/></template>"#);
            let outcome = parse(&source);
            assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
            let [AttributeOrBinding::VOn(directive)] =
                element(&outcome).starting_tag.attributes.as_slice()
            else {
                panic!("expected a v-on directive");
            };
            let Some(ArrowFunctionBody::FunctionBody(body)) = &directive.handler else {
                panic!("expected a statement body");
            };
            let [
                swc_core::ecma::ast::Stmt::Expr(a),
                swc_core::ecma::ast::Stmt::Expr(b),
            ] = body.stmts.as_slice()
            else {
                panic!("expected both expression statements");
            };
            assert!(a.expr.is_call());
            assert!(b.expr.is_call());
            assert_eq!(at(&source, a.expr.span()), first);
            assert_eq!(at(&source, b.expr.span()), "b()");
            let spans = directive.spans.as_ref().unwrap();
            assert_eq!(
                at(&source, spans.whole),
                format!(r#"@click="{first}; b() ""#)
            );
            let trimmed = spans.value.as_ref().unwrap().trimmed;
            assert_eq!(at(&source, trimmed), format!("{first}; b()"));
            assert_eq!(body.span, trimmed, "{first}");
        }
    }
}
