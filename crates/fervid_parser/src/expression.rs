//! Parses JavaScript and TypeScript expressions in templates.
//!
//! Reads one expression from a source range and returns the first token left
//! over, if any. If the input needs HTML decoding, the result still points
//! to the original source.

use std::ops::Range;

use fervid_core::is_js_space;
use swc_core::{
    common::{BytePos, Span, comments::SingleThreadedComments},
    ecma::{
        ast::{EsVersion, Expr},
        visit::VisitMutWith,
    },
};
use swc_ecma_lexer::{
    Lexer, Parser, StringInput, Syntax,
    common::parser::{Parser as ParserTrait, buffer::Buffer},
    token::Token,
};
use swc_ecma_parser::{
    Parser as FastParser, lexer::Lexer as FastLexer, unstable::Token as FastToken,
};

use crate::{
    ParseError, ParseErrorKind,
    decode::{DecodeContext, Decoded, decode_run},
    remap::{RemapSpans, remap_comments, remap_error_span},
    structs::{ParseResult, SfcParser},
};

/// Failure to parse one bounded expression
pub(crate) enum BoundedFailure {
    Empty,
    Syntax {
        errors: Vec<ParseError>,
        comments: SingleThreadedComments,
    },
}

/// Bounded parse result, everything in absolute source coordinates:
/// - unchanged path (without decoding) already uses absolute positions,
/// - decoded path had its positions re-mapped to source.
pub(crate) struct BoundedParse {
    pub expr: Box<Expr>,
    /// First token after the complete expression - original byte offset,
    /// and whether that token is `]`
    pub tail: Option<(usize, bool)>,
    pub comments: SingleThreadedComments,
    /// Diagnostics SWC emitted while still returning an expression
    pub errors: Vec<ParseError>,
}

/// Trims JS whitespace (not HTML whitespace) from both ends of a range
pub fn js_trim(src: &str, range: Range<usize>) -> Range<usize> {
    let Some(content) = src.get(range.clone()) else {
        return range;
    };
    let leading_trimmed = content.trim_start_matches(is_js_space);
    let start = range.end - leading_trimmed.len();
    let trimmed = leading_trimmed.trim_end_matches(is_js_space);
    start..start + trimmed.len()
}

