use std::ops::Range;

use fervid_core::{DirectiveValueSpans, ForParseResult, VForDirective, is_js_space};
use swc_core::{
    common::{BytePos, Span, comments::SingleThreadedComments},
    ecma::{
        ast::{AssignOp, AssignPat, Pat, RestPat},
        visit::VisitMutWith,
    },
};
use swc_ecma_lexer::{
    Lexer, Parser, StringInput, Syntax,
    common::{
        input::Tokens,
        parser::{
            Parser as ParserTrait, buffer::Buffer as ParserBuffer, expr::parse_assignment_expr,
            pat::parse_binding_pat_or_ident, typescript::try_parse_ts_type_ann,
        },
    },
    token::{IdentLike, Keyword, KnownIdent, Token, TokenAndSpan, Word},
};

use crate::{
    DirectiveKind, ParseContext, ParseError,
    attributes::directives::directive::{ParsedArgument, ParsedDirectiveName},
    decode::{DecodeContext, decode_run},
    error::ParseErrorKind,
    expression::js_trim,
    remap::{RemapSpans, remap_error_span},
    structs::{LocatedAttribute, ParseResult, SfcParser},
};

impl SfcParser<'_> {
    /// Parses v-for directive
    pub(crate) fn parse_v_for(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<VForDirective>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );
        let outer_span = spans.whole;

        // Warn on unexpected directive argument or modifiers
        self.warn_on_unused_argument(argument.as_ref(), DirectiveKind::For, outer_span);
        self.warn_on_unused_modifiers(modifiers, DirectiveKind::For, outer_span);

        let Some(content) = &attr.value_content else {
            let inner_span = self.to_swc_span(attr.name.end, attr.name.end);
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
            return Ok(None);
        };

        // Trim and compute spans
        let trimmed = js_trim(self.src, content.clone());
        let inner_span = self.to_swc_span(trimmed.start, trimmed.end);
        let content_span = self.to_swc_span(content.start, content.end);
        spans.value = Some(DirectiveValueSpans {
            syntax: attr
                .value_outer
                .as_ref()
                .map_or(content_span, |v| self.to_swc_span(v.start, v.end)),
            content: content_span,
            trimmed: inner_span,
        });

        // Decode value
        let Some(decoded) = decode_run(self.src, trimmed.clone(), DecodeContext::Attribute, false)
        else {
            // Decode only fails on invalid ranges - this is an invariant break
            return Err(ParseError {
                kind: ParseErrorKind::InvalidSourceRange,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
        };

        // Check that value is not empty and not all whitespace
        // (e.g. `&nbsp;` decodes to whitespace)
        if decoded.as_str().chars().all(is_js_space) {
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
            return Ok(None);
        }

        let needs_remap = !decoded.is_borrowed();
        let decoded_span = if needs_remap {
            Span::new(BytePos(0), BytePos(decoded.as_str().len() as u32))
        } else {
            inner_span
        };

        // TODO Comments - correct or can be reused somehow? What to do next with them?
        let comments = SingleThreadedComments::default();
        let mut value_errors = Vec::new();
        let parsed_result =
            parse_v_for(decoded.as_str(), decoded_span, &comments, &mut value_errors);

        // Remap and report recovered errors
        if !value_errors.is_empty() {
            if needs_remap {
                for error in value_errors.iter_mut() {
                    remap_error_span(error, &decoded, self.base);
                }
            }
            self.report_inner_errors(
                ParseContext::DirectiveValue(DirectiveKind::For),
                outer_span,
                Some(inner_span),
                value_errors,
            );
        }

        let mut parsed = match parsed_result {
            Ok(value) => value,
            Err(mut e) => {
                if needs_remap {
                    remap_error_span(&mut e, &decoded, self.base);
                }

                self.report_inner_errors(
                    ParseContext::DirectiveValue(DirectiveKind::For),
                    outer_span,
                    Some(inner_span),
                    [e],
                );
                return Ok(None);
            }
        };

        // Remap value
        if needs_remap {
            let mut remap = RemapSpans::new(&decoded, self.base);
            parsed.source.visit_mut_with(&mut remap);
            parsed.value.visit_mut_with(&mut remap);

            if let Some(key) = parsed.key.as_mut() {
                key.visit_mut_with(&mut remap);
            }
            if let Some(index) = parsed.index.as_mut() {
                index.visit_mut_with(&mut remap);
            }
        }

        Ok(Some(VForDirective {
            parse_result: Box::new(parsed),
            patch_flags: Default::default(),
            span: outer_span,
            spans: Some(Box::new(spans.into())),
        }))
    }
}

