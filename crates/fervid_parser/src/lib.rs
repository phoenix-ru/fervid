//! Parses Vue single-file components from their source text.
//!
//! Use [`parse_sfc`] for defaults or [`parse_sfc_with_options`] to configure
//! parsing. Spans point into the original source. On error, the parser
//! returns diagnostics and any parts it could recover.

mod attributes;
mod decode;
mod error;
mod expression;
mod interpolation;
mod remap;
mod scanner;
mod sfc;
mod structs;
mod template;
mod utils;

pub use error::{ParseContext, ParseError, ParseErrorKind};

use fervid_core::SfcDescriptor;
use swc_core::common::DUMMY_SP;

use crate::structs::SfcParser;

// Default patterns for interpolation
pub const INTERPOLATION_START_PAT_DEFAULT: &str = "{{";
pub const INTERPOLATION_END_PAT_DEFAULT: &str = "}}";

pub use crate::structs::{
    DirectiveKind, ParsedSfc, SfcInterpolationComments, SfcParseFailure, SfcParseOptions,
    SfcScriptComments,
};
pub use fervid_core::Namespace;
pub use template::HARD_MAX_DEPTH;

/// Parses an SFC, recovering where possible.
/// Returns `Ok` when there were no errors, even if there were warnings.
/// Returns `Err` otherwise with errors and the partial result, including warnings.
pub fn parse_sfc(source: &str) -> Result<ParsedSfc, SfcParseFailure> {
    parse_sfc_with_options(source, &SfcParseOptions::default())
}