impl SfcParser<'_> {
    /// Optionally decodes and parses one expression within `range` of the source
    pub(crate) fn parse_expr_bounded(
        &self,
        range: Range<usize>,
        decode_context: Option<DecodeContext>,
    ) -> ParseResult<Result<BoundedParse, BoundedFailure>> {
        if range.is_empty() {
            self.slice_or_error(range.start, range.end)?;
            return Ok(Err(BoundedFailure::Empty));
        }

        // HTML-decode the input before passing it to SWC.
        // Skip decoding when not requested by caller
        let input = match decode_context {
            Some(decode_context) => decode_run(self.src, range.clone(), decode_context, false),
            None => Decoded::new_borrowed(self.src, range.clone()),
        };

        // Failed slice is a broken source-range invariant
        let decoded = input.ok_or_else(|| {
            self.error_at(ParseErrorKind::InvalidSourceRange, range.start, range.end)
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
        let decoded_path = !decoded.is_borrowed();

        // Check if input is all whitespace and avoid parsing in that case
        if decoded_path && decoded.as_str().chars().all(is_js_space) {
            return Ok(Err(BoundedFailure::Empty));
        }

        let (lo, hi) = if !decoded_path {
            // Unchanged path: use absolute positions
            (
                BytePos(self.base + range.start as u32),
                BytePos(self.base + range.end as u32),
            )
        } else {
            // Decoded path: parse the decoded buffer at its own length,
            // then remap everything
            (BytePos(0), BytePos(decoded.as_str().len() as u32))
        };

        // Try parsing with the fast SWC parser first,
        // fall back to legacy SWC parser if it doesn't succeed.
        // We have to do it because the fast parser made some APIs private.
        let mut comments = SingleThreadedComments::default();
        let mut parsed = match parse_expr_fast(
            decoded.as_str(),
            lo,
            hi,
            self.options.expression_syntax,
            &comments,
        ) {
            Some(expr) => Ok(ParsedExpression {
                expr,
                tail: None,
                errors: Vec::new(),
            }),
            None => {
                // Discard comments captured by the fast attempt
                comments = SingleThreadedComments::default();
                parse_expr_bounded_inner(
                    decoded.as_str(),
                    lo,
                    hi,
                    self.options.expression_syntax,
                    &comments,
                )
            }
        };

        // Remap comments positions when needed
        let comments = if decoded_path {
            remap_comments(comments, &decoded, self.base)
        } else {
            comments
        };

        // Remap errors positions when needed
        if decoded_path {
            let errors = match &mut parsed {
                Ok(parsed) => &mut parsed.errors,
                Err(errors) => errors,
            };
            for error in errors {
                remap_error_span(error, &decoded, self.base);
            }
        }

        let ParsedExpression {
            mut expr,
            tail,
            errors,
        } = match parsed {
            Ok(parsed) => parsed,
            Err(errors) => return Ok(Err(BoundedFailure::Syntax { errors, comments })),
        };

        // Remap tail position
        let tail = tail.map(|(span, rbracket)| {
            let at = if decoded_path {
                decoded.map_start(span.lo.0 as usize)
            } else {
                debug_assert!(span.lo.0 >= self.base, "token before bounded input start");
                (span.lo.0 - self.base) as usize
            };
            (at, rbracket)
        });

        // Remap expression spans
        if decoded_path {
            expr.visit_mut_with(&mut RemapSpans::new(&decoded, self.base));
        }

        Ok(Ok(BoundedParse {
            expr,
            tail,
            comments,
            errors,
        }))
    }
}

/// Raw bounded parse in the coordinates it was given (absolute for
/// unchanged input, decoded for changed input).
struct ParsedExpression {
    expr: Box<Expr>,
    /// Trailing token span in parse coordinates, and whether it is `]`
    tail: Option<(Span, bool)>,
    errors: Vec<ParseError>,
}

/// Parses the whole input with SWC's current parser, which is much faster
/// than the legacy parser from `swc_ecma_lexer`.
///
/// If the parse succeeds without errors and the whole input was consumed, returns it.
/// Otherwise returns `None`.
///
/// There are some occasions where the fast parser can not parse the expression
/// as we'd like (e.g. `'foo' in bar` - it only consumes 'foo', but we can't switch the mode
/// like with the older SWC parser to consume it fully, we fall back to legacy parser).
///
/// TODO: Open a PR into SWC to open up the APIs and retire the legacy path.
pub(crate) fn parse_expr_fast(
    content: &str,
    lo: BytePos,
    hi: BytePos,
    syntax: Syntax,
    comments: &SingleThreadedComments,
) -> Option<Box<Expr>> {
    let lexer = FastLexer::new(
        syntax,
        EsVersion::latest(),
        StringInput::new(content, lo, hi),
        Some(comments),
    );
    let mut parser = FastParser::new_from(lexer);
    let expr = parser.parse_expr().ok()?;
    if parser.input().cur() != FastToken::Eof || !parser.take_errors().is_empty() {
        return None;
    }
    Some(expr)
}

/// Parses one expression for a given bounded input.
/// Tokens left over become `tail`
fn parse_expr_bounded_inner(
    content: &str,
    lo: BytePos,
    hi: BytePos,
    syntax: Syntax,
    comments: &SingleThreadedComments,
) -> Result<ParsedExpression, Vec<ParseError>> {
    debug_assert!(
        !content.is_empty(),
        "empty range should be rejected by callers"
    );

    let lexer = Lexer::new(
        syntax,
        EsVersion::latest(),
        StringInput::new(content, lo, hi),
        Some(comments),
    );
    let mut parser = Parser::new_from(lexer);

    let parse = parser.allow_in_expr(|p| p.parse_expr());
    let mut errors: Vec<ParseError> = parser.take_errors().into_iter().map(From::from).collect();

    // Re-use SWC parser to check for `]` (for dynamic attr names)
    let cur = parser.input().cur();
    let tail = (cur != &Token::Eof).then(|| (parser.input().cur_span(), cur == &Token::RBracket));
    if tail.is_some() || parse.is_err() {
        // The lexer flushes pending comments only at input EOF, so a parse
        // that stopped early would lose them.
        // Drain to `Eof` to keep the comment map usable for recovery tooling.
        while parser.input().cur() != &Token::Eof {
            parser.bump();
        }
    }

    match parse {
        // SWC can recover from some errors, in cases like /foo/gg
        // If we let those through, they would remain uncorrected and
        // make their way into codegen.
        // We still allow such input through, but expect the control flow
        // to stop at parsing and not go into transform or codegen.
        Ok(expr) => Ok(ParsedExpression { expr, tail, errors }),

        // An Err returned by SWC doesn't mean there were no recovered errors,
        // we still need to merge with those.
        // E.g. `[/foo/gg, @]` returns 1 recovered Error inside take_errors() and 1 unrecoverable Error
        Err(error) => {
            errors.push(error.into());
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::Node;
    use swc_core::{
        common::{BytePos, Spanned, comments::SingleThreadedComments},
        ecma::ast::{BinaryOp, Expr},
    };
    use swc_ecma_lexer::Syntax;

    use super::parse_expr_fast;
    use crate::{
        ParseErrorKind,
        tests::{default_options, parse_sfc_recoverable, slice_of},
    };

    #[test]
    fn bounded_expression_reports_buffered_and_terminal_swc_errors() {
        for (source, expected) in [
            (
                "<template>{{ [/foo/gg, &quot;ok&quot;, /bar/ii] }}</template>",
                ["/foo/gg", "/bar/ii"],
            ),
            (
                r#"<template><div :value="[/foo/gg, @]" /></template>"#,
                ["/foo/gg", "@"],
            ),
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
            assert_eq!(outcome.diagnostics.len(), expected.len(), "{source}");
            for (diagnostic, expected_span) in outcome.diagnostics.iter().zip(expected) {
                assert!(matches!(
                    diagnostic.kind,
                    ParseErrorKind::EcmaSyntaxError(_)
                ));
                assert_eq!(slice_of(source, diagnostic.span), expected_span, "{source}");
            }
        }
    }

    #[test]
    fn fast_parse_accepts_only_whole_clean_input() {
        let content = "/* lead */ foo(bar) // why";
        let (expr, comments) = fast(content);
        let expr = expr.expect("fast parse succeeds");
        assert!(matches!(&*expr, Expr::Call(_)), "{expr:?}");
        assert_eq!(text_of(content, expr.span()), "foo(bar)");
        let (leading, trailing) = comment_texts(&comments);
        assert_eq!(leading, [(expr.span_lo(), " lead ".to_string())]);
        assert_eq!(trailing, [(expr.span_hi(), " why".to_string())]);

        // Trailing tokens and syntax errors are left to the legacy parser
        for content in ["a b", "a]", "a +", "a; b"] {
            let (expr, _) = fast(content);
            assert!(expr.is_none(), "{content}: {expr:?}");
        }
    }

    #[test]
    fn fast_parse_leaves_top_level_in_to_legacy_parser() {
        // The public `parse_expr` stops before a top-level `in`
        let (expr, _) = fast("'foo' in bar");
        assert!(expr.is_none(), "{expr:?}");

        // Inside parentheses `in` is always allowed
        let content = "('foo' in bar)";
        let (expr, _) = fast(content);
        let expr = expr.expect("fast parse succeeds");
        assert_eq!(text_of(content, expr.span()), content);
    }

    #[test]
    fn top_level_in_keeps_expression_and_comments() {
        let source = "<template>{{ // z\n'foo' in bar /* t */ }}</template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Interpolation(interpolation)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("Expected one interpolation")
        };
        let Expr::Bin(bin) = &*interpolation.value else {
            panic!("expected binary expression, got {:?}", interpolation.value);
        };
        assert_eq!(bin.op, BinaryOp::In);
        assert_eq!(slice_of(source, bin.span()), "'foo' in bar");

        let [stored] = outcome.interpolation_comments.as_slice() else {
            panic!("{:?}", outcome.interpolation_comments);
        };
        let (leading, trailing) = comment_texts(&stored.comments);
        assert_eq!(leading, [(bin.span_lo(), " z".to_string())]);
        assert_eq!(trailing, [(bin.span_hi(), " t ".to_string())]);
    }

    #[test]
    fn fast_parse_refuses_recovered_errors() {
        // SWC recovers from the duplicated flag: the legacy path must report it
        for content in ["/foo/gg.test(foo)", "'foo' in bar && /foo/gg.test(foo)"] {
            let (expr, _) = fast(content);
            assert!(expr.is_none(), "{content}: {expr:?}");
        }
    }

    #[test]
    fn recovered_error_is_reported_by_legacy_parser() {
        for source in [
            r#"<template><div :foo="/foo/gg.test(foo)" /></template>"#,
            r#"<template><div :foo="'foo' in bar && /foo/gg.test(foo)" /></template>"#,
            r#"<template><div @click="'foo' in bar && /foo/gg.test(foo)" /></template>"#,
            "<template>{{ 'foo' in bar && /foo/gg.test(foo) }}</template>",
            // Decoded path
            r#"<template><div :foo="'foo' in bar &amp;&amp; /foo/gg.test(foo)" /></template>"#,
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
            let [diagnostic] = outcome.diagnostics.as_slice() else {
                panic!("{source}: {:?}", outcome.diagnostics);
            };
            assert!(matches!(
                diagnostic.kind,
                ParseErrorKind::EcmaSyntaxError(_)
            ));
            assert_eq!(slice_of(source, diagnostic.span), "/foo/gg", "{source}");
        }
    }

    /// Where `content` starts in the tests calling `parse_expr_fast` directly
    const LO: u32 = 10;

    fn syntax() -> Syntax {
        Syntax::Typescript(Default::default())
    }

    fn fast(content: &str) -> (Option<Box<Expr>>, SingleThreadedComments) {
        let comments = SingleThreadedComments::default();
        let hi = BytePos(LO + content.len() as u32);
        let expr = parse_expr_fast(content, BytePos(LO), hi, syntax(), &comments);
        (expr, comments)
    }

    fn text_of(content: &str, span: swc_core::common::Span) -> &str {
        &content[(span.lo.0 - LO) as usize..(span.hi.0 - LO) as usize]
    }

    /// Comments as `(storage key, text)`
    type CommentTexts = Vec<(BytePos, String)>;

    /// Leading and trailing comments
    fn comment_texts(comments: &SingleThreadedComments) -> (CommentTexts, CommentTexts) {
        let (leading, trailing) = comments.clone().take_all();
        let collect = |map: &swc_core::common::comments::SingleThreadedCommentsMapInner| {
            let mut all: Vec<_> = map
                .iter()
                .flat_map(|(pos, list)| list.iter().map(move |c| (*pos, c.text.to_string())))
                .collect();
            all.sort();
            all
        };
        (collect(&leading.borrow()), collect(&trailing.borrow()))
    }
}