pub fn parse_v_for(
    raw: &str,
    span: Span,
    comments: &SingleThreadedComments,
    errors: &mut Vec<ParseError>,
) -> Result<ForParseResult, ParseError> {
    let lexer = Lexer::new(
        Syntax::Typescript(Default::default()),
        Default::default(),
        StringInput::new(raw, span.lo, span.hi),
        Some(comments),
    );
    let mut parser = Parser::new_from(lexer);

    let parsed = parse_body(&mut parser, raw, span);

    // Take errors regardless of the result.
    // This takes recovered errors like `/foo/gg`, which has a duplicate RegEx flag.
    errors.extend(parser.take_errors().into_iter().map(From::from));

    parsed
}

fn parse_body<I: Tokens<TokenAndSpan>>(
    p: &mut Parser<I>,
    raw: &str,
    span: Span,
) -> Result<ForParseResult, ParseError> {
    let parenthesized = p.input_mut().eat(&Token::LParen);
    let mut aliases = Vec::with_capacity(3);
    let mut last_comma = None;

    loop {
        if aliases.len() == 3 {
            return Err(fail(p, ParseErrorKind::VForTooManyAliasSlots));
        }
        let cur = p.input().cur();
        let empty = cur == &Token::Comma
            || (parenthesized && cur == &Token::RParen)
            || (!parenthesized && is_in_token(cur) && !aliases.is_empty());
        if empty {
            if aliases.is_empty() {
                return Err(fail(p, ParseErrorKind::VForMissingValueAlias));
            }
            aliases.push(None);
        } else {
            aliases.push(Some(parse_binding_param(p, parenthesized)?));
        }

        if p.input().cur() != &Token::Comma {
            break;
        }
        if aliases
            .last()
            .and_then(Option::as_deref)
            .is_some_and(Pat::is_rest)
        {
            return Err(fail(p, ParseErrorKind::VForCommaAfterRestAlias));
        }
        last_comma = Some(p.input().cur_span());
        p.input_mut().bump();
    }

    let at_alias_end = if parenthesized {
        p.input().cur() == &Token::RParen
    } else {
        is_delimiter_token(p.input().cur())
    };
    if !at_alias_end {
        // `value, of rows` and `(value, of rows)` parse `of` as another binding
        // We find the `,` before `of` and report it as an error.
        // Maybe we can simply recover from that and interpret as `(value, ) of rows`
        // but I'd argue this case causes ambiguity and should be resolved by user,
        // as it can be a genuine error that they wanted to add key but forgot.
        if let Some(comma) = last_comma {
            let last_is_plain_of = aliases
                .last()
                .and_then(Option::as_deref)
                .and_then(Pat::as_ident)
                .is_some_and(|ident| {
                    ident.id.sym == "of" && ident.type_ann.is_none() && !ident.id.optional
                });
            if last_is_plain_of {
                return Err(ParseError::new(
                    ParseErrorKind::VForUnexpectedCommaBeforeOf,
                    comma,
                ));
            }
        }
    }

    if parenthesized {
        expect(
            p,
            Token::RParen,
            ParseErrorKind::VForExpectedClosingAliasParenthesis,
        )?;
    }

    // Check delimiter and whitespace around it
    if !is_delimiter_token(p.input().cur()) {
        return Err(fail(p, ParseErrorKind::VForExpectedDelimiter));
    }
    let delimiter = p.input().cur_span();
    let lo = delimiter.lo.0.saturating_sub(span.lo.0) as usize;
    let hi = delimiter.hi.0.saturating_sub(span.lo.0) as usize;
    if !matches!(raw.get(lo..hi), Some("in" | "of"))
        || !raw
            .get(..lo)
            .and_then(|s| s.chars().next_back())
            .is_some_and(is_js_space)
        || !raw
            .get(hi..)
            .and_then(|s| s.chars().next())
            .is_some_and(is_js_space)
    {
        return Err(fail(p, ParseErrorKind::VForDelimiterRequiresWhitespace));
    }
    p.input_mut().bump();

    // Parse source as Expr
    let source = p.allow_in_expr(|p| p.parse_expr())?;
    if *p.input().cur() != Token::Eof {
        return Err(fail(p, ParseErrorKind::UnexpectedTrailingTokens));
    }

    let mut aliases = aliases.into_iter();
    let Some(Some(value)) = aliases.next() else {
        return Err(fail(p, ParseErrorKind::VForMissingValueAlias));
    };
    Ok(ForParseResult {
        source,
        value,
        key: aliases.next().flatten(),
        index: aliases.next().flatten(),
        finalized: false,
        finalized_is_dynamic: false,
        source_const_type: Default::default(),
    })
}