/// Parses an SFC with custom options.
/// Duplicate script and template blocks keep the first occurrence and emit a diagnostic.
pub fn parse_sfc_with_options(
    source: &str,
    options: &SfcParseOptions,
) -> Result<ParsedSfc, SfcParseFailure> {
    let source_base = options.source_base;

    // Reject `base + len` overflowing u32, because that's what the Spans use.
    // Check in u64 just in case for targets where usize is 32 bit (notably wasm32)
    if (source_base as u64) + (source.len() as u64) > u32::MAX as u64 {
        return Err(SfcParseFailure {
            partial: Box::default(),
            diagnostics: Vec::new(),
            stopped_by: Some(ParseError::new(ParseErrorKind::SourceTooLarge, DUMMY_SP)),
        });
    }

    let mut cursor = SfcParser::new(source, source_base, options);
    let mut descriptor = SfcDescriptor::default();
    let stopped_by = cursor.parse_sfc_into(&mut descriptor).err();
    let parsed = ParsedSfc {
        descriptor,
        warnings: cursor.warnings,
        comments: cursor.comments,
        script_comments: cursor.script_comments,
        interpolation_comments: cursor.interpolation_comments,
    };
    if stopped_by.is_none() && cursor.errors.is_empty() {
        Ok(parsed)
    } else {
        Err(SfcParseFailure {
            partial: Box::new(parsed),
            diagnostics: cursor.errors,
            stopped_by,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::ops::Range;

    use fervid_core::{
        AttributeOrBinding, ElementKind, ElementNode, ElementSpans, Node, SfcScriptContent,
        SfcScriptLang, SfcStyleContent, SfcTemplateContent, StartingTag, fervid_atom,
    };
    use swc_core::{
        common::Span,
        ecma::ast::{ModuleDecl, ModuleItem},
    };
    use swc_ecma_parser::{EsSyntax, Syntax};

    use super::*;
    use crate::{
        structs::{LocatedAttribute, SOURCE_BASE},
        utils::is_html_ws,
    };

    /// Lets specs inspect the descriptor and diagnostics together on either
    /// result branch, without hiding which errors stopped scanning.
    pub(crate) struct ParseInspection {
        pub descriptor: SfcDescriptor,
        // pub comments: Vec<SfcCommentRecord>,
        pub script_comments: Vec<SfcScriptComments>,
        pub interpolation_comments: Vec<SfcInterpolationComments>,
        pub diagnostics: Vec<ParseError>,
        pub warnings: Vec<ParseError>,
        pub hard_error: Option<ParseError>,
    }

    pub(crate) fn parse_sfc_recoverable(
        source: &str,
        options: &SfcParseOptions,
    ) -> ParseInspection {
        let (parsed, diagnostics, hard_error) = match parse_sfc_with_options(source, options) {
            Ok(parsed) => (parsed, Vec::new(), None),
            Err(failure) => (*failure.partial, failure.diagnostics, failure.stopped_by),
        };
        ParseInspection {
            descriptor: parsed.descriptor,
            // comments: parsed.comments,
            script_comments: parsed.script_comments,
            interpolation_comments: parsed.interpolation_comments,
            diagnostics,
            warnings: parsed.warnings,
            hard_error,
        }
    }

    // Fervid extra: once interpolation starts, HTML-looking bytes are JavaScript
    #[test]
    fn review_close_tag_inside_interpolation_string() {
        let source = "<template>{{ '</div>' }}</template><style>x</style>";
        let outcome = parse_sfc_recoverable(source, &SfcParseOptions::default());
        assert!(outcome.hard_error.is_none());
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        assert!(matches!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice(),
            [Node::Interpolation(_)]
        ));
        assert_eq!(outcome.descriptor.styles.len(), 1);
    }

    pub(crate) fn slice_of(source: &str, span: Span) -> &str {
        &source[(span.lo.0 - SOURCE_BASE) as usize..(span.hi.0 - SOURCE_BASE) as usize]
    }

    #[test]
    fn parses_hello_world_sfc() {
        let source = "<template>\n  <div>Hello world</div>\n</template>\n";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;

        let template = descriptor.template.expect("template block");
        assert_eq!(template.lang, "html");
        assert_eq!(
            slice_of(source, template.span),
            "<template>\n  <div>Hello world</div>\n</template>"
        );
        assert_eq!(
            slice_of(source, template.content_span),
            "\n  <div>Hello world</div>\n"
        );

        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected one root element, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert!(matches!(div.tag_type, ElementKind::Element));
        assert_eq!(div.starting_tag.tag_name, "div");
        assert!(div.starting_tag.attributes.is_empty());
        assert_eq!(slice_of(source, div.span), "<div>Hello world</div>");

        // Whitespace-only text around the element is elided.
        let [Node::Text(text, span)] = div.children.as_slice() else {
            panic!("expected one text child, got {:?}", div.children);
        };
        assert_eq!(text, "Hello world");
        assert_eq!(slice_of(source, *span), "Hello world");
    }

    #[test]
    fn attributes_nested_void_and_comments() {
        let source = concat!(
            "<template>\n",
            "  <!-- greeting -->\n",
            "  <div class=\"a\" data-x=foo><br/><MyComp :p=\"v\"/></div>\n",
            "</template>\n",
        );
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        let template = descriptor.template.expect("template");
        let [Node::Comment(comment, _), Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected comment + element, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(comment, " greeting ");

        let [Node::Element(br), Node::Element(comp)] = div.children.as_slice() else {
            panic!("expected br + component, got {:?}", div.children);
        };
        assert_eq!(br.starting_tag.tag_name, "br");
        assert!(br.children.is_empty());
        assert_eq!(comp.starting_tag.tag_name, "MyComp");

        let attrs = &div.starting_tag.attributes;
        assert_eq!(attrs.len(), 2);
        let AttributeOrBinding::RegularAttribute { name, value, span } = &attrs[0] else {
            panic!("expected regular attribute");
        };
        assert_eq!(name, "class");
        assert_eq!(value.as_deref(), Some("a"));
        assert_eq!(slice_of(source, *span), "class=\"a\"");
    }

    #[test]
    fn mismatched_end_tag_is_reported_not_repaired() {
        // Adapted to stack recovery (spec section 8): the unmatched `</p>`
        // is diagnosed without popping `div` and without synthesizing a
        // `p`; at `</template>` the `div` is finished at the START of the
        // ancestor close, the missing `</div>` is diagnosed, the close is
        // consumed and the following style block still parses.
        let source = "<template><div></p></template><style>x</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let unmatched = outcome
            .diagnostics
            .iter()
            .find(|d| matches!(d.kind, ParseErrorKind::UnmatchedEndTag { .. }))
            .expect("unmatched `</p>` diagnosed");
        assert_eq!(
            unmatched.kind,
            ParseErrorKind::UnmatchedEndTag { found: "p".into() }
        );
        // `p` occupies bytes 17..18 in the source.
        assert_eq!(error_range(unmatched.span), 17..18);
        assert!(
            outcome.diagnostics.iter().any(
                |d| matches!(&d.kind, ParseErrorKind::MissingEndTag { name } if name == "div")
            )
        );

        // Recovered tree: one `div` root, no `p` node, children untouched.
        let template = outcome.descriptor.template.expect("template recovered");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected one div root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert!(div.children.is_empty(), "unmatched close changed no tree");
        // `div` ends at the START of `</template>`, not past it.
        // The consumed-but-unmatched `</p>` bytes fall inside that region.
        assert_eq!(slice_of(source, div.span), "<div></p>");
        assert_eq!((div.span.lo.0 - SOURCE_BASE) as usize, 10);
        assert_eq!((div.span.hi.0 - SOURCE_BASE) as usize, 19);

        // The consumed ancestor close let the root loop continue into style.
        let style = outcome.descriptor.styles.first().expect("style not hidden");
        assert_eq!(style.content.as_inline().expect("inline style").value, "x");

        // A recoverable error still makes the public result an Err.
        let failure = parse_sfc(source).expect_err("must fail");
        assert!(failure.stopped_by.is_none());
        let error = failure
            .diagnostics
            .first()
            .expect("unmatched tag diagnostic");
        assert!(matches!(error.kind, ParseErrorKind::UnmatchedEndTag { .. }));
        assert_eq!(error_range(error.span), 17..18);
    }

    #[test]
    fn opaque_style_block_and_in_template_raw_text() {
        let source =
            "<template><style>a{b:>c}</style></template>\n<style scoped lang=css>.x{}</style>";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;

        let template = descriptor.template.expect("template");
        let [Node::Element(style_el)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected element");
        };
        let [Node::Text(raw, _)] = style_el.children.as_slice() else {
            panic!("expected raw text, got {:?}", style_el.children);
        };
        assert_eq!(raw, "a{b:>c}");

        let [style] = descriptor.styles.as_slice() else {
            panic!("expected one style block");
        };
        assert!(style.is_scoped);
        assert_eq!(style.lang, "css");
        assert_eq!(
            style.content.as_inline().expect("inline style").value,
            ".x{}"
        );
    }

    #[test]
    fn nested_template_does_not_close_outer_template() {
        let source = "<template><template v-slot:x><b/></template></template>";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        let template = descriptor.template.expect("template");
        let [Node::Element(inner)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected one element");
        };
        assert!(matches!(inner.tag_type, ElementKind::Template));
        assert_eq!(
            slice_of(source, inner.span),
            "<template v-slot:x><b/></template>"
        );
    }

    #[test]
    fn close_search_respects_name_boundary() {
        // `</scriptx>` must not close `<script>` inside a template
        let source = "<template><script>x</scriptx>y</script></template>";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        let template = descriptor.template.expect("template");
        let [Node::Element(script)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected script element");
        };
        let [Node::Text(raw, _)] = script.children.as_slice() else {
            panic!("expected raw text");
        };
        assert_eq!(raw, "x</scriptx>y");
    }

    #[test]
    fn script_block_is_opaque_and_ignored() {
        // Adapted in slice 2: root scripts are no longer opaque and ignored -
        // they are parsed with SWC on the original body. The body's `<b>{{ x }}`
        // is raw bytes, never HTML or interpolation, and must not end the block.
        let source = "<script setup>const a = `<b>{{ x }}</b>`</script>\n<template><i/></template>";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        assert!(descriptor.script_options.is_none());
        let setup = descriptor.script_setup.expect("parsed script setup");
        assert_eq!(
            setup.content.as_inline().expect("inline script").body.len(),
            1
        );
        let template = descriptor.template.expect("template");
        assert_eq!(
            template.content.as_inline().expect("inline template").len(),
            1
        );
    }

    #[test]
    fn missing_end_tag_is_error() {
        // Adapted to stack recovery: `</template>` matches no open frame,
        // so it finishes `div` at the close start with a missing-end
        // diagnostic and still consumes the root close. Nothing is
        // repaired and the strict form still fails.
        let source = "<template><div></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let missing: Vec<_> = outcome
            .diagnostics
            .iter()
            .filter(|d| matches!(d.kind, ParseErrorKind::MissingEndTag { .. }))
            .collect();
        assert_eq!(missing.len(), 1, "only the `div` end is missing");
        assert!(
            matches!(&missing[0].kind, ParseErrorKind::MissingEndTag { name } if name == "div")
        );
        // `div` name range inside its start tag
        assert_eq!(error_range(missing[0].span), 11..14);

        let template = outcome.descriptor.template.expect("template recovered");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected one div root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(slice_of(source, div.span), "<div>");
        // Ancestor close is not the element's own end tag: no close ranges
        assert_eq!(spans_of(source, div).2, None);
        // The root close starts at the end of the body
        assert_eq!(
            error_range(Span::new(template.content_span.hi, template.span.hi)),
            15..26
        );

        let failure = parse_sfc(source).expect_err("must fail");
        let error = failure
            .diagnostics
            .first()
            .expect("missing end tag diagnostic");
        assert!(matches!(error.kind, ParseErrorKind::MissingEndTag { .. }));
    }

    #[test]
    fn unmatched_close_consumes_only_itself() {
        // `</p>` matches no open frame: stack and tree stay untouched, so
        // the `span` keeps sitting inside `div`.
        let source = "<template><div></p><span>x</span></div></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::UnmatchedEndTag { found: "p".into() }]
        );

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected div root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Element(span)] = div.children.as_slice() else {
            panic!("span stayed inside div, got {:?}", div.children);
        };
        let [Node::Text(text, _)] = span.children.as_slice() else {
            panic!("expected text, got {:?}", span.children);
        };
        assert_eq!(text, "x");
    }

    #[test]
    fn ancestor_close_finishes_deeper_frames_at_its_start() {
        // `</div>` matches the non-top `div` frame: `span` is finished at
        // the START of `</div>` and diagnosed, `div` closes normally, and
        // the trailing text lands back at the root level.
        let source = "<template><div><span>x</div>y</template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::MissingEndTag {
                name: "span".into(),
            }]
        );

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div), Node::Text(tail, _)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected div + text roots, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(tail, "y");
        let [Node::Element(span)] = div.children.as_slice() else {
            panic!("expected span, got {:?}", div.children);
        };
        assert_eq!(slice_of(source, span.span), "<span>x");
        assert_eq!(slice_of(source, div.span), "<div><span>x</div>");
    }

    #[test]
    fn end_tag_matches_nearest_ancestor_not_root_template() {
        // A `</template>` matching an inner `<template>` frame closes that
        // frame (finishing the open `div` at its start), not the root.
        let source = "<template><template><div></template><b/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::MissingEndTag { name: "div".into() }]
        );

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(inner), Node::Element(b)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected inner template + b roots, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(inner.starting_tag.tag_name, "template");
        assert!(matches!(inner.tag_type, ElementKind::Element));
        assert_eq!(slice_of(source, inner.span), "<template><div></template>");
        assert_eq!(slice_of(source, template.span), source);
        assert_eq!(b.starting_tag.tag_name, "b");
        let [Node::Element(div)] = inner.children.as_slice() else {
            panic!("expected div inside inner, got {:?}", inner.children);
        };
        assert_eq!(div.starting_tag.tag_name, "div");
        // `div` finished at the START of the inner `</template>`
        assert_eq!(slice_of(source, div.span), "<div>");
    }

    #[test]
    fn eof_finishes_partial_frames_and_keeps_roots() {
        // EOF unwinds innermost-first with source-end spans; the record
        // keeps the exact content to EOF and no close range.
        let source = "<template><div><span>x";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let names: Vec<String> = outcome
            .diagnostics
            .iter()
            .filter_map(|d| match &d.kind {
                ParseErrorKind::MissingEndTag { name } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "span".to_string(),
                "div".to_string(),
                "template".to_string(),
            ]
        );

        let template = outcome
            .descriptor
            .template
            .expect("roots not dropped at EOF");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected div root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Element(span)] = div.children.as_slice() else {
            panic!("expected span, got {:?}", div.children);
        };
        let [Node::Text(text, _)] = span.children.as_slice() else {
            panic!("expected text, got {:?}", span.children);
        };
        assert_eq!(text, "x");
        assert_eq!(slice_of(source, div.span), "<div><span>x");
        // No own end tag at EOF: open/name are real, close sides are `None`
        assert_eq!(
            spans_of(source, div),
            ("<div>".to_string(), "div".to_string(), None, None)
        );
        assert_eq!(spans_of(source, span).2, None);
        assert_eq!(div.namespace, Namespace::Html);

        assert_eq!(slice_of(source, template.content_span), "<div><span>x");
        assert_eq!(error_range(template.content_span).end, source.len());
        assert_eq!(template.content_span.hi, template.span.hi);
    }

    #[test]
    fn table_cells_close_via_ancestor_without_inserted_tbody() {
        // No foster parenting or generated table sections: `</table>` is
        // an ancestor close that finishes `td` at its start, with the
        // source nesting kept exactly.
        let source = "<template><table><td>x</table></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::MissingEndTag { name: "td".into() }]
        );

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(table)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected table root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Element(td)] = table.children.as_slice() else {
            panic!("no tbody inserted, got {:?}", table.children);
        };
        assert_eq!(td.starting_tag.tag_name, "td");
        assert_eq!(slice_of(source, td.span), "<td>x");
    }

    #[test]
    fn malformed_end_tag_slash_diagnosed_inside_template() {
        let source = "<template><div></div/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let slash = outcome
            .diagnostics
            .iter()
            .find(|d| matches!(d.kind, ParseErrorKind::MalformedEndTagSlash))
            .expect("`</div/>` diagnosed inside the template");
        // The `/` at byte 20 is reported exactly
        assert_eq!(error_range(slash.span), 20..21);
        // Malformed end tag still closed `div` normally
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected div root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(slice_of(source, div.span), "<div></div/>");
        assert!(
            outcome
                .diagnostics
                .iter()
                .all(|d| matches!(d.kind, ParseErrorKind::MalformedEndTagSlash)),
            "no extra structure diagnostics: {:?}",
            outcome.diagnostics
        );
    }

    #[test]
    fn depth_limit_bounds_tree_and_recovers_scan_in_bounded_way() {
        // Default bound 256: 300 open `<div>`s build at most `max_depth`
        // frames, the rest are scanned as a counter-only suppressed
        // subtree, and every frame closes at EOF with diagnostics.
        let deep = format!("<template>{}</template>", "<div>".repeat(300));
        let outcome = parse_sfc_recoverable(&deep, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).contains(&ParseErrorKind::DepthLimitExceeded { limit: 256 }));
        // One diagnostic per suppressed entry, never per skipped byte
        let depth_diags = outcome
            .diagnostics
            .iter()
            .filter(|d| matches!(d.kind, ParseErrorKind::DepthLimitExceeded { .. }))
            .count();
        assert_eq!(depth_diags, 1);

        // Walk the built tree iteratively: its depth stays within the bound
        let template = outcome.descriptor.template.expect("template parsed");
        let mut depth = 0usize;
        let mut level = template
            .content
            .as_inline()
            .expect("inline template")
            .clone();
        while !level.is_empty() {
            depth += 1;
            let mut next = Vec::new();
            for node in level {
                if let Node::Element(element) = node {
                    next.extend(element.children.clone());
                }
            }
            level = next;
        }
        assert!(depth <= 257, "built tree depth {depth} exceeds the bound");

        // Fully closed deep input: recovery unwinds the counter and the
        // root close is still found, so later blocks parse as usual.
        let source = format!(
            "<template>{}</template><style>s</style>",
            "<a>".repeat(400) + &"</a>".repeat(400)
        );
        let outcome = parse_sfc_recoverable(&source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(outcome.descriptor.template.is_some());
        assert_eq!(outcome.descriptor.styles.len(), 1);
        assert_eq!(
            outcome.descriptor.styles[0]
                .content
                .as_inline()
                .expect("inline style")
                .value,
            "s"
        );
        let kinds = diag_kinds(&outcome);
        assert_eq!(
            kinds
                .iter()
                .filter(|k| matches!(k, ParseErrorKind::DepthLimitExceeded { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn max_depth_option_drops_only_over_limit_subtree() {
        // `max_depth: 2`: `c` would be the third open frame, so `c` and its
        // subtree are scanned but never built, diagnosed once at its name.
        let source = "<template><a><b><c>< x</c></b></a></template>";
        let options = SfcParseOptions {
            max_depth: 2,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::DepthLimitExceeded { limit: 2 }]
        );
        // The suppressed `</c>` only unwinds the virtual region: closes
        // below the bound still match their frames, so no other
        // diagnostics appear.

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(a)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected a root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Element(b)] = a.children.as_slice() else {
            panic!("expected b under a, got {:?}", a.children);
        };
        assert!(b.children.is_empty(), "over-limit `c` subtree is not built");
    }

    #[test]
    fn over_limit_root_close_keeps_precedence_after_malformed_depth() {
        // Root-close precedence bug: with `max_depth: 0` the `<div>` is
        // suppressed, but `</template>` must still end the template
        // instead of unwinding one virtual element and swallowing the
        // following style block.
        let source = "<template><div></template><style>x</style>";
        let options = SfcParseOptions {
            max_depth: 0,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::DepthLimitExceeded { limit: 0 }]
        );
        // The root close survived and the following style still parses
        let template = outcome.descriptor.template.expect("template kept");
        assert_eq!(
            slice_of(
                source,
                Span::new(template.content_span.hi, template.span.hi)
            ),
            "</template>"
        );
        let style = outcome.descriptor.styles.first().expect("style parsed");
        assert_eq!(style.content.as_inline().expect("inline style").value, "x");
    }

    #[test]
    fn vue_native_tag_names_are_independent_of_namespace() {
        let parsed = parse_sfc(
            "<template><svg><feBlend/></svg><math><ms>text</ms></math><ms/><MyPanel/></template>",
        )
        .expect("valid template");
        let template = parsed.descriptor.template.expect("template");
        let [
            Node::Element(svg),
            Node::Element(math),
            Node::Element(html_ms),
            Node::Element(panel),
        ] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected SVG, MathML, and two HTML-namespace roots");
        };
        let [Node::Element(blend)] = svg.children.as_slice() else {
            panic!("expected feBlend");
        };
        let [Node::Element(math_ms)] = math.children.as_slice() else {
            panic!("expected ms");
        };

        for (element, namespace) in [
            (blend, Namespace::Svg),
            (math_ms, Namespace::MathMl),
            (html_ms, Namespace::Html),
        ] {
            assert!(matches!(element.tag_type, ElementKind::Element));
            assert_eq!(element.namespace, namespace);
        }
        assert!(matches!(panel.tag_type, ElementKind::Component));
    }

    #[test]
    fn svg_foreign_object_children_get_html_native_modes() {
        // `foreignObject` children follow HTML integration rules: the
        // `textarea` there is HTML-native, so its body is RCDATA and the
        // `<b>` stays literal text.
        let source = "<template><svg><foreignObject><textarea><b>x</b></textarea></foreignObject></svg></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(svg)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected svg root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(svg.starting_tag.tag_name, "svg");
        assert_eq!(svg.namespace, Namespace::Svg);
        let [Node::Element(fo)] = svg.children.as_slice() else {
            panic!("expected foreignObject, got {:?}", svg.children);
        };
        assert_eq!(fo.starting_tag.tag_name, "foreignObject");
        assert_eq!(fo.namespace, Namespace::Svg);
        assert_eq!(
            spans_of(source, fo),
            (
                "<foreignObject>".to_string(),
                "foreignObject".to_string(),
                Some("</foreignObject>".to_string()),
                Some("foreignObject".to_string()),
            )
        );
        let [Node::Element(textarea)] = fo.children.as_slice() else {
            panic!("expected textarea, got {:?}", fo.children);
        };
        assert_eq!(textarea.namespace, Namespace::Html, "integration point");
        let [Node::Text(raw, span)] = textarea.children.as_slice() else {
            panic!(
                "textarea body must stay literal, got {:?}",
                textarea.children
            );
        };
        assert_eq!(raw, "<b>x</b>");
        assert_eq!(slice_of(source, *span), "<b>x</b>");

        // Outside the integration point `textarea` is an ordinary foreign
        // element: markup children are parsed again.
        let source = "<template><svg><textarea><b>x</b></textarea></svg></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(svg)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected svg root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Element(textarea)] = svg.children.as_slice() else {
            panic!("expected textarea, got {:?}", svg.children);
        };
        assert_eq!(textarea.namespace, Namespace::Svg);
        let [Node::Element(b)] = textarea.children.as_slice() else {
            panic!(
                "`<b>` must be an element under foreign textarea, got {:?}",
                textarea.children
            );
        };
        assert_eq!(b.starting_tag.tag_name, "b");
        assert_eq!(b.namespace, Namespace::Svg);
    }

    #[test]
    fn svg_title_children_integrate_html_but_text_does_not() {
        // `title` is an SVG integration point: inside it `textarea` is
        // HTML-native RCDATA. `text` is not: foreign markup children.
        let source = "<template><svg><title><textarea><b></textarea></title></svg></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(svg)] = template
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
        let [Node::Element(title)] = svg.children.as_slice() else {
            panic!("{:?}", svg.children);
        };
        assert_eq!(title.namespace, Namespace::Svg);
        let [Node::Element(textarea)] = title.children.as_slice() else {
            panic!("{:?}", title.children);
        };
        assert_eq!(
            textarea.namespace,
            Namespace::Html,
            "`title` integrates HTML"
        );
        let [Node::Text(raw, _)] = textarea.children.as_slice() else {
            panic!(
                "integrated textarea must be RCDATA, got {:?}",
                textarea.children
            );
        };
        assert_eq!(raw, "<b>");

        let source = "<template><svg><text><textarea><b></textarea></text></svg></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(svg)] = template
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
        let [Node::Element(text)] = svg.children.as_slice() else {
            panic!("{:?}", svg.children);
        };
        assert_eq!(text.namespace, Namespace::Svg);
        let [Node::Element(textarea)] = text.children.as_slice() else {
            panic!("{:?}", text.children);
        };
        assert_eq!(textarea.namespace, Namespace::Svg);
        let [Node::Element(b)] = textarea.children.as_slice() else {
            panic!(
                "foreign textarea keeps markup children, got {:?}",
                textarea.children
            );
        };
        assert_eq!(b.starting_tag.tag_name, "b");
    }

    #[test]
    fn mathml_text_children_integrate_except_mglyph() {
        // `mtext` integrates HTML; `mglyph` stays MathML, so the
        // `textarea` under it is not HTML-native.
        let source = "<template><math><mtext><textarea><b></textarea></mtext></math></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(math)] = template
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
        assert_eq!(math.namespace, Namespace::MathMl);
        let [Node::Element(mtext)] = math.children.as_slice() else {
            panic!("{:?}", math.children);
        };
        assert_eq!(mtext.namespace, Namespace::MathMl);
        let [Node::Element(textarea)] = mtext.children.as_slice() else {
            panic!("{:?}", mtext.children);
        };
        assert_eq!(
            textarea.namespace,
            Namespace::Html,
            "MathML text integrates HTML"
        );
        let [Node::Text(raw, _)] = textarea.children.as_slice() else {
            panic!(
                "integrated textarea must be RCDATA, got {:?}",
                textarea.children
            );
        };
        assert_eq!(raw, "<b>");

        let source =
            "<template><math><mi><mglyph><textarea><b></textarea></mglyph></mi></math></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(math)] = template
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
        let [Node::Element(mi)] = math.children.as_slice() else {
            panic!("{:?}", math.children);
        };
        let [Node::Element(mglyph)] = mi.children.as_slice() else {
            panic!("{:?}", mi.children);
        };
        assert_eq!(mglyph.starting_tag.tag_name, "mglyph");
        assert_eq!(
            mglyph.namespace,
            Namespace::MathMl,
            "exception to integration"
        );
        let [Node::Element(textarea)] = mglyph.children.as_slice() else {
            panic!("{:?}", mglyph.children);
        };
        assert_eq!(textarea.namespace, Namespace::MathMl);
        let [Node::Element(b)] = textarea.children.as_slice() else {
            panic!("`mglyph` children stay MathML, got {:?}", textarea.children);
        };
        assert_eq!(b.starting_tag.tag_name, "b");
    }

    #[test]
    fn math_annotation_xml_resolves_static_encoding_and_svg() {
        // Static `encoding` compared ASCII-case-insensitively: `TEXT/HTML`
        // enables the HTML integration.
        let source = "<template><math><annotation-xml encoding=\"TEXT/HTML\"><textarea><b></textarea></annotation-xml></math></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(math)] = template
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
        let [Node::Element(ann)] = math.children.as_slice() else {
            panic!("{:?}", math.children);
        };
        assert_eq!(ann.namespace, Namespace::MathMl);
        let [Node::Element(textarea)] = ann.children.as_slice() else {
            panic!("{:?}", ann.children);
        };
        assert_eq!(textarea.namespace, Namespace::Html, "static HTML encoding");
        let [Node::Text(raw, _)] = textarea.children.as_slice() else {
            panic!(
                "`TEXT/HTML` encoding must integrate HTML, got {:?}",
                textarea.children
            );
        };
        assert_eq!(raw, "<b>");

        // No static `encoding`: children remain MathML. A dynamic
        // `:encoding` is never resolved from source.
        for source in [
            "<template><math><annotation-xml><textarea><b></textarea></annotation-xml></math></template>",
            "<template><math><annotation-xml :encoding=\"'text/html'\"><textarea><b></textarea></annotation-xml></math></template>",
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            assert!(outcome.hard_error.is_none());
            let template = outcome.descriptor.template.expect("template");
            let [Node::Element(math)] = template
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
            let [Node::Element(ann)] = math.children.as_slice() else {
                panic!("{:?}", math.children);
            };
            let [Node::Element(textarea)] = ann.children.as_slice() else {
                panic!("{:?}", ann.children);
            };
            assert_eq!(textarea.namespace, Namespace::MathMl, "no static encoding");
            let [Node::Element(b)] = textarea.children.as_slice() else {
                panic!(
                    "children must stay MathML for `{source}`, got {:?}",
                    textarea.children
                );
            };
            assert_eq!(b.starting_tag.tag_name, "b");
        }

        // `annotation-xml` hosts an SVG child directly: inside it `br` is
        // an ordinary foreign element, not an HTML void, proven by the
        // `</br>` matching its frame without diagnostics.
        let source = "<template><math><annotation-xml><svg><br></br></svg></annotation-xml></math></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(math)] = template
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
        let [Node::Element(ann)] = math.children.as_slice() else {
            panic!("{:?}", math.children);
        };
        let [Node::Element(svg)] = ann.children.as_slice() else {
            panic!("{:?}", ann.children);
        };
        assert_eq!(svg.namespace, Namespace::Svg, "annotation-xml hosts SVG");
        let [Node::Element(br)] = svg.children.as_slice() else {
            panic!(
                "`br` must be a real foreign frame under SVG, got {:?}",
                svg.children
            );
        };
        assert_eq!(br.namespace, Namespace::Svg);
        assert!(br.children.is_empty());
        // Void shortcut not applied in SVG: `br` really opened and closed
        assert_eq!(
            spans_of(source, br).2,
            Some("</br>".to_string()),
            "close ranges are real"
        );
    }

    #[test]
    fn uppercase_components_never_take_native_modes() {
        // Exact-case native names: `TextArea`, `Input`, `Style` are
        // components (never RCDATA/void/raw), while the lowercase spellings
        // keep their HTML-native modes.
        let source = concat!(
            "<template>",
            "<TextArea>x</TextArea><textarea><b></textarea>",
            "<Input>y</Input><input>",
            "<Style><b/></Style><style><b/></style>",
            "</template>",
        );
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let template = outcome.descriptor.template.expect("template");
        let [
            Node::Element(text_area),
            Node::Element(textarea),
            Node::Element(input_upper),
            Node::Element(input),
            Node::Element(style_upper),
            Node::Element(style),
        ] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected six roots, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert!(matches!(text_area.tag_type, ElementKind::Component));
        let [Node::Text(text, _)] = text_area.children.as_slice() else {
            panic!(
                "`TextArea` body is ordinary markup, got {:?}",
                text_area.children
            );
        };
        assert_eq!(text, "x");
        assert!(matches!(textarea.tag_type, ElementKind::Element));
        let [Node::Text(raw, _)] = textarea.children.as_slice() else {
            panic!("`textarea` must be RCDATA, got {:?}", textarea.children);
        };
        assert_eq!(raw, "<b>");
        assert!(matches!(input_upper.tag_type, ElementKind::Component));
        assert!(matches!(input.tag_type, ElementKind::Element));
        assert!(input.children.is_empty(), "lowercase `input` stays void");
        assert_eq!(spans_of(source, input).2, None, "void has no close ranges");
        assert_eq!(text_area.namespace, Namespace::Html);
        assert!(matches!(style_upper.tag_type, ElementKind::Component));
        let [Node::Element(b)] = style_upper.children.as_slice() else {
            panic!(
                "`Style` body is ordinary markup, got {:?}",
                style_upper.children
            );
        };
        assert_eq!(b.starting_tag.tag_name, "b");
        let [Node::Text(raw, _)] = style.children.as_slice() else {
            panic!("`style` must stay raw, got {:?}", style.children);
        };
        assert_eq!(raw, "<b/>");

        // Uppercase `Input` is not void: an unclosed frame is diagnosed.
        let source = "<template><Input>x</template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(
            diag_kinds(&outcome).contains(&ParseErrorKind::MissingEndTag {
                name: "Input".into()
            })
        );
    }

    #[test]
    fn cdata_is_literal_text_in_foreign_content_and_diagnosed_in_html() {
        let source = "<template><svg><text><![CDATA[a<b]]></text></svg></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(svg)] = template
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
        let [Node::Element(text)] = svg.children.as_slice() else {
            panic!("{:?}", svg.children);
        };
        let [Node::Text(content, span)] = text.children.as_slice() else {
            panic!(
                "CDATA must yield one literal text node, got {:?}",
                text.children
            );
        };
        assert_eq!(content, "a<b");
        assert_eq!(slice_of(source, *span), "a<b");

        // CDATA is foreign-content syntax: in HTML it is diagnosed and
        // produces no node.
        let source = "<template><div><![CDATA[x]]></div></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert_eq!(diag_kinds(&outcome), vec![ParseErrorKind::CdataInHtml]);
        // The whole `<![CDATA[x]]>` at bytes 15..28 is reported
        assert_eq!(error_range(outcome.diagnostics[0].span), 15..28);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div)] = template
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
        assert!(div.children.is_empty(), "no node from HTML CDATA");
    }

    #[test]
    fn strict_raw_iframe_is_a_named_difference_from_vue() {
        // Design doc section 8: `iframe` keeps raw fallback text with no
        // interpolation or decoding. Vue parses ordinary children here;
        // this is the deliberate, named difference.
        let source = "<template><iframe><b>x</b></iframe></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(iframe)] = template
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
        let [Node::Text(raw, _)] = iframe.children.as_slice() else {
            panic!("strict RAWTEXT: got {:?}", iframe.children);
        };
        assert_eq!(raw, "<b>x</b>");

        // Opt-out restores ordinary children.
        let options = SfcParseOptions {
            strict_raw: false,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(iframe)] = template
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
        let [Node::Element(b)] = iframe.children.as_slice() else {
            panic!(
                "`strict_raw: false` must parse children, got {:?}",
                iframe.children
            );
        };
        assert_eq!(b.starting_tag.tag_name, "b");
    }

    #[test]
    fn plaintext_diagnosed_without_swallowing_later_blocks() {
        let source = "<template><plaintext>a</template><style>s</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let kinds = diag_kinds(&outcome);
        assert!(kinds.contains(&ParseErrorKind::UnsupportedPlaintext));
        assert!(kinds.contains(&ParseErrorKind::MissingEndTag {
            name: "plaintext".into(),
        }));

        // It behaved like an ordinary element, finished at the root
        // close start, and the style block after it still parsed.
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(plaintext)] = template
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
        assert_eq!(slice_of(source, plaintext.span), "<plaintext>a");
        let style = outcome
            .descriptor
            .styles
            .first()
            .expect("style not swallowed");
        assert_eq!(style.content.as_inline().expect("inline style").value, "s");
    }

    #[test]
    fn v_pre_consumed_once_inherited_in_subtree_and_restored() {
        // Order independent: a late `v-pre` still activates; the
        // activating attribute is not emitted, a nested `v-pre` under
        // inherited suppression stays literal, and closing the frame
        // restores normal interpretation for siblings.
        let source = "<template><div :x=\"1\" v-pre><span v-pre/></div><p v-pre/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div), Node::Element(p)] = template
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
        let marker = div
            .starting_tag
            .directives
            .as_ref()
            .and_then(|directives| directives.v_pre.as_ref())
            .expect("activating v-pre");
        assert_eq!(slice_of(source, marker.name_span), "v-pre");
        assert_eq!(
            marker.name_span.lo.0 as usize - 1,
            source.find("v-pre").unwrap()
        );
        assert_eq!(attr_names(div), vec![":x".to_string()]);
        let [Node::Element(span)] = div.children.as_slice() else {
            panic!("{:?}", div.children);
        };
        assert_eq!(
            attr_names(span),
            vec!["v-pre".to_string()],
            "nested `v-pre` stays literal under inherited suppression"
        );
        assert_eq!(
            attr_names(p),
            Vec::<String>::new(),
            "restored activation is consumed"
        );

        // Same activation with the attributes swapped: `:x` of a broken
        // looking binding is kept as a regular attribute either way.
        let source = "<template><div v-pre :x=\"1\"/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div)] = template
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
        assert_eq!(attr_names(div), vec![":x".to_string()]);

        // v-pre suppresses builtin/component/template interpretation over
        // the whole subtree; after the frame closes, siblings are
        // classified normally again.
        let source = concat!(
            "<template>",
            "<div v-pre><MyComp/><Transition/><template v-pre><i/></template></div>",
            "<MyComp/>",
            "</template>",
        );
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div), Node::Element(outer)] = template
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
        assert!(
            matches!(outer.tag_type, ElementKind::Component),
            "classification restored outside the v-pre subtree"
        );
        let [
            Node::Element(my_comp),
            Node::Element(transition),
            Node::Element(inner),
        ] = div.children.as_slice()
        else {
            panic!("{:?}", div.children);
        };
        assert!(
            matches!(my_comp.tag_type, ElementKind::Element),
            "component interpretation suppressed under v-pre"
        );
        assert!(
            matches!(transition.tag_type, ElementKind::Element),
            "builtin interpretation suppressed under v-pre"
        );
        assert!(
            matches!(inner.tag_type, ElementKind::Element),
            "`<template>` loses carrier handling under v-pre: not transformed or slotted"
        );
        assert_eq!(attr_names(inner), vec!["v-pre".to_string()]);
    }

    /// Review-only footprint report for the persistent element metadata
    /// (no behavior attached). The legacy layout baseline is a local
    /// mirror of the pre-change field list.
    #[test]
    fn element_metadata_footprint() {
        use std::mem::size_of;

        #[allow(dead_code)]
        struct LegacyElementNode {
            tag_type: ElementKind,
            starting_tag: StartingTag,
            children: Vec<Node>,
            template_scope: u32,
            patch_hints: fervid_core::PatchHints,
            span: Span,
            codegen_node: Option<Box<fervid_core::ElementCodegenNode>>,
        }

        println!(
            "ElementSource={} Option<ElementSource>={} Namespace={} \
             ElementNode_legacy={} ElementNode_new={} Node={}",
            size_of::<ElementSpans>(),
            size_of::<Option<ElementSpans>>(),
            size_of::<Namespace>(),
            size_of::<LegacyElementNode>(),
            size_of::<ElementNode>(),
            size_of::<Node>(),
        );
    }

    #[test]
    fn over_limit_region_keeps_case_sensitive_modes() {
        // Inside a suppressed region the HTML void shortcut must not
        // apply to an uppercase spelling: `</BR>` unwinds the virtual
        // region instead of becoming an unmatched close.
        let source = "<template><a><BR>x</BR></a></template>";
        let options = SfcParseOptions {
            max_depth: 1,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::DepthLimitExceeded { limit: 1 }]
        );
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(a)] = template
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
        assert!(a.children.is_empty(), "suppressed subtree builds nothing");
    }

    #[test]
    fn max_depth_is_clamped_to_the_hard_ceiling() {
        // A user-specified `u16::MAX` must not enable an AST whose
        // recursive drop would overflow the stack: the effective cap is
        // `HARD_MAX_DEPTH` and the diagnostic reports that cap.
        let options = SfcParseOptions {
            max_depth: u16::MAX,
            ..Default::default()
        };
        let source = format!("<template>{}</template>", "<div>".repeat(300));
        let outcome = parse_sfc_recoverable(&source, &options);
        assert!(outcome.hard_error.is_none());
        assert!(
            diag_kinds(&outcome).contains(&ParseErrorKind::DepthLimitExceeded {
                limit: HARD_MAX_DEPTH
            })
        );
        let template = outcome.descriptor.template.expect("template");
        let mut depth = 0usize;
        let mut level = template
            .content
            .as_inline()
            .expect("inline template")
            .clone();
        while !level.is_empty() {
            depth += 1;
            let mut next = Vec::new();
            for node in level {
                if let Node::Element(element) = node {
                    next.extend(element.children.clone());
                }
            }
            level = next;
        }
        assert!(
            depth <= HARD_MAX_DEPTH as usize + 1,
            "built tree depth {depth}"
        );
    }

    #[test]
    fn suppression_budget_stays_fixed_and_resyncs_root_close() {
        // 10000 open `<div>`s at `max_depth: 0`: the suppressed-scan
        // storage is capped at `HARD_MAX_DEPTH` records, one budget
        // diagnostic switches to coarse resync, and the root close still
        // lands so the following style block is kept.
        let source = format!(
            "<template>{}</template><style>x</style>",
            "<div>".repeat(10000)
        );
        let options = SfcParseOptions {
            max_depth: 0,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(&source, &options);
        assert!(outcome.hard_error.is_none());
        let kinds = diag_kinds(&outcome);
        assert!(kinds.contains(&ParseErrorKind::DepthLimitExceeded { limit: 0 }));
        assert_eq!(
            kinds
                .iter()
                .filter(|k| matches!(
                    k,
                    ParseErrorKind::SuppressionBudgetExceeded {
                        budget: HARD_MAX_DEPTH
                    }
                ))
                .count(),
            1,
            "coarse resync diagnosed once, not per element"
        );
        // Nothing deep was built at all
        let template = outcome.descriptor.template.expect("template");
        assert!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .is_empty()
        );
        // Root close survived the coarse resync
        assert_eq!(
            slice_of(
                &source,
                Span::new(template.content_span.hi, template.span.hi)
            ),
            "</template>"
        );
        let style = outcome.descriptor.styles.first().expect("style kept");
        assert_eq!(style.content.as_inline().expect("inline style").value, "x");
    }

    #[test]
    fn suppressed_frames_do_not_forget_the_root_close() {
        // `max_depth: 0`: `<svg>` and `<br>` are suppressed records; the
        // blind region unwinding must still let `</template>` act as the
        // root close, not be spent unwinding the region and swallowing
        // the style block.
        let source = "<template><svg><br></svg></template><style>x</style>";
        let options = SfcParseOptions {
            max_depth: 0,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        assert_eq!(
            diag_kinds(&outcome),
            vec![ParseErrorKind::DepthLimitExceeded { limit: 0 }]
        );
        let template = outcome.descriptor.template.expect("template");
        assert!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .is_empty(),
            "over-limit frames are not built"
        );
        assert_eq!(
            slice_of(
                source,
                Span::new(template.content_span.hi, template.span.hi)
            ),
            "</template>"
        );
        assert_eq!(
            outcome
                .descriptor
                .styles
                .first()
                .expect("style kept")
                .content
                .as_inline()
                .expect("inline style")
                .value,
            "x"
        );
    }

    pub(crate) fn local_slice<'a>(source: &'a str, range: &Range<usize>) -> &'a str {
        &source[range.clone()]
    }

    fn attr_names(el: &ElementNode) -> Vec<String> {
        el.starting_tag
            .attributes
            .iter()
            .map(|attr| match attr {
                AttributeOrBinding::RegularAttribute { name, .. } => name.to_string(),
                other => panic!("expected a regular attribute, got {other:?}"),
            })
            .collect()
    }

    /// Located tag metadata as source slices: (open, name, close,
    /// close_name). The new parser must always set it; `None` close sides
    /// mean no own end tag existed (void, self-closing, ancestor close,
    /// EOF), never a fabricated range.
    fn spans_of(
        source: &str,
        el: &ElementNode,
    ) -> (String, String, Option<String>, Option<String>) {
        let src = el
            .spans
            .expect("source metadata must be set by the new parser");
        (
            slice_of(source, src.open).to_string(),
            slice_of(source, src.name).to_string(),
            src.close.map(|s| slice_of(source, s).to_string()),
            src.close_name.map(|s| slice_of(source, s).to_string()),
        )
    }

    /// HTML-whitespace trim of a content range; distinct from Rust's
    /// Unicode `trim`.
    fn trimmed_range(source: &str, range: Range<usize>) -> Range<usize> {
        let bytes = source.as_bytes();
        let mut s = range.start;
        let mut e = range.end;
        while s < e && is_html_ws(bytes[s]) {
            s += 1;
        }
        while e > s && is_html_ws(bytes[e - 1]) {
            e -= 1;
        }
        s..e
    }

    fn record_of(fragment: &str) -> LocatedAttribute {
        let options = default_options();
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        cursor.parse_attribute().expect("valid attribute")
    }

    #[test]
    fn required_spacing_example_lf() {
        // Exact spec fragment: space after `=`, then one physical LF
        let fragment = ":attribute-name   = \n \"   some value\"";
        let rec = record_of(fragment);

        assert_eq!(rec.name, 0..15);
        assert_eq!(local_slice(fragment, &rec.name), ":attribute-name");
        assert_eq!(rec.value_outer, Some(22..37));
        assert_eq!(
            local_slice(fragment, &rec.value_outer.unwrap()),
            "\"   some value\""
        );
        assert_eq!(rec.value_content, Some(23..36));
        assert_eq!(
            local_slice(fragment, rec.value_content.as_ref().unwrap()),
            "   some value"
        );
        assert_eq!(rec.value_quote, Some(b'"'));
        // Trimmed meaningful content keeps exact byte bounds
        assert_eq!(trimmed_range(fragment, rec.value_content.unwrap()), 26..36);
        assert_eq!(rec.whole, 0..37);
    }

    #[test]
    fn required_spacing_example_crlf_shifts_later_ranges_only() {
        let fragment = ":attribute-name   = \r\n \"   some value\"";
        let rec = record_of(fragment);

        // Ranges before the newline are unchanged
        assert_eq!(rec.name, 0..15);
        // Ranges after it shift by exactly one byte
        assert_eq!(rec.value_outer, Some(23..38));
        assert_eq!(rec.value_content, Some(24..37));
        assert_eq!(trimmed_range(fragment, rec.value_content.unwrap()), 27..37);
        assert_eq!(rec.whole, 0..38);
    }

    #[test]
    fn attribute_value_kinds_stay_distinct() {
        let fragment = "a b=\"\" c=\" \" d=raw>";
        let options = default_options();
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let (recs, closed) = cursor.parse_attributes().expect("valid attribute list");
        assert!(!closed);
        assert_eq!(recs.len(), 4);

        // Valueless: no `=` at all, both value ranges `None`
        assert_eq!(recs[0].name, 0..1);
        assert_eq!(recs[0].value_outer, None);
        assert_eq!(recs[0].value_content, None);
        assert_eq!(recs[0].whole, 0..1);

        // Empty quoted value: zero-length content inside the quotes
        assert_eq!(recs[1].value_outer, Some(4..6));
        assert_eq!(recs[1].value_content, Some(5..5));
        assert_eq!(recs[1].value_quote, Some(b'"'));

        // Whitespace-only quoted value differs from both empty and missing
        assert_eq!(recs[2].value_outer, Some(9..12));
        assert_eq!(recs[2].value_content, Some(10..11));
        assert_eq!(
            local_slice(fragment, recs[2].value_content.as_ref().unwrap()),
            " "
        );

        // Unquoted: syntax range equals content range, no quote byte
        assert_eq!(recs[3].value_outer, Some(15..18));
        assert_eq!(recs[3].value_content, Some(15..18));
        assert_eq!(recs[3].value_quote, None);
    }

    #[test]
    fn empty_unquoted_value_is_malformed_not_empty() {
        // `a=>` is a missing value: diagnosed, distinct from `a=""` and
        // from valueless `a`
        let fragment = "e=>";
        let options = default_options();
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let error = cursor.parse_attributes().expect_err("must fail");
        assert_eq!(error.kind, ParseErrorKind::MalformedAttribute);
        // Zero-length range at the position where the value should start
        assert_eq!(error_range(error.span), 2..2);
    }

    #[test]
    fn eof_and_malformed_attribute_positions_are_reported() {
        // Malformed `a=` at EOF: no value is fabricated
        let fragment = "div a=";
        let options = default_options();
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let error = cursor.parse_attributes().expect_err("must fail");
        assert_eq!(error.kind, ParseErrorKind::UnexpectedEof);
        assert_eq!(error_range(error.span), 6..6);

        // Unterminated quoted value at EOF
        let fragment = "div a=\"x";
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let error = cursor.parse_attributes().expect_err("must fail");
        assert_eq!(error.kind, ParseErrorKind::UnexpectedEof);
        assert_eq!(error_range(error.span), 8..8);

        // Leading `=` cannot start a name: reported, never made into a name
        let fragment = "=x";
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let error = cursor.parse_attributes().expect_err("must fail");
        assert_eq!(error.kind, ParseErrorKind::MalformedAttribute);
        assert_eq!(error_range(error.span), 0..1);
    }

    #[test]
    fn stray_slash_is_an_error_not_skipped() {
        // `/` inside an unquoted value stays part of the value (HTML5), so
        // the syntax error is the `/` at attribute-name-start position
        let fragment = "div a=1 / b=2>";
        let options = default_options();
        let mut cursor = SfcParser::new(fragment, SOURCE_BASE, &options);
        let error = cursor.parse_attributes().expect_err("must fail");
        assert_eq!(error.kind, ParseErrorKind::MalformedMarkup);
        // The `/` at byte 8 is exactly where the syntax error is
        assert_eq!(error_range(error.span), 8..9);
    }

    #[test]
    fn unicode_names_and_values_keep_byte_ranges() {
        // cspell:disable-next-line
        let fragment = "ключ=\"ключ\"";
        // Four 2-byte Cyrillic letters, `=` at 8, quote at 9
        let rec = record_of(fragment);
        assert_eq!(rec.name, 0..8);
        // cspell:disable-next-line
        assert_eq!(local_slice(fragment, &rec.name), "ключ");
        assert_eq!(rec.value_content, Some(10..18));
        // cspell:disable-next-line
        assert_eq!(local_slice(fragment, &rec.value_content.unwrap()), "ключ");

        // Astral characters are 4 bytes; ranges must stay on boundaries
        // cspell:disable-next-line
        let fragment = "ünïcödé=\"🎲 a\"";
        let rec = record_of(fragment);
        // cspell:disable-next-line
        assert_eq!(local_slice(fragment, &rec.name), "ünïcödé");
        assert_eq!(
            local_slice(fragment, rec.value_content.as_ref().unwrap()),
            "🎲 a"
        );
        // u(2)n(1)ï(2)c(1)ö(2)d(1)é(2) = 11 bytes, `=`, quote, then content
        assert_eq!(rec.value_content, Some(13..19));
    }

    #[test]
    fn eof_malformed_end_tags_never_overshoot_source() {
        // `</` at EOF: EOF reported at `len`, not past it
        let source = "<template><div></";
        let error = parse_sfc(source)
            .expect_err("must fail")
            .stopped_by
            .expect("stopping error");
        assert_eq!(error.kind, ParseErrorKind::MalformedMarkup);
        assert_eq!(error_range(error.span), 17..17);

        // End tag name without `>` at EOF
        let source = "<template><div></div";
        let error = parse_sfc(source)
            .expect_err("must fail")
            .stopped_by
            .expect("stopping error");
        assert_eq!(error.kind, ParseErrorKind::MalformedMarkup);
        assert_eq!(error_range(error.span), 20..20);
    }

    #[test]
    fn non_ascii_tag_like_text_and_end_tag_errors_stay_on_char_boundaries() {
        // A non-ASCII character cannot start an HTML tag name
        let source = "<template><é>";
        let failure = parse_sfc(source).expect_err("outer template is unclosed");
        assert!(failure.stopped_by.is_none());
        let template = failure
            .partial
            .descriptor
            .template
            .expect("partial template");
        let [Node::Text(text, span)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected literal text");
        };
        assert_eq!(text, "<é>");
        assert_eq!(slice_of(source, *span), "<é>");

        // `</é`: end-tag scan reports the full character range
        let source = "<template></é>";
        let error = parse_sfc(source)
            .expect_err("must fail")
            .stopped_by
            .expect("stopping error");
        assert_eq!(error.kind, ParseErrorKind::MalformedMarkup);
        assert_eq!(error_range(error.span), 12..14);
        assert_eq!(slice_of(source, error.span), "é");
    }

    #[test]
    fn literal_less_than_stays_in_the_text_run_before_markup() {
        for opener in ["<div>", "<div v-pre>"] {
            let source = format!("<template>{opener}a < b <<span/></div></template>");
            let parsed = parse_sfc(&source).expect("literal text before a tag");
            let template = parsed.descriptor.template.expect("template");
            let [Node::Element(div)] = template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice()
            else {
                panic!("expected div");
            };
            let [Node::Text(text, span), Node::Element(child)] = div.children.as_slice() else {
                panic!("expected one text run followed by an element");
            };
            assert_eq!(text, "a < b <");
            assert_eq!(slice_of(&source, *span), "a < b <");
            assert_eq!(child.starting_tag.tag_name, "span");
        }
    }

    #[test]
    fn trailing_less_than_preserves_the_partial_template() {
        let source = "<template><div><";
        let failure = parse_sfc(source).expect_err("EOF in tag");
        assert!(failure.stopped_by.is_none());
        let eof = failure.diagnostics.first().expect("EOF diagnostic");
        assert_eq!(eof.kind, ParseErrorKind::UnexpectedEof);
        assert_eq!(error_range(eof.span), source.len()..source.len());

        let template = failure
            .partial
            .descriptor
            .template
            .expect("partial template");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected partial div");
        };
        let [Node::Text(text, span)] = div.children.as_slice() else {
            panic!("expected a literal `<`");
        };
        assert_eq!(text, "<");
        assert_eq!(slice_of(source, *span), "<");
        assert_eq!(slice_of(source, div.span), "<div><");
    }

    #[test]
    fn configurable_base_shifts_spans_and_oversize_is_rejected() {
        let source = "<template><i/></template>";
        let options = SfcParseOptions {
            source_base: 100,
            ..Default::default()
        };
        let descriptor = parse_sfc_with_options(source, &options)
            .expect("valid SFC")
            .descriptor;
        let template = descriptor.template.expect("template");
        assert_eq!(template.span.lo.0, 100);
        assert_eq!(template.span.hi.0, 100 + source.len() as u32);
        let lo = (template.span.lo.0 - 100) as usize;
        let hi = (template.span.hi.0 - 100) as usize;
        assert_eq!(&source[lo..hi], source);

        // base + len > u32::MAX is rejected before parsing, no truncation
        let options = SfcParseOptions {
            source_base: u32::MAX - 1,
            ..Default::default()
        };
        let failure = parse_sfc_with_options("abc", &options).expect_err("must fail");
        assert!(failure.diagnostics.is_empty());
        let error = failure.stopped_by.expect("stopping error");
        assert_eq!(error.kind, ParseErrorKind::SourceTooLarge);
        assert_eq!(error.span, DUMMY_SP);
    }

    pub(crate) fn default_options() -> SfcParseOptions {
        SfcParseOptions::default()
    }

    pub(crate) fn error_range(span: Span) -> Range<usize> {
        (span.lo.0 - SOURCE_BASE) as usize..(span.hi.0 - SOURCE_BASE) as usize
    }

    pub(crate) fn diag_kinds(outcome: &ParseInspection) -> Vec<ParseErrorKind> {
        outcome.diagnostics.iter().map(|d| d.kind.clone()).collect()
    }

    #[test]
    fn blocks_have_exact_empty_nonempty_and_self_closing_spans() {
        let source = "<style></style><note>x</note><custom/>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        // `ignore_empty` keeps only the nonempty custom block here
        assert_eq!(outcome.descriptor.custom_blocks.len(), 1);
        assert!(outcome.descriptor.styles.is_empty());

        let options = SfcParseOptions {
            ignore_empty: false,
            ..default_options()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none());
        let [style] = outcome.descriptor.styles.as_slice() else {
            panic!("expected the empty style");
        };
        assert_eq!(error_range(style.content_span), 7..7);
        assert_eq!(error_range(style.span), 0..15);
        assert_eq!(
            slice_of(source, Span::new(style.span.lo, style.content_span.lo)),
            "<style>"
        );
        assert_eq!(
            slice_of(source, Span::new(style.content_span.hi, style.span.hi)),
            "</style>"
        );

        let [note, custom] = outcome.descriptor.custom_blocks.as_slice() else {
            panic!("expected both custom blocks");
        };
        assert_eq!(note.name, "note");
        assert_eq!(error_range(note.content.span), 21..22);
        assert_eq!(note.content.value, "x");
        assert_eq!(note.spans.close.map(error_range), Some(22..29));

        // Self-closing blocks get a real zero-length content span, no close
        assert_eq!(custom.name, "custom");
        assert_eq!(error_range(custom.spans.open), 29..38);
        assert_eq!(error_range(custom.content.span), 38..38);
        assert_eq!(custom.spans.close, None);
        assert_eq!(error_range(custom.span), 29..38);
    }

    #[test]
    fn script_swc_spans_are_absolute_after_crlf_and_unicode() {
        use swc_core::common::Spanned;
        use swc_core::ecma::ast::{Decl, Expr, ModuleItem, Stmt};

        let source = "<script>const é = 1;\r\nconst b = `x<b`;</script>\n<template><i/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let legacy = outcome.descriptor.script_options.expect("parsed script");
        // The body span keeps CRLF and backticks intact
        assert_eq!(
            slice_of(source, legacy.content_span),
            "const é = 1;\r\nconst b = `x<b`;"
        );
        assert!(matches!(legacy.lang, SfcScriptLang::Es));
        assert_eq!(
            legacy
                .content
                .as_inline()
                .expect("inline script")
                .body
                .len(),
            2
        );

        // Statement spans are absolute at the source base
        let span0 = legacy.content.as_inline().expect("inline script").body[0].span();
        let (lo, hi) = (
            (span0.lo.0 - SOURCE_BASE) as usize,
            (span0.hi.0 - SOURCE_BASE) as usize,
        );
        assert_eq!(&source[lo..hi], "const é = 1;");

        // Nested template-literal spans survive CRLF and Unicode
        let ModuleItem::Stmt(Stmt::Decl(Decl::Var(var))) =
            &legacy.content.as_inline().expect("inline script").body[1]
        else {
            panic!(
                "expected var decl, got {:?}",
                legacy.content.as_inline().expect("inline script").body[1]
            );
        };
        let Some(Expr::Tpl(tpl)) = var.decls[0].init.as_deref() else {
            panic!("expected template literal");
        };
        let quasi = tpl.quasis.first().expect("one quasi");
        let (lo, hi) = (
            (quasi.span.lo.0 - SOURCE_BASE) as usize,
            (quasi.span.hi.0 - SOURCE_BASE) as usize,
        );
        assert_eq!(&source[lo..hi], "x<b");
    }

    #[test]
    fn invalid_script_reports_diagnostics_without_hiding_later_blocks() {
        let source = "<script>const = ;</script>\n<template><i/></template>\n<style>.a{}</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.descriptor.script_options.is_none());
        assert!(outcome.descriptor.template.is_some());
        assert_eq!(outcome.descriptor.styles.len(), 1);
        let syntax = outcome
            .diagnostics
            .iter()
            .filter(|d| d.context == Some(ParseContext::Script))
            .collect::<Vec<_>>();
        assert!(!syntax.is_empty());
        assert!(
            syntax
                .iter()
                .all(|d| matches!(d.kind, ParseErrorKind::EcmaSyntaxError(_)))
        );
    }

    #[test]
    fn duplicate_blocks_keep_first_and_diagnose() {
        let source = concat!(
            "<template><a/></template><template><b/></template>",
            "<script>let a</script><script>let b</script>",
            "<script setup>let c</script><script setup>let d</script>",
        );
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let template = outcome.descriptor.template.as_ref().expect("template kept");
        let [Node::Element(first)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected one element, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        assert_eq!(first.starting_tag.tag_name, "a");
        let legacy = outcome
            .descriptor
            .script_options
            .as_ref()
            .expect("first legacy");
        assert_eq!(
            slice_of(
                source,
                legacy.content.as_inline().expect("inline script").span
            ),
            "let a"
        );
        let setup = outcome
            .descriptor
            .script_setup
            .as_ref()
            .expect("first setup");
        assert_eq!(slice_of(source, setup.span), "<script setup>let c</script>");

        let kinds = diag_kinds(&outcome);
        assert!(kinds.contains(&ParseErrorKind::DuplicateTemplate));
        assert!(kinds.contains(&ParseErrorKind::DuplicateScriptOptions));
        assert!(kinds.contains(&ParseErrorKind::DuplicateScriptSetup));
    }

    #[test]
    fn malformed_end_tag_slash_closes_diagnosed_and_blocks_continue() {
        let source = "<script>x</script/><style>y</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let slash = outcome
            .diagnostics
            .iter()
            .find(|d| matches!(d.kind, ParseErrorKind::MalformedEndTagSlash))
            .expect("diagnosed `</script/>`");
        // The `/` at byte 17 is reported exactly
        assert_eq!(error_range(slash.span), 17..18);

        // The malformed end tag still closed the block; later blocks parse
        let script = outcome.descriptor.script_options.expect("script parsed");
        assert_eq!(
            error_range(Span::new(script.content_span.hi, script.span.hi)),
            9..19
        );
        assert_eq!(
            script
                .content
                .as_inline()
                .expect("inline script")
                .body
                .len(),
            1
        );
        let style = outcome.descriptor.styles.first().expect("style not hidden");
        assert_eq!(style.content.as_inline().expect("inline style").value, "y");
    }

    #[test]
    fn ignore_empty_drops_empty_blocks_but_keeps_src() {
        let source = "<template><i/></template><style></style><style src=\"x.css\">  </style>";

        let outcome = parse_sfc_recoverable(source, &default_options());
        let styles = &outcome.descriptor.styles;
        assert_eq!(styles.len(), 1, "empty style dropped, src style kept");
        let SfcStyleContent::External(src) = &styles[0].content else {
            panic!("expected external style");
        };
        assert_eq!(src.value, "x.css");
        assert_eq!(slice_of(source, src.span), "x.css");
        assert_eq!(slice_of(source, styles[0].content_span), "  ");

        let all = SfcParseOptions {
            ignore_empty: false,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &all);
        assert_eq!(outcome.descriptor.styles.len(), 2);
    }

    #[test]
    fn opaque_template_lang_keeps_raw_content_and_boundary_close() {
        let source = "<template lang=pug>a</templatex>b</template>\n<style>s{a:>}</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let template = outcome.descriptor.template.expect("template");
        assert_eq!(template.lang, "pug");
        let SfcTemplateContent::Raw(content) = template.content else {
            panic!("expected raw template");
        };
        assert_eq!(content.value, "a</templatex>b");
        assert_eq!(slice_of(source, content.span), "a</templatex>b");
        assert_eq!(slice_of(source, template.content_span), "a</templatex>b");

        // Opaque body did not swallow the following style block
        let style = outcome.descriptor.styles.first().expect("style parsed");
        assert_eq!(
            style.content.as_inline().expect("inline style").value,
            "s{a:>}"
        ); // opaque body kept verbatim
    }

    #[test]
    fn functional_template_and_script_src_conflict_diagnosed() {
        let source = concat!(
            "<template functional><i/></template>",
            "<script src=\"legacy.js\"></script>",
            "<script setup src=\"setup.js\"></script>",
        );
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());

        let kinds = diag_kinds(&outcome);
        assert!(kinds.contains(&ParseErrorKind::TemplateFunctional));
        // Pinned Vue contract: setup `src` is always invalid, and a legacy
        // `src` conflicts with any setup block; both drop the descriptor entry
        assert!(kinds.contains(&ParseErrorKind::InvalidScriptSetupSrc));
        assert!(kinds.contains(&ParseErrorKind::ConflictingScriptSrc));
        assert!(outcome.descriptor.script_options.is_none());
        assert!(outcome.descriptor.script_setup.is_none());
        for (kind, block) in [
            (
                ParseErrorKind::InvalidScriptSetupSrc,
                "<script setup src=\"setup.js\"></script>",
            ),
            (
                ParseErrorKind::ConflictingScriptSrc,
                "<script src=\"legacy.js\"></script>",
            ),
        ] {
            let diagnostic = outcome
                .diagnostics
                .iter()
                .find(|d| d.kind == kind)
                .expect("script src diagnostic");
            assert_eq!(slice_of(source, diagnostic.span), block);
        }

        // Legacy `src` conflicts with any setup, in both orders
        for src in [
            "<script src=\"a.js\"></script><script setup>let x</script>",
            "<script setup>let x</script><script src=\"a.js\"></script>",
        ] {
            let outcome = parse_sfc_recoverable(src, &default_options());
            assert!(
                diag_kinds(&outcome).contains(&ParseErrorKind::ConflictingScriptSrc),
                "{src}"
            );
            assert!(outcome.descriptor.script_options.is_none());
        }

        // Legacy `src` alone stays valid
        let source = "<script src=\"a.js\"></script>";
        let parsed = parse_sfc(source).expect("external script is valid");
        let script = parsed.descriptor.script_options.expect("script retained");
        let SfcScriptContent::External(src) = script.content else {
            panic!("expected external script");
        };
        assert_eq!(src.value, "a.js");
        assert_eq!(slice_of(source, src.span), "a.js");
    }

    #[test]
    fn duplicate_header_attribute_diagnosed() {
        let source = "<script setup setup>let x</script>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let dup = outcome
            .diagnostics
            .iter()
            .find(|d| matches!(d.kind, ParseErrorKind::DuplicateAttribute))
            .expect("duplicate `setup` diagnosed");
        assert_eq!(error_range(dup.span), 14..19);
        // Still recognized as setup exactly once
        assert!(outcome.descriptor.script_setup.is_some());
    }

    #[test]
    fn unsupported_script_lang_diagnosed_slot_stays_free() {
        let source = "<script lang=coffee>x</script><script>let ok</script>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let kinds = diag_kinds(&outcome);
        assert!(kinds.contains(&ParseErrorKind::UnsupportedLang));
        // The bad block did not occupy the legacy slot
        assert_eq!(
            outcome
                .descriptor
                .script_options
                .expect("valid script won")
                .content
                .as_inline()
                .expect("inline script")
                .body
                .len(),
            1
        );
    }

    // Fervid extra: invalid SFC combinations must not disappear behind empty filtering
    #[test]
    fn review_script_src_semantics_in_both_orders() {
        for source in [
            "<script src='a.js'></script><script setup>let x</script>",
            "<script setup>let x</script><script src='a.js'></script>",
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            assert!(
                diag_kinds(&outcome).contains(&ParseErrorKind::ConflictingScriptSrc),
                "missing conflict: {source}"
            );
        }
        let outcome = parse_sfc_recoverable("<script setup src='a.js'/>", &default_options());
        assert!(!outcome.diagnostics.is_empty(), "setup src always invalid");
    }

    #[test]
    fn setup_src_invalid_even_alone_empty_or_self_closing() {
        for source in [
            "<script setup src='a.js'/>",
            "<script setup src='a.js'></script>",
            "<script setup src='a.js'>let x</script>",
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            let diagnostic = outcome
                .diagnostics
                .iter()
                .find(|d| d.kind == ParseErrorKind::InvalidScriptSetupSrc)
                .expect("setup src must be diagnosed");
            assert_eq!(slice_of(source, diagnostic.span), source);
            assert!(
                outcome.descriptor.script_setup.is_none(),
                "dropped from descriptor: {source}"
            );
        }
        // The public result must not report success when diagnostics exist
        let failure = parse_sfc("<script setup src='a.js'></script>").expect_err("must fail");
        let error = failure
            .diagnostics
            .first()
            .expect("invalid setup source diagnostic");
        assert_eq!(error.kind, ParseErrorKind::InvalidScriptSetupSrc);
    }

    #[test]
    fn empty_module_span_is_content_range_not_whole_block() {
        let source = "<script></script>";
        let all = SfcParseOptions {
            ignore_empty: false,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &all);
        let legacy = outcome.descriptor.script_options.expect("empty kept");
        assert_eq!(error_range(legacy.content_span), 8..8);
        assert_eq!(
            legacy.content.as_inline().expect("inline script").span.lo,
            legacy.content.as_inline().expect("inline script").span.hi
        );
        assert_eq!(
            legacy.content.as_inline().expect("inline script").span.lo.0,
            SOURCE_BASE + 8
        );
    }

    #[test]
    fn external_template_retains_specifier_and_skips_inline_parsing() {
        let source = r#"<template src="./x&amp;y.html">{{ invalid( }}</template>"#;
        let parsed = parse_sfc(source).expect("external template is valid");
        let template = parsed.descriptor.template.expect("template retained");
        let SfcTemplateContent::External(src) = template.content else {
            panic!("expected external template");
        };
        assert_eq!(src.value, "./x&y.html");
        assert_eq!(slice_of(source, src.span), "./x&amp;y.html");
        assert_eq!(slice_of(source, template.content_span), "{{ invalid( }}");
    }

    #[test]
    fn empty_template_lang_is_html_and_self_closing_template_occupies_slot() {
        let source = "<template lang=\"\"><i/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty());
        let template = outcome.descriptor.template.as_ref().expect("template");
        assert_eq!(template.lang, "");
        assert_eq!(
            template.content.as_inline().expect("inline template").len(),
            1,
            "empty lang parses as HTML"
        );

        let source = "<template/><template><a/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        // The self-closing template took the slot; the real one is a duplicate
        assert!(diag_kinds(&outcome).contains(&ParseErrorKind::DuplicateTemplate));
        let template = outcome.descriptor.template.expect("first template kept");
        assert_eq!(error_range(template.content_span), 11..11);
        assert!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .is_empty()
        );
        assert!(parse_sfc("<template/>").is_ok());
    }

    #[test]
    fn stray_root_text_scanned_in_runs_and_diagnosed() {
        // A multi-byte run is never split: the range is one whole run
        let source = "\u{e9}<template><i/></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let stray = outcome
            .diagnostics
            .iter()
            .find(|d| matches!(d.kind, ParseErrorKind::StrayRootText))
            .expect("meaningful stray text diagnosed");
        assert_eq!(error_range(stray.span), 0..2);
        assert_eq!(slice_of(source, stray.span), "\u{e9}");

        // Whitespace between blocks is not meaningful text
        let source = "<template><i/></template>  \n  <style>s</style>";
        assert!(diag_kinds(&parse_sfc_recoverable(source, &default_options())).is_empty());
    }

    #[test]
    fn swc_script_comments_retained() {
        let source = "<script>/* lead */ let x /* trail */</script>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let stored = outcome.script_comments.first().expect("comments retained");
        assert!(!stored.is_setup);
        assert_eq!(
            local_slice(source, &stored.content),
            "/* lead */ let x /* trail */"
        );
        // Comments keep their original absolute positions
        let (leading, trailing) = stored.comments.clone().take_all();
        let mut texts = Vec::new();
        for map in [leading, trailing] {
            for list in map.borrow().values() {
                texts.extend(list.iter().map(|c| c.text.trim().to_string()));
            }
        }
        // Block comment text keeps inner spacing; trimmed to the payload
        assert_eq!(texts, vec!["lead".to_string(), "trail".to_string()]);
    }

    #[test]
    fn parse_sfc_keeps_v_for_and_bind_on_the_same_element() {
        let source = r#"<template><li v-for="item in items" :key="item.id"></li></template>"#;
        let parsed = parse_sfc(source).expect("valid loop");
        let template = parsed.descriptor.template.expect("template");
        let [Node::Element(li)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected one list item");
        };
        let directive = li
            .starting_tag
            .directives
            .as_deref()
            .and_then(|directives| directives.v_for.as_ref())
            .expect("v-for on the list item");
        assert_eq!(
            directive
                .parse_result
                .source
                .as_ident()
                .expect("source")
                .sym,
            "items"
        );
        assert!(matches!(
            li.starting_tag.attributes.as_slice(),
            [AttributeOrBinding::VBind(_)]
        ));
    }

    #[test]
    fn parse_sfc_keeps_sibling_after_invalid_v_for() {
        let source = r#"<template><li v-for="item"></li><p/></template>"#;
        let failure = parse_sfc(source).expect_err("missing v-for delimiter");
        assert!(failure.stopped_by.is_none());
        assert!(matches!(
            failure.diagnostics.as_slice(),
            [ParseError {
                kind: ParseErrorKind::VForExpectedDelimiter,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                ..
            }]
        ));
        let template = failure
            .partial
            .descriptor
            .template
            .expect("partial template");
        let [Node::Element(li), Node::Element(p)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected the list item and its sibling");
        };
        assert_eq!(p.starting_tag.tag_name, "p");
        assert!(
            li.starting_tag
                .directives
                .as_deref()
                .is_none_or(|directives| directives.v_for.is_none())
        );
    }

    #[test]
    fn parsed_sfc_preserves_comments_and_completed_blocks_on_hard_error() {
        let source = concat!(
            "<!-- root -->",
            "<script>/* script */ let x = 1</script>",
            "<template>{{ /* interpolation */ x }}</template>",
            "<template/>",
            "<style lang=\"unfinished",
        );
        let failure = parse_sfc(source).expect_err("unterminated style opener");
        assert_eq!(
            failure.stopped_by.unwrap().kind,
            ParseErrorKind::UnexpectedEof
        );
        assert_eq!(failure.diagnostics.len(), 1);
        assert_eq!(
            failure.diagnostics[0].kind,
            ParseErrorKind::DuplicateTemplate
        );
        assert_eq!(slice_of(source, failure.diagnostics[0].span), "<template/>");
        let parsed = failure.partial;
        assert!(parsed.descriptor.script_options.is_some());
        assert!(parsed.descriptor.template.is_some());
        assert!(parsed.descriptor.styles.is_empty());
        assert_eq!(parsed.comments.len(), 1);
        assert_eq!(parsed.script_comments.len(), 1);
        assert_eq!(parsed.interpolation_comments.len(), 1);
    }

    #[test]
    fn decoding_integrates_regular_attributes_text_and_rcdata_only() {
        let source = concat!(
            "<template>",
            "<p>x &amp;&amp; y</p>",
            "<img alt=\"&lt;tag&gt;\" :ok=\"a &amp;&amp; b\" data=\"&amp=x\">",
            "<textarea>&amp;x &copy;</textarea>",
            "<script>&amp;</script>",
            "</template>",
        );
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        let template = descriptor.template.expect("template");
        let [
            Node::Element(p),
            Node::Element(img),
            Node::Element(textarea),
            Node::Element(script),
        ] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected four roots, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };

        // Ordinary text decodes; the span still slices to the original bytes
        let [Node::Text(text, span)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        assert_eq!(text, "x && y");
        assert_eq!(slice_of(source, *span), "x &amp;&amp; y");

        // Regular attributes decode once; the legacy attribute ambiguity
        // keeps `&amp=x` literal. Values changed, whole-attribute spans did not.
        // `:ok` is now a typed binding (slice: `attributes`): its value
        // decodes to a real `&&` and the remapped inner spans still
        // slice to the original bytes.
        use swc_core::common::Spanned;
        use swc_core::ecma::ast::{BinaryOp, Expr};
        let attrs = &img.starting_tag.attributes;
        assert_eq!(attrs.len(), 3);
        let [
            AttributeOrBinding::RegularAttribute {
                value: alt,
                span: alt_span,
                ..
            },
            AttributeOrBinding::VBind(bind),
            AttributeOrBinding::RegularAttribute {
                value: data,
                span: data_span,
                ..
            },
        ] = attrs.as_slice()
        else {
            panic!("expected regular + v-bind + regular, got {attrs:?}");
        };
        assert_eq!(alt.as_deref(), Some("<tag>"));
        assert_eq!(slice_of(source, *alt_span), "alt=\"&lt;tag&gt;\"");
        assert_eq!(data.as_deref(), Some("&amp=x"));
        assert_eq!(slice_of(source, *data_span), "data=\"&amp=x\"");
        assert!(
            bind.argument.as_ref().is_some_and(|arg| matches!(
                arg,
                fervid_core::StrOrExpr::Str(s) if s.value == "ok"
            )),
            "{:?}",
            bind.argument
        );
        let Expr::Bin(bin) = bind.value.as_ref() else {
            panic!("expected a decoded binary expression: {:?}", bind.value);
        };
        assert!(matches!(bin.op, BinaryOp::LogicalAnd));
        assert_eq!(slice_of(source, bin.span), "a &amp;&amp; b");
        assert_eq!(slice_of(source, bin.left.span()), "a");
        assert_eq!(slice_of(source, bin.right.span()), "b");
        assert_eq!(slice_of(source, bind.span), ":ok=\"a &amp;&amp; b\"");

        // RCDATA content decodes; RAWTEXT stays verbatim bytes
        let [Node::Text(raw, span)] = textarea.children.as_slice() else {
            panic!("{:?}", textarea.children);
        };
        assert_eq!(raw, "&x \u{00A9}");
        assert_eq!(slice_of(source, *span), "&amp;x &copy;");
        let [Node::Text(raw, _)] = script.children.as_slice() else {
            panic!("{:?}", script.children);
        };
        assert_eq!(raw, "&amp;");
    }

    #[test]
    fn decoded_entities_never_manufacture_interpolation() {
        // `&#123;&#123; x }}` is ONE text node whose decoded value looks
        // like interpolation; no split happens before the later scanner.
        let source = "<template><p>&#123;&#123; x }}</p></template>";
        let descriptor = parse_sfc(source).expect("valid SFC").descriptor;
        let template = descriptor.template.expect("template");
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
        let [Node::Text(text, span)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        assert_eq!(text, "{{ x }}");
        assert_eq!(slice_of(source, *span), "&#123;&#123; x }}");
    }

    #[test]
    fn root_block_lang_metadata_decoded_consistently() {
        // `&#116;s` decodes to the real `ts`: no unsupported-lang
        // diagnostic, and the stored `lang` is the decoded spelling.
        let source = "<script lang=\"&#116;s\">let x: number = 1</script>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let legacy = outcome.descriptor.script_options.expect("decoded ts");
        assert!(matches!(legacy.lang, SfcScriptLang::Typescript));

        // Template `lang` decision and stored metadata use the decoded
        // value: `&amp;html` is `&html`, not `html`, so the body is opaque.
        let source = "<template lang=\"&amp;html\">x</template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let template = outcome.descriptor.template.expect("template");
        assert_eq!(template.lang, "&html");
        assert!(
            matches!(template.content, SfcTemplateContent::Raw(content) if content.value == "x"),
            "decoded `&html` stays opaque"
        );

        // Style `lang` decodes the same way
        let source = "<style lang=\"c&#115;s\">.a{}</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let style = outcome.descriptor.styles.first().expect("style");
        assert_eq!(style.lang, "css");
    }

    #[test]
    fn static_newline_policy_is_scoped_and_configurable() {
        // Default: attribute values and ordinary text fold CR/CRLF to LF;
        // an entity-produced CR survives. Raw bodies keep physical bytes.
        let source =
            "<template><div a=\"x\r\ny\">\r\np&#13;q</div>\n<script>r\r\ns</script></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div), Node::Element(script)] = template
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
        let AttributeOrBinding::RegularAttribute { value, .. } = &div.starting_tag.attributes[0]
        else {
            unreachable!()
        };
        assert_eq!(value.as_deref(), Some("x\ny"));
        let [Node::Text(text, span)] = div.children.as_slice() else {
            panic!("{:?}", div.children);
        };
        assert_eq!(text, "\np\u{000D}q");
        // The text span still covers the raw source range
        assert_eq!(slice_of(source, *span), "\r\np&#13;q");
        // Raw script body: untouched physical CRLF
        let [Node::Text(raw, _)] = script.children.as_slice() else {
            panic!("{:?}", script.children);
        };
        assert_eq!(raw, "r\r\ns");

        // Opt-out: physical newlines are preserved in static values
        let options = SfcParseOptions {
            normalize_static_newlines: false,
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div), _] = template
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
        let AttributeOrBinding::RegularAttribute { value, .. } = &div.starting_tag.attributes[0]
        else {
            unreachable!()
        };
        assert_eq!(value.as_deref(), Some("x\r\ny"));
        let [Node::Text(text, _)] = div.children.as_slice() else {
            panic!("{:?}", div.children);
        };
        assert_eq!(text, "\r\np\u{000D}q");
    }

    #[test]
    fn interpolation_a_less_than_b_is_one_typed_node() {
        // Raw delimiter scan happens before markup/text decoding: the `<`
        // is JS content, so `{{ a<b }}` never breaks the markup.
        let source = "<template><p>{{ a<b }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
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
            panic!("one interpolation expected, got {:?}", p.children);
        };
        use swc_core::ecma::ast::{BinaryOp, Expr};
        assert!(
            matches!(&*interpolation.value, Expr::Bin(bin) if bin.op == BinaryOp::Lt),
            "{:?}",
            interpolation.value
        );
        // Existing meaning: the raw inner content between the delimiters
        assert_eq!(slice_of(source, interpolation.span), " a<b ");
        let src = interpolation.spans.expect("located syntax");
        assert_eq!(slice_of(source, src.outer), "{{ a<b }}");
        assert_eq!(slice_of(source, src.raw), " a<b ");
        assert_eq!(slice_of(source, src.trimmed), "a<b");
    }

    #[test]
    fn encoded_braces_never_synthesize_interpolation() {
        // Text: `&#123;&#123; x }}` decodes into interpolation-looking
        // content but stays one Text node.
        let source =
            "<template><p>&#123;&#123; x }}</p><textarea>&#123;&#123;}}</textarea></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(p), Node::Element(textarea)] = template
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
        let [Node::Text(text, _)] = p.children.as_slice() else {
            panic!("{:?}", p.children);
        };
        assert_eq!(text, "{{ x }}");
        let [Node::Text(raw, _)] = textarea.children.as_slice() else {
            panic!("{:?}", textarea.children);
        };
        assert_eq!(raw, "{{}}");
    }

    #[test]
    fn recovered_expressions_stay_in_descriptor_but_strict_parse_rejects_them() {
        let source = r#"<template><div :binding="/foo/gg" @click="/bar/ii" :[a??b&&c]="value">{{ /qux/ss }}</div></template>"#;
        let outcome = parse_sfc_recoverable(source, &default_options());

        assert!(outcome.hard_error.is_none());
        assert_eq!(outcome.diagnostics.len(), 4, "{:?}", outcome.diagnostics);
        assert!(
            outcome
                .diagnostics
                .iter()
                .all(|diag| matches!(diag.kind, ParseErrorKind::EcmaSyntaxError(_)))
        );

        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(element)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected div");
        };
        let [
            AttributeOrBinding::VBind(_),
            AttributeOrBinding::VOn(handler),
            AttributeOrBinding::VBind(dynamic),
        ] = element.starting_tag.attributes.as_slice()
        else {
            panic!("expected all three recovered directives");
        };
        assert!(handler.handler.is_some());
        assert!(matches!(
            dynamic.argument,
            Some(fervid_core::StrOrExpr::Expr(_))
        ));
        assert!(matches!(
            element.children.as_slice(),
            [Node::Interpolation(_)]
        ));

        let failure = parse_sfc(source).expect_err("recovered syntax errors");
        assert!(failure.stopped_by.is_none());
        assert!(matches!(
            failure.diagnostics.first().map(|error| &error.kind),
            Some(ParseErrorKind::EcmaSyntaxError(_))
        ));
    }

    #[test]
    fn v_pre_and_custom_delimiters_control_interpolation() {
        // `v-pre` disables detection including descendants
        let source = "<template><div v-pre>{{ x }}</div></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(div)] = template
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
        let [Node::Text(text, _)] = div.children.as_slice() else {
            panic!("v-pre body stays one text node, got {:?}", div.children);
        };
        assert_eq!(text, "{{ x }}");

        // `v-pre` also suppresses RCDATA interpolation
        let source = "<template><textarea v-pre>{{ x }}</textarea></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(textarea)] = template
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
        let [Node::Text(text, _)] = textarea.children.as_slice() else {
            panic!(
                "v-pre RCDATA stays one text node, got {:?}",
                textarea.children
            );
        };
        assert_eq!(text, "{{ x }}");

        // Custom delimiters: `[[ ]]` interpolates, `{{ }}` is literal text
        let source = "<template><p>[[ x ]] {{y}}</p></template>";
        let options = SfcParseOptions {
            interpolation_delimiters: (fervid_atom!("[["), fervid_atom!("]]")),
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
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
        let [Node::Interpolation(interpolation), Node::Text(text, _)] = p.children.as_slice()
        else {
            panic!("{:?}", p.children);
        };
        assert_eq!(slice_of(source, interpolation.span), " x ");
        assert_eq!(text, " {{y}}");
    }

    #[test]
    fn rcdata_with_an_empty_delimiter_stays_text() {
        let source = "<template><textarea>{{ value }} &amp;</textarea></template>";
        for (open, close) in [("", "}}"), ("{{", "")] {
            let options = SfcParseOptions {
                interpolation_delimiters: (open.into(), close.into()),
                ..default_options()
            };
            let outcome = parse_sfc_recoverable(source, &options);
            assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
            assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
            let template = outcome.descriptor.template.expect("template");
            let [Node::Element(textarea)] = template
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
            assert!(matches!(
                textarea.children.as_slice(),
                [Node::Text(text, _)] if text == "{{ value }} &"
            ));
        }
    }

    #[test]
    fn rcdata_interpolation_is_bounded_by_raw_close_tag() {
        let source = "<template><textarea>x {{ y }} &amp;</textarea></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(textarea)] = template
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
        // Segments keep whitespace and entities decode; the interpolation
        // sits between them.
        let [
            Node::Text(head, _),
            Node::Interpolation(interpolation),
            Node::Text(tail, _),
        ] = textarea.children.as_slice()
        else {
            panic!("{:?}", textarea.children);
        };
        assert_eq!(head, "x ");
        assert_eq!(slice_of(source, interpolation.span), " y ");
        assert_eq!(tail, " &");

        // A close-tag-looking string inside an expression does not extend
        // the element: the raw matching close ends the content first, and
        // the unterminated interpolation stays plain text
        let source = "<template><textarea>{{ \"</textarea>\" }}</textarea>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none());
        let template = outcome.descriptor.template.expect("template");
        let Node::Element(textarea) = &template.content.as_inline().expect("inline template")[0]
        else {
            panic!(
                "{:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        let [Node::Text(content, _)] = textarea.children.as_slice() else {
            panic!(
                "no interpolation inside raw-bounded content: {:?}",
                textarea.children
            );
        };
        assert_eq!(content, "{{ \"");
        // The rest lands after the close tag; a stray close may diagnose
        let tail: String = template.content.as_inline().expect("inline template")[1..]
            .iter()
            .filter_map(|n| match n {
                Node::Text(t, _) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert!(tail.starts_with('\"'), "rest after the close: {tail:?}");

        // A custom opener must fit entirely inside the RCDATA body
        let source = "<template><textarea>x</textarea></template>";
        let options = SfcParseOptions {
            interpolation_delimiters: ("x<".into(), "}}".into()),
            ..default_options()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(textarea)] = template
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
        assert!(matches!(textarea.children.as_slice(), [Node::Text(text, _)] if text == "x"));

        // Raw script/style/strict-raw bodies never interpolate
        let source = "<template><script>{{ x }}</script><style>{{ y }}</style><iframe>{{ z }}</iframe></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);
        let template = outcome.descriptor.template.expect("template");
        for (index, want) in ["{{ x }}", "{{ y }}", "{{ z }}"].into_iter().enumerate() {
            let Node::Element(el) = &template.content.as_inline().expect("inline template")[index]
            else {
                panic!(
                    "{:?}",
                    template.content.as_inline().expect("inline template")
                );
            };
            let [Node::Text(raw, _)] = el.children.as_slice() else {
                panic!("raw bodies stay one verbatim text, got {:?}", el.children);
            };
            assert_eq!(raw, want);
        }
    }

    #[test]
    fn expression_syntax_option_selects_ts_or_es() {
        // TS annotations parse by default (current parser behavior) and
        // fail under the ES option: a rejected prefix is diagnosed.
        let source = "<template><p>{{ a as number }}</p></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(diag_kinds(&outcome).is_empty(), "{:?}", outcome.diagnostics);

        let options = SfcParseOptions {
            expression_syntax: Syntax::Es(EsSyntax::default()),
            ..Default::default()
        };
        let outcome = parse_sfc_recoverable(source, &options);
        assert!(
            outcome
                .diagnostics
                .iter()
                .any(|d| d.context == Some(ParseContext::Interpolation)),
            "ES mode must reject the TS annotation"
        );
    }

    #[test]
    fn unterminated_interpolation_diagnoses_and_recovers() {
        // `{{` with NO closing delimiter anywhere in the remaining raw
        // source (Vue first-match contract): diagnosed at the next `<`,
        // the opener stays verbatim text, and the style block below the
        // root close is parsed normally. A later `}}` would be consumed
        // as the closer instead, exactly like Vue scanning its body.
        let source = "<template><p>{{ x</p></template><style>.a{color:{red{blue}</style>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        let diag = outcome
            .diagnostics
            .iter()
            .find(|d| d.kind == ParseErrorKind::MissingInterpolationEnd)
            .expect("missing end diagnosed");
        assert_eq!(
            slice_of(source, diag.inner_span.expect("raw interpolation body")),
            " x"
        );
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
        let [Node::Text(text, _)] = p.children.as_slice() else {
            panic!("opener kept as text: {:?}", p.children);
        };
        assert_eq!(text, "{{ x");
        // The style block survived: the close search stopped at `</p`
        let style = outcome
            .descriptor
            .styles
            .first()
            .expect("style not swallowed");
        assert!(
            style
                .content
                .as_inline()
                .expect("inline style")
                .value
                .contains("red{blue"),
            "{:?}",
            style.content
        );

        // RCDATA: the raw close tag bounds the interpolation and the
        // unterminated opener inside it also diagnoses
        let source = "<template><textarea>{{ x</textarea></template>";
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(
            outcome
                .diagnostics
                .iter()
                .any(|d| d.kind == ParseErrorKind::MissingInterpolationEnd),
            "{:?}",
            outcome.diagnostics
        );
        let template = outcome.descriptor.template.expect("template");
        let [Node::Element(textarea)] = template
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
        let [Node::Text(text, _)] = textarea.children.as_slice() else {
            panic!("{:?}", textarea.children);
        };
        assert_eq!(text, "{{ x");
    }

    const SHOULD_EXIST: &str = "Should exist";

    #[test]
    fn it_works() {
        let document = include_str!("../../fervid/benches/fixtures/input.vue");
        assert!(parse(document).template.is_some());
    }

    // Tests below are adapted from
    // https://github.com/vuejs/core/blob/a41c5f1f4367a9f41bcdb8c4e02f54b2378e577d/packages/compiler-sfc/__tests__/parse.spec.ts

    #[test]
    fn style_block() {
        let (mut src, _) = padding();
        src.push_str(
            r"<style>
.css {
color: red;
}
</style>

<style module>
.css-module {
color: red;
}
</style>

<style scoped>
.css-scoped {
color: red;
}
</style>

<style scoped>
.css-scoped-nested {
color: red;
.dummy {
color: green;
}
font-weight: bold;
}
</style>",
        );

        let (descriptor, errors) = parse_with_errors(&src);
        assert!(matches!(
            errors.as_slice(),
            [ParseError {
                kind: ParseErrorKind::MissingTemplateOrScript,
                ..
            }]
        ));
        let styles = descriptor.styles;
        assert_eq!(4, styles.len());
        assert!(styles[0].lang == "css" && !styles[0].is_scoped && !styles[0].is_module);
        assert!(styles[1].lang == "css" && !styles[1].is_scoped && styles[1].is_module);
        assert!(styles[2].lang == "css" && styles[2].is_scoped && !styles[2].is_module);
        assert!(styles[3].lang == "css" && styles[3].is_scoped && !styles[3].is_module);
    }

    #[test]
    fn script_block() {
        let (mut src, _) = padding();
        // The original example is a syntax error
        // <script>\nconsole.log(1)\n }\n</script>\n
        src.push_str("<script>\nconsole.log(1)\n \n</script>\n");

        let script = parse(&src).script_options.expect(SHOULD_EXIST);
        assert!(matches!(script.lang, SfcScriptLang::Es));
    }

    #[test]
    fn template_block_with_lang_and_indent() {
        let (mut src, _) = padding();
        src.push_str(
            r#"<template lang="pug">
  h1 foo
    div bar
    span baz
</template>\n"#,
        );

        let (descriptor, errors) = parse_with_errors(&src);
        // The raw fixture ends in a literal `\n` outside the block
        let [error] = errors.as_slice() else {
            panic!("expected a diagnostic for the trailing text");
        };
        assert_eq!(error.kind, ParseErrorKind::StrayRootText);
        assert_eq!(slice_of(&src, error.span), r"\n");
        let template = descriptor.template.expect(SHOULD_EXIST);
        assert!(template.lang == "pug");
    }

    #[test]
    fn custom_block() {
        let (mut src, _) = padding();
        src.push_str(r#"<i18n>\n{\n  "greeting": "hello"\n}\n</i18n>\n"#);

        let (descriptor, errors) = parse_with_errors(&src);
        // The raw fixture ends in a literal `\n` outside the block
        let [stray_text, missing_block] = errors.as_slice() else {
            panic!("expected trailing text and missing block diagnostics: {errors:?}");
        };
        assert_eq!(stray_text.kind, ParseErrorKind::StrayRootText);
        assert_eq!(slice_of(&src, stray_text.span), r"\n");
        assert_eq!(missing_block.kind, ParseErrorKind::MissingTemplateOrScript);
        let custom_blocks = descriptor.custom_blocks;
        assert_eq!(1, custom_blocks.len());
        assert!(custom_blocks[0].starting_tag.tag_name == "i18n");
        assert!(!custom_blocks[0].content.value.is_empty());
    }

    #[test]
    fn pad_content() {
        let descriptor = parse(
            r#"
<template>
<div></div>
</template>
<script>
export default {}
</script>
<style>
h1 { color: red }
</style>
<i18n>
{ "greeting": "hello" }
</i18n>
        "#,
        );

        let template = descriptor.template.expect(SHOULD_EXIST);
        // Template boundary whitespace is dropped
        assert!(matches!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice(),
            [Node::Element(_)]
        ));

        let script = descriptor.script_options.expect(SHOULD_EXIST);
        assert_eq!(
            1,
            script
                .content
                .as_inline()
                .expect("inline script")
                .body
                .len()
        );
        assert!(matches!(
            script.content.as_inline().expect("inline script").body[0],
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(_))
        ));

        let styles = descriptor.styles;
        assert_eq!(1, styles.len());
        let style = &styles[0];
        assert!(style.content.as_inline().expect("inline style").value == "\nh1 { color: red }\n");

        let custom_blocks = descriptor.custom_blocks;
        assert_eq!(1, custom_blocks.len());
        let custom_block = &custom_blocks[0];
        dbg!(&custom_block.content.value);
        assert!(custom_block.content.value == "\n{ \"greeting\": \"hello\" }\n");

        // `pad: true` is not supported
    }

    #[test]
    fn should_parse_correct_range_for_root_level_self_closing_tag() {
        let content = "\n  <div/>\n";
        let template = parse(&format!("<template>{content}</template>"))
            .template
            .expect(SHOULD_EXIST);

        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("Expected element");
        };
        assert_eq!(14, div.span.lo.0);
        assert_eq!(14 + content.trim().len() as u32, div.span.hi.0);
    }

    #[test]
    fn should_parse_correct_range_for_blocks_with_no_content_self_closing() {
        let template = parse("<template/>").template.expect(SHOULD_EXIST);
        assert!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .is_empty()
        );
        assert_eq!(1, template.span.lo.0);
        assert_eq!(12, template.span.hi.0);
    }

    #[test]
    fn should_parse_correct_range_for_blocks_with_no_content_explicit() {
        let template = parse("<template></template>").template.expect(SHOULD_EXIST);
        assert!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .is_empty()
        );
        assert_eq!(1, template.span.lo.0);
        assert_eq!(22, template.span.hi.0);
    }

    #[test]
    fn should_ignore_other_nodes_with_no_content() {
        for source in [
            "<script/>",
            "<script> \n\t  </script>",
            "<style/>",
            "<style> \n\t </style>",
            "<custom/>",
            "<custom> \n\t </custom>",
        ] {
            let outcome = parse_sfc_recoverable(source, &default_options());
            assert!(outcome.hard_error.is_none());
            assert_eq!(
                diag_kinds(&outcome),
                [ParseErrorKind::MissingTemplateOrScript]
            );
            assert!(outcome.descriptor.script_options.is_none());
            assert!(outcome.descriptor.styles.is_empty());
            assert!(outcome.descriptor.custom_blocks.is_empty());
        }
    }

    #[test]
    fn handle_empty_nodes_with_src_attribute() {
        let script = parse(r#"<script src="com"/>"#)
            .script_options
            .expect(SHOULD_EXIST);
        assert!(script.content.is_external());
    }

    #[test]
    fn should_not_expose_ast_on_template_node_if_has_src_import() {
        let template = parse(r#"<template src="./foo.html"/>"#)
            .template
            .expect(SHOULD_EXIST);
        assert!(template.content.is_external());
    }

    #[test]
    fn ignore_empty_false() {
        let options = SfcParseOptions {
            ignore_empty: false,
            ..default_options()
        };
        let descriptor =
            parse_sfc_with_options("<script></script>\n<script setup>\n</script>", &options)
                .expect("empty scripts allowed")
                .descriptor;

        let script_legacy = descriptor.script_options.expect(SHOULD_EXIST);
        assert_eq!(1, script_legacy.span.lo.0);
        assert_eq!(18, script_legacy.span.hi.0);

        let script_setup = descriptor.script_setup.expect(SHOULD_EXIST);
        assert_eq!(19, script_setup.span.lo.0);
        assert_eq!(43, script_setup.span.hi.0);
    }

    #[test]
    fn nested_templates() {
        let template = parse(
            r#"<template>
                <template v-if="ok">ok</template>
                <div><div></div></div>
            </template>"#,
        )
        .template
        .expect(SHOULD_EXIST);

        // Drop boundary whitespace and the newline between elements
        assert!(matches!(
            template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice(),
            [Node::Element(_), Node::Element(_)]
        ));
    }

    #[test]
    fn treat_empty_lang_attribute_as_the_html() {
        let template =
            parse(r#"<template lang=""><div><template v-if="ok">ok</template></div></template>"#)
                .template
                .expect(SHOULD_EXIST);
        // Keep the explicit empty attribute value and parse the body as HTML
        assert_eq!(template.lang, "");
        assert_eq!(
            1,
            template.content.as_inline().expect("inline template").len()
        );
    }

    #[test]
    fn template_with_preprocessor_lang_should_be_treated_as_plain_text() {
        let content = r#"p(v-if="1 < 2") test <div/>"#;
        let source = format!("<template lang=\"pug\">{content}</template>");

        let (descriptor, errors) = parse_with_errors(&source);
        assert!(errors.is_empty());

        let template = descriptor.template.expect(SHOULD_EXIST);
        assert!(matches!(
            template.content,
            fervid_core::SfcTemplateContent::Raw(raw) if raw.value == content
        ));
    }

    #[test]
    fn div_lang_should_not_be_treated_as_plain_text() {
        let (_, errors) = parse_with_errors(
            r#"<template lang="pug">
        <div lang="">
          <div></div>
        </div>
      </template>"#,
        );

        assert!(errors.is_empty());
    }

    #[test]
    fn slotted_detection() {
        macro_rules! assert_slotted {
            ($content: literal, $expected: literal) => {{
                let descriptor = parse($content);
                assert_eq!(descriptor.slotted, $expected);
            }};
        }

        assert_slotted!("<template>hi</template>", false);
        assert_slotted!(
            "<template>hi</template><style>h1{color:red;}</style>",
            false
        );
        assert_slotted!(
            "<template>hi</template><style scoped>:slotted(h1){color:red;}</style>",
            true
        );
        assert_slotted!(
            "<template>hi</template><style scoped>::v-slotted(h1){color:red;}</style>",
            true
        );
        assert_slotted!(
            "<template>hi</template><style>:slotted(h1){color:red;}</style>",
            false
        );
        assert_slotted!(
            "<template>hi</template><style>::v-slotted(h1){color:red;}</style>",
            false
        );
        assert_slotted!(
            "<template>hi</template><style scoped>:v-slotted(h1){color:red;}</style>",
            false
        );
        assert_slotted!(
            "<template>hi</template><style scoped>:v-slotted(h1){color:red;}::v-slotted(h1){color:blue;}</style><style scoped>h1{color:red;}</style>",
            true
        );
    }

    #[test]
    fn error_tolerance() {
        let (_, errors) = parse_with_errors("<template>");
        assert_eq!(1, errors.len());
    }

    #[test]
    fn should_parse_as_dom_by_default() {
        let (_, errors) = parse_with_errors("<template><input></template>");
        assert!(errors.is_empty());
    }

    #[test]
    fn treat_custom_blocks_as_raw_text() {
        let (descriptor, errors) =
            parse_with_errors("<template><input></template><foo> <-& </foo>");
        assert!(errors.is_empty());
        assert_eq!(1, descriptor.custom_blocks.len());
        assert!(descriptor.custom_blocks[0].content.value == " <-& ");
    }

    #[test]
    fn should_only_allow_single_template_element() {
        let (_, errors) =
            parse_with_errors("<template><div/></template><template><div/></template>");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.kind, ParseErrorKind::DuplicateTemplate))
        );
    }

    #[test]
    fn should_only_allow_single_script_element() {
        let (_, errors) =
            parse_with_errors("<script>console.log(1)</script><script>console.log(1)</script>");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.kind, ParseErrorKind::DuplicateScriptOptions))
        );
    }

    #[test]
    fn should_only_allow_single_script_setup_element() {
        let (_, errors) = parse_with_errors(
            "<script setup>console.log(1)</script><script setup>console.log(1)</script>",
        );
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.kind, ParseErrorKind::DuplicateScriptSetup))
        );
    }

    #[test]
    fn should_not_warn_script_script_setup() {
        let (_, errors) = parse_with_errors(
            "<script setup>console.log(1)</script><script>console.log(1)</script>",
        );
        assert!(errors.is_empty());
    }

    #[test]
    fn should_throw_error_if_no_template_or_script_is_present() {
        let source = "import { ref } from 'vue'";
        let failure = parse_sfc(source).expect_err("expected a missing block diagnostic");
        assert!(failure.stopped_by.is_none());
        let diagnostic = failure
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.kind == ParseErrorKind::MissingTemplateOrScript)
            .expect("missing template or script");
        assert_eq!(error_range(diagnostic.span), 0..source.len());
    }

    // Missing/adapted cases from Vue compiler-sfc parse.spec.ts
    // Duplicate existing case names use an _upstream suffix to retain both tests

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/parse.spec.ts#L185-L198
    #[test]
    fn should_parse_correct_range_for_root_level_self_closing_tag_upstream() {
        let content = "\n  <div/>\n";
        let source = format!("<template>{content}</template>");
        let template = parse(&source).template.expect("template must exist");
        let [Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected root div");
        };
        assert_eq!(div.starting_tag.tag_name, "div");
        assert_eq!(div.span.lo.0, 14);
        assert_eq!(div.span.hi.0, 20);
        assert_eq!(&source[13..19], "<div/>");
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/parse.spec.ts#L231-L236
    #[test]
    fn handle_empty_nodes_with_src_attribute_upstream() {
        let script = parse(r#"<script src="com"/>"#)
            .script_options
            .expect("src script must be retained");
        let src = script.content.as_external().expect("external script");
        assert_eq!(src.value, "com");
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/parse.spec.ts#L238-L241
    #[test]
    fn should_not_expose_ast_on_template_node_if_has_src_import_upstream() {
        let template = parse(r#"<template src="./foo.html"/>"#)
            .template
            .expect("src template must exist");
        let src = template.content.as_external().expect("external template");
        assert_eq!(src.value, "./foo.html");
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/parse.spec.ts#L263-L270
    #[test]
    fn nested_templates_upstream() {
        let content = r#"
    <template v-if="ok">ok</template>
    <div><div></div></div>
    "#;
        let source = format!("<template>{content}</template>");
        let template = parse(&source).template.expect("template must exist");
        // Drop boundary whitespace and the newline between elements
        let [Node::Element(nested), Node::Element(div)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("expected nested template and div");
        };
        assert_eq!(nested.starting_tag.tag_name, "template");
        assert_eq!(nested.children.len(), 1);
        assert!(matches!(&nested.children[0], Node::Text(text, _) if text == "ok"));
        assert_eq!(div.starting_tag.tag_name, "div");
        assert!(
            matches!(&div.children[0], Node::Element(child) if child.starting_tag.tag_name == "div")
        );
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/parse.spec.ts#L429-L437
    #[test]
    fn should_throw_error_if_template_functional_is_given() {
        let failure = parse_sfc("<template functional></template>")
            .expect_err("functional template is unsupported");
        assert!(failure.partial.descriptor.template.is_some());
        assert!(failure.stopped_by.is_none());
        assert_eq!(
            failure
                .diagnostics
                .iter()
                .map(|error| &error.kind)
                .collect::<Vec<_>>(),
            [&ParseErrorKind::TemplateFunctional]
        );
    }

    fn parse(source: &str) -> SfcDescriptor {
        parse_sfc(source).expect("valid SFC").descriptor
    }

    fn parse_with_errors(source: &str) -> (SfcDescriptor, Vec<ParseError>) {
        let outcome = parse_sfc_recoverable(source, &default_options());
        assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
        (outcome.descriptor, outcome.diagnostics)
    }

    fn padding() -> (String, usize) {
        // No random
        let padding = 4;
        ("\n".repeat(padding), padding)
    }
}
