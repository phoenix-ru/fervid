use std::ops::Range;

use fervid_core::{Interpolation, InterpolationSpans, Node};
use swc_core::common::comments::SingleThreadedComments;

use crate::{
    ParseContext, ParseErrorKind,
    decode::DecodeContext,
    expression::{BoundedFailure, BoundedParse, js_trim},
    structs::{ParseResult, SfcInterpolationComments, SfcParser},
    utils::swc_span_at,
};

impl SfcParser<'_> {
    /// Parses an interpolation after its delimiters have been found.
    /// `outer_range` includes the delimiters, and `raw_range` is the content between them.
    pub(super) fn parse_interpolation(
        &mut self,
        outer_range: Range<usize>,
        raw_range: Range<usize>,
    ) -> ParseResult<Option<Node>> {
        let trimmed_range = js_trim(self.src, raw_range.clone());

        // Interpolation content decodes like text (not like attribute) and never folds newlines.
        // https://html.spec.whatwg.org/multipage/parsing.html#named-character-reference-state
        let (value, comments, errors) =
            match self.parse_expr_bounded(trimmed_range.clone(), Some(DecodeContext::Text))? {
                // Parsed successfully and no tail.
                // The recovered errors may still be present though,
                // we keep them with the enclosing interpolation spans.
                Ok(BoundedParse {
                    expr,
                    tail: None,
                    comments,
                    errors,
                }) => (Some(expr), comments, errors),

                // Parsed without errors, but tail present.
                // Tail invalidates the value, as we don't know what it could mean,
                // e.g. `{{ a b }}` - `b` is tail, but we can't recover from that
                Ok(BoundedParse {
                    tail: Some((at, _)),
                    comments,
                    mut errors,
                    ..
                }) if errors.is_empty() => {
                    errors.push(self.error_at(ParseErrorKind::UnexpectedTrailingTokens, at, at));
                    (None, comments, errors)
                }

                // Parsed with:
                // - tail and recovered errors,
                // - or with an unrecoverable error
                Ok(BoundedParse {
                    comments, errors, ..
                })
                | Err(BoundedFailure::Syntax { errors, comments }) => (None, comments, errors),

                // Couldn't parse - content was empty (e.g. {{ }})
                Err(BoundedFailure::Empty) => (
                    None,
                    SingleThreadedComments::default(),
                    vec![self.error_at(
                        ParseErrorKind::EmptyInterpolation,
                        trimmed_range.start,
                        trimmed_range.end,
                    )],
                ),
            };

        // Add comments if some are present
        let has_comments = {
            let borrow = comments.borrow_all();
            !borrow.0.is_empty() || !borrow.1.is_empty()
        };
        if has_comments {
            self.interpolation_comments.push(SfcInterpolationComments {
                outer: outer_range.clone(),
                comments,
            });
        }

        let spans = InterpolationSpans {
            outer: swc_span_at(self.base, outer_range.start, outer_range.end),
            raw: swc_span_at(self.base, raw_range.start, raw_range.end),
            trimmed: swc_span_at(self.base, trimmed_range.start, trimmed_range.end),
        };
        self.report_inner_errors(
            ParseContext::Interpolation,
            spans.outer,
            Some(spans.trimmed),
            errors,
        );

        Ok(value.map(|value| {
            Node::Interpolation(Interpolation {
                value,
                template_scope: 0,
                patch_flag: false,
                // Old span uses `raw` span, regardless if it was decoded
                span: spans.raw,
                spans: Some(spans),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::SfcTemplateBlock;
    use swc_core::{
        common::{BytePos, Span, Spanned},
        ecma::ast::{BinaryOp, Expr},
    };

    use super::*;
    use crate::structs::SOURCE_BASE;
    use crate::{
        parse_sfc,
        tests::{
            default_options, diag_kinds, error_range, local_slice, parse_sfc_recoverable, slice_of,
        },
    };

    // Named subset: simple interpolation, it can have tag-like notation, parse with correct location info
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/parse.spec.ts#L183-L231
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/parse.spec.ts#L2188-L2223
    // Adaptation: SFC wrapper adds 10 bytes; SWC BytePos is one-based
    // Vue exposes outer interpolation loc plus trimmed content loc (line/column/offset)
    // These assertions use Fervid's untrimmed inner span and SWC expression span
    #[test]
    fn simple_interpolation() {
        let source = "<template>{{message}}</template>";
        let template = parse_location_template(source);
        let [Node::Interpolation(interpolation)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("Expected one interpolation")
        };
        assert!(
            matches!(interpolation.value.as_ref(), Expr::Ident(ident) if ident.sym == "message")
        );
        assert_template_slice(source, interpolation.span, 12, 19, "message");
        assert_template_slice(source, interpolation.value.span(), 12, 19, "message");
    }

    #[test]
    fn it_can_have_tag_like_notation() {
        let source = "<template>{{ a<b }}</template>";
        let template = parse_location_template(source);
        let [Node::Interpolation(interpolation)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("Expected one interpolation")
        };
        let Expr::Bin(binary) = interpolation.value.as_ref() else {
            panic!("Expected binary expression")
        };
        assert_eq!(binary.op, BinaryOp::Lt);
        assert!(matches!(binary.left.as_ref(), Expr::Ident(ident) if ident.sym == "a"));
        assert!(matches!(binary.right.as_ref(), Expr::Ident(ident) if ident.sym == "b"));
        assert_template_slice(source, interpolation.span, 12, 17, " a<b ");
        assert_template_slice(source, interpolation.value.span(), 13, 16, "a<b");
    }

    #[test]
    fn parse_with_correct_location_info() {
        let foo_src = "foo\n is ";
        let bar_src = "{{ bar }}";
        let but_src = " but ";
        let baz_src = "{{ baz }}";
        let source = format!("<template>{foo_src}{bar_src}{but_src}{baz_src}</template>");
        let template = parse_location_template(&source);
        let [
            Node::Text(foo, foo_span),
            Node::Interpolation(bar),
            Node::Text(but, but_span),
            Node::Interpolation(baz),
        ] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("Expected text, interpolation, text, interpolation")
        };
        assert_eq!(foo.as_ref(), foo_src);
        assert_eq!(but.as_ref(), but_src);
        assert!(matches!(bar.value.as_ref(), Expr::Ident(ident) if ident.sym == "bar"));
        assert!(matches!(baz.value.as_ref(), Expr::Ident(ident) if ident.sym == "baz"));
        assert_template_slice(&source, *foo_span, 10, 18, foo_src);
        assert_template_slice(&source, bar.span, 20, 25, " bar ");
        assert_template_slice(&source, bar.value.span(), 21, 24, "bar");
        assert_template_slice(&source, *but_span, 27, 32, but_src);
        assert_template_slice(&source, baz.span, 34, 39, " baz ");
        assert_template_slice(&source, baz.value.span(), 35, 38, "baz");
    }

    #[test]
    fn encoded_and_operator_spans_map_nested_identities() {
        // `{{ a &amp;&amp; b }}`: SWC parses the decoded `a && b` at the
        // decoded length, and EVERY nested span maps back to the original
        // reference bytes.
        let source = "<template><p>{{ a &amp;&amp; b }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(p)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "{:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Interpolation(interpolation)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        let Expr::Bin(bin) = &*interpolation.value else {
            panic!("expected binary expression, got {:?}", interpolation.value);
        };
        assert_eq!(bin.op, BinaryOp::LogicalAnd);
        assert_eq!(
            slice_of(source, interpolation.value.span()),
            "a &amp;&amp; b"
        );
        assert_eq!(slice_of(source, bin.left.span()), "a");
        assert_eq!(slice_of(source, bin.right.span()), "b");
    }

    #[test]
    fn interpolation_comment_keys_and_spans_are_remapped() {
        // Decoded path: comment storage keys and comment spans must both
        // land on original coordinates, exactly once.
        let source = "<template><p>{{ /*c*/ a &amp;&amp; b }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let stored = outcome
            .interpolation_comments
            .first()
            .expect("comments retained");
        assert_eq!(
            local_slice(source, &stored.outer),
            "{{ /*c*/ a &amp;&amp; b }}"
        );
        let (leading, trailing) = stored.comments.clone().take_all();
        let (leading, trailing) = (leading.borrow(), trailing.borrow());
        let keys: Vec<u32> = leading.keys().map(|pos| pos.0).collect();
        // SWC keys leading comments by the FOLLOWING token, which sits at
        // the original `&amp;`-adjusted position of `a`
        let node_pos = source.find("a &amp;").expect("expression start") as u32;
        assert_eq!(keys, vec![SOURCE_BASE + node_pos], "storage key remapped");
        let texts: Vec<String> = leading
            .values()
            .flat_map(|list| list.iter().map(|c| c.text.to_string()))
            .collect();
        assert_eq!(texts, vec!["c".to_string()]);
        let span: Span = leading
            .values()
            .flat_map(|list| list.iter().map(|c| c.span))
            .next()
            .expect("one comment");
        assert_eq!(slice_of(source, span), "/*c*/");
        assert!(trailing.is_empty());
    }

    #[test]
    fn interpolation_parse_errors_keep_source_spans() {
        // `a +` fails at the (decoded-coordinate) EOF: the reported error
        // span is remapped to original bytes.
        let source = "<template><p>{{ a + }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let diag = outcome
            .diagnostics
            .iter()
            .find(|d| d.context == Some(ParseContext::Interpolation))
            .expect("syntax diagnostic");
        assert_eq!(
            slice_of(source, diag.outer_span.expect("interpolation")),
            "{{ a + }}"
        );
        assert!(matches!(diag.kind, ParseErrorKind::EcmaSyntaxError(_)));
        let lo = (diag.span.lo.0 - SOURCE_BASE) as usize;
        let hi = (diag.span.hi.0 - SOURCE_BASE) as usize;
        // The error sits inside the trimmed content `[16,19)`, not in
        // decoded coordinates (decoded space would start at 0)
        assert!(
            (16..=19).contains(&lo) && (16..=19).contains(&hi),
            "remapped error span [{lo},{hi}) in {source:?}"
        );
    }

    #[test]
    fn crlf_and_unicode_survive_expression_parse() {
        // No newline folding for JS content: raw CRLF reaches SWC, spans
        // are absolute, and multi-byte identifiers slice exactly.
        let source = "<template><p>{{ a\r\n + \u{e9} }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(p)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "{:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Interpolation(interpolation)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        let Expr::Bin(bin) = &*interpolation.value else {
            panic!("{:?}", interpolation.value);
        };
        assert_eq!(slice_of(source, bin.left.span()), "a");
        assert_eq!(slice_of(source, bin.right.span()), "\u{e9}");
        assert_eq!(slice_of(source, interpolation.span), " a\r\n + \u{e9} ");
    }

    #[test]
    fn trailing_junk_and_empty_interpolations_are_rejected() {
        // `a b` recovers as a prefix: never accepted. Empty content and
        // whitespace-only content are diagnosed, and no Interpolation node
        // reaches the IR while the tree stays parseable.
        let source = "<template><p>{{ a b }}</p><q>{{ }}</q><r>{{   }}</r></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let kinds: Vec<_> = outcome
            .diagnostics
            .iter()
            .filter(|d| d.context == Some(ParseContext::Interpolation))
            .map(|d| d.kind.clone())
            .collect();
        assert_eq!(
            kinds,
            vec![
                // `a b` is either trailing tokens or a recovered error
                ParseErrorKind::UnexpectedTrailingTokens,
                ParseErrorKind::EmptyInterpolation,
                ParseErrorKind::EmptyInterpolation,
            ]
        );
        let template = outcome.descriptor.template.expect("template kept");
        let [Node::Element(p), Node::Element(q), Node::Element(r)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "{:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert!(p.children.is_empty(), "invalid expression omitted");
        assert!(q.children.is_empty());
        assert!(r.children.is_empty());
    }

    #[test]
    fn invalid_expression_keeps_primary_error_and_comments() {
        // `a + * b` fails in SWC: the actual syntax error must survive
        // (never masked by a trailing-tokens label), and the comment
        // stays recoverable at valid source coordinates.
        let source = "<template><p>{{ /*c*/ a + * b }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let diag = outcome
            .diagnostics
            .iter()
            .find(|d| d.context == Some(ParseContext::Interpolation))
            .expect("syntax diagnostic");
        assert!(
            matches!(diag.kind, ParseErrorKind::EcmaSyntaxError(_)),
            "primary SWC error retained"
        );
        let outer = error_range(diag.outer_span.expect("whole interpolation"));
        let raw = outer.start + 2..outer.end - 2;
        assert_eq!(local_slice(source, &raw), " /*c*/ a + * b ");
        // Comments are not JS whitespace: trimmed keeps them
        assert_eq!(
            slice_of(source, diag.inner_span.expect("trimmed expression")),
            "/*c*/ a + * b"
        );

        // Comments on the invalid expression are kept for tooling, with
        // span and key inside the interpolation's source ranges
        let stored = outcome
            .interpolation_comments
            .iter()
            .find(|c| local_slice(source, &c.outer) == "{{ /*c*/ a + * b }}")
            .expect("comments retained on failure");
        let (leading, trailing) = stored.comments.clone().take_all();
        let all: Vec<_> = leading
            .borrow()
            .iter()
            .chain(trailing.borrow().iter())
            .flat_map(|(pos, list)| list.iter().map(move |c| (*pos, (c.span.lo.0, c.span.hi.0))))
            .collect();
        assert_eq!(all.len(), 1, "one comment entry kept: {all:?}");
        let (key, span) = all[0];
        assert_eq!(
            slice_of(source, Span::new(BytePos(span.0), BytePos(span.1))),
            "/*c*/"
        );
        // Key sits at a real source position inside the interpolation
        let key_pos = (key.0 - SOURCE_BASE) as usize;
        assert!(
            (raw.start..=raw.end).contains(&key_pos),
            "key {key_pos} inside raw {raw:?}"
        );
    }

    #[test]
    fn interpolation_trim_uses_js_whitespace_not_html() {
        // NBSP is JS whitespace but NOT HTML whitespace: the trimmed span
        // covers it, while HTML scanning would not.
        let source = "<template><p>{{\u{a0}a\u{a0}}}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(p)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "{:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Interpolation(interpolation)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        let src = interpolation.spans.expect("located syntax");
        assert_eq!(slice_of(source, src.raw), "\u{a0}a\u{a0}");
        assert_eq!(slice_of(source, src.trimmed), "a");
    }

    fn parse_location_template(source: &str) -> SfcTemplateBlock {
        parse_sfc(source)
            .expect("SFC should parse")
            .descriptor
            .template
            .expect("SFC should contain template")
    }

    fn assert_template_slice(source: &str, span: Span, start: u32, end: u32, expected: &str) {
        assert_eq!(span, Span::new(BytePos(start + 1), BytePos(end + 1)));
        assert_eq!(slice_of(source, span), expected);
    }
}