/// This functions's goal is to parse `Pat` to later be used in function params
fn parse_binding_param<I: Tokens<TokenAndSpan>>(
    p: &mut Parser<I>,
    allow_in: bool,
) -> Result<Box<Pat>, ParseError> {
    let start = p.cur_pos();
    let rest = p.input_mut().eat(&Token::DotDotDot);
    let dot3_token = p.input().prev_span();

    // SWC builds nested destructuring, computed keys and nested defaults directly
    let mut pattern = parse_binding_pat_or_ident(p, false)?;
    let optional = p.input_mut().eat(&Token::QuestionMark);
    if optional {
        match &mut pattern {
            Pat::Ident(ident) => ident.id.optional = true,
            Pat::Array(array) => array.optional = true,
            Pat::Object(object) => object.optional = true,
            _ => return Err(fail(p, ParseErrorKind::InvalidOptionalAlias)),
        }
        if rest {
            return Err(fail(p, ParseErrorKind::RestAliasCannotBeOptional));
        }
    }

    // Delegate type grammar to SWC too, including generic/conditional/function types
    let type_ann = try_parse_ts_type_ann(p)?;
    let end = p.input().prev_span().hi;
    if rest {
        pattern = Pat::Rest(RestPat {
            span: Span::new(start, end),
            dot3_token,
            arg: Box::new(pattern),
            type_ann,
        });
    } else {
        match &mut pattern {
            Pat::Ident(ident) => ident.type_ann = type_ann,
            Pat::Array(array) => {
                array.type_ann = type_ann;
                array.span.hi = end;
            }
            Pat::Object(object) => {
                object.type_ann = type_ann;
                object.span.hi = end;
            }
            _ => return Err(fail(p, ParseErrorKind::ExpectedBindingPattern)),
        }
    }

    if p.input_mut().eat(&Token::AssignOp(AssignOp::Assign)) {
        if rest {
            return Err(fail(p, ParseErrorKind::RestAliasCannotHaveDefault));
        }
        if optional {
            return Err(fail(p, ParseErrorKind::OptionalAliasCannotHaveDefault));
        }
        // Guide SWC parser about whether `in` should be consumed during parsing of assignment
        // expression, or not. We use the heuristic of alias being parenthesized - if it is,
        // let the parser consume `in`. If not - disallow so that it doesn't greedily consume
        // the `in` before the source.

        // value = key in object in rows
        // └─ alias ─┘    └─ source ───┘

        // (value = key in object) in rows
        //  └────── alias ───────┘    └source
        let right = if allow_in {
            p.allow_in_expr(parse_assignment_expr)?
        } else {
            p.disallow_in_expr(parse_assignment_expr)?
        };
        pattern = Pat::Assign(AssignPat {
            span: Span::new(start, p.input().prev_span().hi),
            left: Box::new(pattern),
            right,
        });
    }
    Ok(Box::new(pattern))
}

fn is_in_token(token: &Token) -> bool {
    matches!(token, Token::Word(Word::Keyword(Keyword::In)))
}

fn is_of_token(token: &Token) -> bool {
    matches!(
        token,
        Token::Word(Word::Ident(IdentLike::Known(KnownIdent::Of)))
    )
}

fn is_delimiter_token(token: &Token) -> bool {
    is_in_token(token) || is_of_token(token)
}

fn expect<I: Tokens<TokenAndSpan>>(
    p: &mut Parser<I>,
    token: Token,
    kind: ParseErrorKind,
) -> Result<(), ParseError> {
    if p.input_mut().eat(&token) {
        Ok(())
    } else {
        Err(fail(p, kind))
    }
}

fn fail<I: Tokens<TokenAndSpan>>(p: &Parser<I>, kind: ParseErrorKind) -> ParseError {
    ParseError::new(kind, p.input().cur_span())
}

#[cfg(test)]
mod tests {
    use swc_core::common::{BytePos, Spanned};

    use super::super::test_utils::{at, element, parse, test_parse_into_vue_directive};
    use super::*;
    use crate::tests::ParseInspection;

    #[test]
    fn it_parses_v_for() {
        let directives = test_parse_into_vue_directive("v-for", "(value, key, index) in source");
        let result = directives
            .v_for
            .expect("v-for directive should exist")
            .parse_result;

        assert!(result.source.as_ident().is_some_and(|v| v.sym == "source"));
        assert!(result.value.as_ident().is_some_and(|v| v.sym == "value"));
        assert!(
            result
                .key
                .as_deref()
                .and_then(Pat::as_ident)
                .is_some_and(|v| v.sym == "key")
        );
        assert!(
            result
                .index
                .as_deref()
                .and_then(Pat::as_ident)
                .is_some_and(|v| v.sym == "index")
        );
        assert!(!result.finalized);

        let directives = test_parse_into_vue_directive("v-for", "([a, b], i) of items");
        let result = directives
            .v_for
            .expect("v-for directive should exist")
            .parse_result;
        assert!(result.value.is_array());
        assert!(result.key.as_deref().is_some_and(Pat::is_ident));
        assert!(result.index.is_none());
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/transforms/vFor.spec.ts#L328-L474
    // Adaptation: native patterns/expressions and one-based byte spans replace Vue loc
    // SFC wrapper shifts upstream offsets by 10; inputs inside wrapper stay unchanged
    #[test]
    fn value_and_source() {
        check_v_for_template_locations("<span v-for=\"item in items\" />", "item", None, None);
    }

    #[test]
    fn bracketed_value() {
        check_v_for_template_locations("<span v-for=\"( item ) in items\" />", "item", None, None);
    }

    #[test]
    fn de_structured_value() {
        check_v_for_template_locations(
            "<span v-for=\"(  { id, key }) in items\" />",
            "{ id, key }",
            None,
            None,
        );
    }

    #[test]
    fn bracketed_value_key_index() {
        check_v_for_template_locations(
            "<span v-for=\"( item, key, index ) in items\" />",
            "item",
            Some("key"),
            Some("index"),
        );
    }

    #[test]
    fn skipped_key() {
        check_v_for_template_locations(
            "<span v-for=\"( item,, index ) in items\" />",
            "item",
            None,
            Some("index"),
        );
    }

    // Single quotes and a preceding attribute shift the value start
    #[test]
    fn single_quoted_value_after_other_attribute() {
        check_v_for_template_locations(
            "<span id=\"a\" v-for='( item ) in items' />",
            "item",
            None,
            None,
        );
    }

    // HTML whitespace and newlines around `=` must not shift value spans
    #[test]
    fn whitespace_around_equals_double_quoted() {
        check_v_for_template_locations(
            "<span v-for\n=\t\"item in items\"\n />",
            "item",
            None,
            None,
        );
    }

    #[test]
    fn whitespace_around_equals_single_quoted() {
        check_v_for_template_locations("<span v-for = 'item in items' />", "item", None, None);
    }

    // CRLF inside the value must retain the original offsets for `item` and `items`
    #[test]
    fn crlf_inside_value_keeps_exact_spans() {
        check_v_for_template_locations("<span v-for=\"item\r\n in items\" />", "item", None, None);
    }

    // A raw `&&` is not a character reference, so the raw slice
    // is lexed and every span after the CRLF keeps its real source offset
    #[test]
    fn raw_logical_and_after_crlf_keeps_exact_spans() {
        let source = String::from(
            "<template><span v-for=\"item\r\n in rows.filter(x => x.ok && ready)\" /></template>",
        );
        let outcome = parse(&source);
        let result = v_for_result(&outcome);
        let call = result.source.as_call().expect("call source expression");
        for (span, expected) in [
            (result.value.span(), "item"),
            (call.span(), "rows.filter(x => x.ok && ready)"),
        ] {
            let offset = source.find(expected).expect("expected source text");
            assert_eq!(
                span,
                Span::new(
                    BytePos(offset as u32 + 1),
                    BytePos((offset + expected.len()) as u32 + 1)
                ),
                "{expected}"
            );
            assert_eq!(at(&source, span), expected);
        }
    }

    // Decode `&&` after CRLF and keep spans in the original source
    #[test]
    fn crlf_with_decoded_entity_keeps_logical_and_expression() {
        let source =
            String::from("<template><span v-for=\"item\r\n in a &amp;&amp; b\" /></template>");
        let outcome = parse(&source);
        let result = v_for_result(&outcome);
        let bin = result
            .source
            .as_bin()
            .expect("decoded && binary expression");
        assert!(matches!(bin.op, swc_core::ecma::ast::BinaryOp::LogicalAnd));
        assert!(result.value.as_ident().is_some_and(|id| id.sym == "item"));
        assert_eq!(at(&source, result.value.span()), "item");
        assert_eq!(at(&source, bin.span), "a &amp;&amp; b");
        assert_eq!(at(&source, bin.left.span()), "a");
        assert_eq!(at(&source, bin.right.span()), "b");
    }

    fn v_for_result(outcome: &ParseInspection) -> &ForParseResult {
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        &element(outcome)
            .starting_tag
            .directives
            .as_ref()
            .expect("Expected directives")
            .v_for
            .as_ref()
            .expect("Expected v-for")
            .parse_result
    }

    fn check_v_for_template_locations(
        input: &str,
        value: &str,
        key: Option<&str>,
        index: Option<&str>,
    ) {
        let source = format!("<template>{input}</template>");
        let outcome = parse(&source);
        let result = v_for_result(&outcome);
        assert!(
            result
                .source
                .as_ident()
                .is_some_and(|ident| ident.sym == "items")
        );
        if value == "{ id, key }" {
            let Pat::Object(pattern) = result.value.as_ref() else {
                panic!("Expected object pattern")
            };
            let [
                swc_core::ecma::ast::ObjectPatProp::Assign(id),
                swc_core::ecma::ast::ObjectPatProp::Assign(key),
            ] = pattern.props.as_slice()
            else {
                panic!("Expected id and key properties")
            };
            assert_eq!(id.key.sym, "id");
            assert_eq!(key.key.sym, "key");
        } else {
            assert!(
                result
                    .value
                    .as_ident()
                    .is_some_and(|ident| ident.sym == value)
            );
        }
        for (alias, expected) in [
            (result.key.as_deref(), key),
            (result.index.as_deref(), index),
        ] {
            assert_eq!(alias.is_some(), expected.is_some());
            if let (Some(alias), Some(expected)) = (alias, expected) {
                assert!(alias.as_ident().is_some_and(|ident| ident.sym == expected));
            }
        }
        let mut spans = vec![
            (result.value.span(), value),
            (result.source.span(), "items"),
        ];
        if let (Some(alias), Some(expected)) = (result.key.as_deref(), key) {
            spans.push((alias.span(), expected));
        }
        if let (Some(alias), Some(expected)) = (result.index.as_deref(), index) {
            spans.push((alias.span(), expected));
        }
        for (span, expected) in spans {
            let offset = source.find(expected).expect("Expected source slice");
            assert_eq!(
                span,
                Span::new(
                    BytePos(offset as u32 + 1),
                    BytePos((offset + expected.len()) as u32 + 1)
                ),
                "{input}: {expected}"
            );
            assert_eq!(at(&source, span), expected);
        }
    }

    #[test]
    fn it_parses_v_for_value() {
        macro_rules! check {
            ($input:expr, $source:expr, $value:expr, $key:expr, $index:expr) => {
                check_v_for_value($input, $source, $value, $key, $index);
            };
        }

        check!("item in list", "list", "item", None, None);
        check!("item of list", "list", "item", None, None);
        check!("i in 3", "3", "i", None, None);
        check!("(item, index) in list", "list", "item", Some("index"), None);
        check!(
            "(value, key, index) of object",
            "object",
            "value",
            Some("key"),
            Some("index")
        );
        check!(
            "([item1, item2], index) in list",
            "list",
            "[item1, item2]",
            Some("index"),
            None
        );
        check!(
            "(value, , index) in object",
            "object",
            "value",
            None,
            Some("index")
        );
        check!("   item   in \n \t  list   ", "list", "item", None, None);
    }

    // Additional Fervid parser cases.
    // vuejs-core regex splitter mishandles some of those, especially `in` being a part of alias,
    // e.g. `({ present = key in object }, index) in rows`
    mod v_for_value_edge_cases {
        use super::*;

        // Auto-generated test cases
        macro_rules! check {
            ($name:ident, $input:expr, $source:expr, $value:expr, $key:expr, $index:expr) => {
                #[test]
                fn $name() {
                    check_v_for_value($input, $source, $value, $key, $index);
                }
            };
        }

        check!(
            ts_default_and_source_assertion,
            "{ z = x as Qux } in list as Fred",
            "list as Fred",
            "{ z = x as Qux }",
            None,
            None
        );
        check!(
            renamed_property_default,
            "({ q: Foo = x }, key, index) in list",
            "list",
            "{ q: Foo = x }",
            Some("key"),
            Some("index")
        );
        check!(
            nested_patterns_and_rest,
            "({ user: { name = fallback }, items: [first, , ...rest], ...other }, key, index) of records",
            "records",
            "{ user: { name = fallback }, items: [first, , ...rest], ...other }",
            Some("key"),
            Some("index")
        );
        check!(
            array_holes_and_nested_defaults,
            "([, { x = make(1, 2) }, ...rest], , index) in rows",
            "rows",
            "[, { x = make(1, 2) }, ...rest]",
            None,
            Some("index")
        );
        check!(
            computed_property_and_sequence_default,
            "({ [lookup(a, b)]: value = (x, y) }, key) in rows",
            "rows",
            "{ [lookup(a, b)]: value = (x, y) }",
            Some("key"),
            None
        );
        check!(
            function_default_and_parameter_scope,
            "({ handler = function (x = name, y = x, z = function(v) { return y + bar - v }, v = foo) {} }, key) in rows",
            "rows",
            "{ handler = function (x = name, y = x, z = function(v) { return y + bar - v }, v = foo) {} }",
            Some("key"),
            None
        );
        check!(
            generic_call_default,
            "({ z = make<Foo, Bar>(x, y) }, key, index) in list as Fred",
            "list as Fred",
            "{ z = make<Foo, Bar>(x, y) }",
            Some("key"),
            Some("index")
        );
        check!(
            complex_source,
            "(value, key, index) in getRows(a, b).filter((row, i) => i in row)",
            "getRows(a, b).filter((row, i) => i in row)",
            "value",
            Some("key"),
            Some("index")
        );
        // Translation: \u{2003}( Value, Key, Number ) of \u{a0} List\u{2003}
        check!(
            unicode_aliases_and_whitespace,
            "\u{2003}( 値 , 鍵 , 番号 ) of \u{a0}一覧\u{2003}",
            "一覧",
            "値",
            Some("鍵"),
            Some("番号")
        );
        check!(
            single_parenthesized_alias,
            " ( { z = x } ) in list ",
            "list",
            "{ z = x }",
            None,
            None
        );
        check!(
            omitted_key_and_index,
            "(value, , ) in object",
            "object",
            "value",
            None,
            None
        );
        check!(
            quoted_closing_delimiter,
            "({ text = '},', other = fallback }, key, index) in rows",
            "rows",
            "{ text = '},', other = fallback }",
            Some("key"),
            Some("index")
        );
        check!(
            quoted_opening_delimiter,
            "({ text = '(' }, key, index) in rows",
            "rows",
            "{ text = '(' }",
            Some("key"),
            Some("index")
        );
        check!(
            double_quoted_delimiter,
            r#"({ text = "}," }, key, index) in rows"#,
            "rows",
            r#"{ text = "}," }"#,
            Some("key"),
            Some("index")
        );
        check!(
            escaped_quote_and_delimiter,
            r#"({ text = 'it\'s },' }, key, index) in rows"#,
            "rows",
            r#"{ text = 'it\'s },' }"#,
            Some("key"),
            Some("index")
        );
        check!(
            template_literal_default,
            "({ text = `}, ${format(x, y)}` }, key, index) in rows",
            "rows",
            "{ text = `}, ${format(x, y)}` }",
            Some("key"),
            Some("index")
        );
        check!(
            regex_default,
            "({ matcher = /[},]/ }, key, index) in rows",
            "rows",
            "{ matcher = /[},]/ }",
            Some("key"),
            Some("index")
        );
        check!(
            regex_escaped_opening_delimiter,
            r"({ matcher = /\(/ }, key, index) in rows",
            "rows",
            r"{ matcher = /\(/ }",
            Some("key"),
            Some("index")
        );
        check!(
            block_comment_delimiters,
            "({ z = /* }, */ fallback }, key, index) in rows",
            "rows",
            "{ z = /* }, */ fallback }",
            Some("key"),
            Some("index")
        );
        check!(
            line_comment_delimiters,
            "({ z = fallback // },\n }, key, index) in rows",
            "rows",
            "{ z = fallback // },\n }",
            Some("key"),
            Some("index")
        );
        check!(
            in_operator_in_default,
            "({ present = key in object }, index) in rows",
            "rows",
            "{ present = key in object }",
            Some("index"),
            None
        );
        check!(
            in_text_in_default,
            "({ text = ' in ' }, key) in rows",
            "rows",
            "{ text = ' in ' }",
            Some("key"),
            None
        );
        check!(
            of_text_in_default,
            "({ text = ' of ' }, key) of rows",
            "rows",
            "{ text = ' of ' }",
            Some("key"),
            None
        );
        check!(
            of_source_containing_in,
            "item of rows.filter(row => key in row)",
            "rows.filter(row => key in row)",
            "item",
            None,
            None
        );
        check!(tabs_around_in, "item\tin\trows", "rows", "item", None, None);
        check!(
            newlines_around_of,
            "(value, key)\nof\nrows",
            "rows",
            "value",
            Some("key"),
            None
        );
    }

    fn check_v_for_value(
        input: &str,
        source: &str,
        value: &str,
        key: Option<&str>,
        index: Option<&str>,
    ) {
        for offset in [0, 1, 137] {
            let parsed = parse_v_for(
                input,
                Span::new(BytePos(offset), BytePos(offset + input.len() as u32)),
                &Default::default(),
                &mut vec![],
            )
            .unwrap_or_else(|error| panic!("failed {input:?}: {error:?}"));
            let slice =
                |span: Span| &input[(span.lo.0 - offset) as usize..(span.hi.0 - offset) as usize];
            assert_eq!(source, slice(parsed.source.span()), "source in {input:?}");
            assert_eq!(value, slice(parsed.value.span()), "value in {input:?}");
            assert_eq!(
                key,
                parsed.key.map(|pat| slice(pat.span())),
                "key in {input:?}"
            );
            assert_eq!(
                index,
                parsed.index.map(|pat| slice(pat.span())),
                "index in {input:?}"
            );
        }
    }

    #[test]
    fn typed_holes_and_nested_generics() {
        check_v_for_value(
            "(value: Map<Foo, Bar>, , index: number) in rows",
            "rows",
            "value: Map<Foo, Bar>",
            None,
            Some("index: number"),
        );
    }

    #[test]
    fn of_is_a_valid_binding_name_and_a_contextual_delimiter() {
        check_v_for_value("of in rows", "rows", "of", None, None);
        check_v_for_value("of of rows", "rows", "of", None, None);
        check_v_for_value("value, of in rows", "rows", "value", Some("of"), None);
        check_v_for_value("value, of of rows", "rows", "value", Some("of"), None);
        check_v_for_value("(value, ) of rows", "rows", "value", None, None);
    }

    #[test]
    fn bare_comma_before_of_reports_unexpected_comma() {
        check_unexpected_comma("value, of rows");
    }

    #[test]
    fn parenthesized_comma_before_of_reports_unexpected_comma() {
        check_unexpected_comma("(value, of rows)");
    }

    #[test]
    fn of_binding_with_missing_delimiter_keeps_generic_error() {
        let comments = Default::default();

        for raw in ["of rows", "(value, of) rows", "value, of: Key rows"] {
            let error = parse_v_for(
                raw,
                Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
                &comments,
                &mut vec![],
            )
            .expect_err("missing delimiter");
            assert_eq!(error.kind, ParseErrorKind::VForExpectedDelimiter, "{raw}");
        }
    }

    #[test]
    fn root_assignment_has_explicit_no_in_policy() {
        check_v_for_value(
            "value = key in object in rows",
            "object in rows",
            "value = key",
            None,
            None,
        );
        check_v_for_value(
            "(value = key in object) in rows",
            "rows",
            "value = key in object",
            None,
            None,
        );
    }

    #[test]
    fn no_in_is_grammar_context() {
        check_v_for_value(
            "value = test ? key in object : fallback in rows",
            "rows",
            "value = test ? key in object : fallback",
            None,
            None,
        );
        check_v_for_value(
            "value = (key in object) in rows",
            "rows",
            "value = (key in object)",
            None,
            None,
        );
    }

    #[test]
    fn arrow_default_ambiguity_uses_same_explicit_policy() {
        check_v_for_value(
            "value = x => x in object in rows",
            "object in rows",
            "value = x => x",
            None,
            None,
        );
        check_v_for_value(
            "(value = x => x in object) in rows",
            "rows",
            "value = x => x in object",
            None,
            None,
        );
    }

    #[test]
    fn comment_only_omission_and_trailing_comments() {
        let comments = Default::default();

        let raw = "(value, /* omitted, in here */ , index) in rows // tail";
        let parsed = parse_v_for(
            raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &comments,
            &mut vec![],
        )
        .expect("valid comments");
        assert!(parsed.key.is_none());
        assert!(parsed.index.is_some());
        assert!(parsed.source.is_ident());
    }

    #[test]
    fn errors_stop_without_retrying_other_separators() {
        let raw = format!("({{ x = @ {} }}, key) in rows", " in ".repeat(1000));
        let error = parse_v_for(
            &raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &Default::default(),
            &mut vec![],
        )
        .expect_err("bad default");
        assert!(matches!(error.kind, ParseErrorKind::EcmaSyntaxError(_)))
    }

    #[test]
    fn rejects_prefix_success_and_malformed_aliases() {
        let comments = Default::default();

        for raw in [
            "item in rows garbage",
            "(item.field, key) in rows",
            "(a,b,c,d) in rows",
            "(, key) in rows",
            "item in ",
            "item rows",
            "{ x: } in rows",
            "({ x = }, key) in rows",
            "(...items, key) in rows",
            "item in rows; other",
            "(item, key junk) in rows",
            "(item => item, key) in rows",
            "(item)=>{}// in rows",
            "item in[1]",
            "(item? = x) in rows",
        ] {
            assert!(
                parse_v_for(
                    raw,
                    Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
                    &comments,
                    &mut vec![],
                )
                .is_err(),
                "accepted {raw:?}"
            );
        }
    }

    #[test]
    fn parse_pat_is_not_a_complete_parameter_parser() {
        let raw = "item = fallback";
        let lexer = Lexer::new(
            Syntax::Typescript(Default::default()),
            Default::default(),
            StringInput::new(raw, BytePos(1), BytePos(1 + raw.len() as u32)),
            None,
        );
        let mut p = Parser::new_from(lexer);
        assert!(
            parse_binding_pat_or_ident(&mut p, false)
                .expect("binding identifier")
                .is_ident()
        );
        assert_eq!(
            p.input().cur(),
            &Token::AssignOp(AssignOp::Assign),
            "root initializer remains unread"
        );
    }

    #[test]
    fn recovered_pattern_error_can_return_ast_before_delimiter() {
        use swc_ecma_parser::error::SyntaxError;

        let raw = "{ ...rest, after } in rows";
        let lexer = Lexer::new(
            Syntax::Typescript(Default::default()),
            Default::default(),
            StringInput::new(raw, BytePos(1), BytePos(1 + raw.len() as u32)),
            None,
        );
        let mut p = Parser::new_from(lexer);
        assert!(
            parse_binding_pat_or_ident(&mut p, false)
                .expect("SWC recovers non-final object rest")
                .is_object()
        );
        assert_eq!(p.input().cur(), &Token::Word(Word::Keyword(Keyword::In)));
        assert!(
            p.take_errors()
                .iter()
                .any(|error| matches!(error.kind(), SyntaxError::NonLastRestParam))
        );

        let mut errors = Vec::new();
        let parsed = parse_v_for(
            raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &Default::default(),
            &mut errors,
        )
        .expect("complete alias and source are retained with a diagnostic");
        assert!(parsed.value.is_object());
        assert_eq!(
            parsed.source.as_ident().expect("source identifier").sym,
            "rows"
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].kind,
            ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::NonLastRestParam))
        );
    }

    #[test]
    fn recovered_source_error_can_return_ast_at_eof() {
        use swc_ecma_parser::error::SyntaxError;

        let source = "/x/gg";
        let lexer = Lexer::new(
            Syntax::Typescript(Default::default()),
            Default::default(),
            StringInput::new(source, BytePos(1), BytePos(1 + source.len() as u32)),
            None,
        );
        let mut p = Parser::new_from(lexer);
        assert!(
            p.parse_expr()
                .expect("SWC recovers duplicate regex flags")
                .is_lit()
        );
        assert_eq!(p.input().cur(), &Token::Eof);
        assert!(
            p.take_errors()
                .iter()
                .any(|error| matches!(error.kind(), SyntaxError::DuplicatedRegExpFlags('g')))
        );

        let raw = "item in /x/gg";
        let mut errors = Vec::new();
        let parsed = parse_v_for(
            raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &Default::default(),
            &mut errors,
        )
        .expect("complete source expression is retained with a diagnostic");
        assert!(parsed.source.is_lit());
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].kind,
            ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::DuplicatedRegExpFlags('g'))),
        );
    }

    #[test]
    fn fatal_pattern_error_returns_err_before_source() {
        let raw = "{ x = @ } in rows";
        let lexer = Lexer::new(
            Syntax::Typescript(Default::default()),
            Default::default(),
            StringInput::new(raw, BytePos(1), BytePos(1 + raw.len() as u32)),
            None,
        );
        let mut p = Parser::new_from(lexer);
        assert!(parse_binding_pat_or_ident(&mut p, false).is_err());
        assert_eq!(p.input().cur(), &Token::At);
        let error = parse_v_for(
            raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &Default::default(),
            &mut vec![],
        )
        .expect_err("fatal alias error");
        assert!(matches!(error.kind, ParseErrorKind::EcmaSyntaxError(_)))
    }

    #[test]
    fn default_ts_ast_and_nested_spans_are_retained() {
        let raw = "{ z = x as Qux } in list as Fred";
        let parsed = parse_v_for(
            raw,
            Span::new(BytePos(137), BytePos(137 + raw.len() as u32)),
            &Default::default(),
            &mut vec![],
        )
        .expect("valid TypeScript");
        let default = default_expression(&parsed.value);
        let assertion = default.as_ts_as().expect("default TS assertion");
        assert!(assertion.expr.as_ident().is_some_and(|id| id.sym == "x"));
        assert_eq!(
            default.span().lo.0,
            137 + raw.find("x as Qux").expect("default text") as u32
        );
        assert_eq!(
            default.span().hi.0 - default.span().lo.0,
            "x as Qux".len() as u32
        );
    }

    #[test]
    fn root_type_default_and_rest() {
        check_v_for_value(
            "(value: Foo = fallback, key, ...index: number[]) in rows",
            "rows",
            "value: Foo = fallback",
            Some("key"),
            Some("...index: number[]"),
        );
        check_v_for_value(
            "(value?: Foo, key?: string) in rows",
            "rows",
            "value?: Foo",
            Some("key?: string"),
            None,
        );
    }

    #[test]
    fn nested_templates_and_division_do_not_confuse_boundaries() {
        check_v_for_value(
            "({ x = `, ${` in ${fn(a, b)}`}` , r = /a,b/, n = a / b / c }, key) of rows",
            "rows",
            "{ x = `, ${` in ${fn(a, b)}`}` , r = /a,b/, n = a / b / c }",
            Some("key"),
            None,
        );
    }

    #[test]
    fn line_comment_delimiters_remain_trivia() {
        let raw = "item // , key in ignored\n in rows // tail";
        let parsed = parse_v_for(
            raw,
            Span::new(BytePos(1), BytePos(1 + raw.len() as u32)),
            &Default::default(),
            &mut vec![],
        )
        .expect("comment contents must not become delimiters");
        assert!(parsed.key.is_none());
        assert!(parsed.source.as_ident().is_some_and(|id| id.sym == "rows"));
    }

    fn check_unexpected_comma(raw: &str) {
        for offset in [0, 137] {
            let error = parse_v_for(
                raw,
                Span::new(BytePos(offset), BytePos(offset + raw.len() as u32)),
                &Default::default(),
                &mut vec![],
            )
            .expect_err("stray comma before apparent delimiter");
            let comma = offset + raw.find(',').expect("comma in input") as u32;
            assert_eq!(error.kind, ParseErrorKind::VForUnexpectedCommaBeforeOf);
            assert_eq!(error.span, Span::new(BytePos(comma), BytePos(comma + 1)));
        }
    }

    fn default_expression(pat: &Pat) -> &swc_core::ecma::ast::Expr {
        let object = pat.as_object().expect("object pattern");
        let swc_core::ecma::ast::ObjectPatProp::Assign(property) =
            object.props.first().expect("default property")
        else {
            panic!("expected default property")
        };
        property.value.as_deref().expect("default expression")
    }
}
