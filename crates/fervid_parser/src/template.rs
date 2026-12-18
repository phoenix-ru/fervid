use std::ops::Range;

use fervid_core::{
    AttributeOrBinding, ElementKind, ElementNode, ElementSpans, FervidAtom, Namespace, Node,
    StartingTag, VUE_BUILTINS, VueDirectives, check_attribute_name, is_native_tag,
};

use crate::decode::{DecodeContext, Decoded, decode_run};
use crate::scanner::EndTag;
use crate::structs::SfcParser;
use crate::utils::condense_whitespace_gaps;
use crate::{
    ParseContext, ParseError, ParseErrorKind,
    structs::{DirectiveKind, LocatedAttribute, ParseResult},
};

pub const HARD_MAX_DEPTH: u16 = 256;

/// Case-sensitive HTML names for elements with no content or end tag
const VOID_ELEMENTS: [&str; 16] = [
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "wbr",
];

/// Elements whose content is raw text up to the matching end tag
const RAW_TEXT_ELEMENTS: [&str; 2] = ["script", "style"];

/// With `strict_raw`, keep these bodies as raw text without decoding or interpolation.
///
/// `vuejs-core` parses them as ordinary children
const STRICT_RAW_ELEMENTS: [&str; 4] = ["iframe", "xmp", "noembed", "noframes"];

/// Text-only elements that decode entities and recognize interpolation unless `v-pre` is active
const RC_DATA_ELEMENTS: [&str; 2] = ["textarea", "title"];

/// Content mode for one element, based on its resolved namespace and exact tag name
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum NativeMode {
    Normal,
    Void,
    RawText,
    RcData,
}

#[derive(Debug)]
enum NextTextToken {
    /// `<` at a markup boundary
    Lt,
    /// Opening interpolation delimiter
    Interpolation,
    /// End-of-file
    Eof,
}

pub(super) struct Frame {
    element_node: ElementNode,
    /// Static `encoding` of an `annotation-xml` selecting HTML children
    encoding_html: bool,
    /// We are inside `v-pre` directive
    pre: bool,
    /// Native <pre> - preserve all the whitespace we encounter
    preserve_whitespace: bool,
}

/// One discarded open tag, with enough information to resolve its children's namespace and text mode
pub(super) struct DiscardedEl {
    ns: Namespace,
    name_range: Range<usize>,
    encoding_html: bool,
    /// Name matches `template`, for root-close precedence
    template: bool,
}

/// Template children and the outer end tag's byte range, if present
pub(super) type TemplateChildren = (Vec<Node>, Option<Range<usize>>);

impl<'s> SfcParser<'s> {
    /// Parses attributes without recognizing directives, for `v-pre` and custom SFC blocks
    pub(crate) fn parse_regular_attrs(
        &self,
        located: &[LocatedAttribute],
    ) -> ParseResult<Vec<AttributeOrBinding>> {
        let mut out = Vec::with_capacity(located.len());
        for attr in located {
            out.push(self.regular_binding(attr)?);
        }
        Ok(out)
    }

    /// Decodes an attribute value using the HTML attribute rules for ambiguous entities
    pub(crate) fn decode_attr<'a>(&'a self, range: Range<usize>) -> Option<Decoded<'a>> {
        decode_run(
            self.src,
            range,
            DecodeContext::Attribute,
            self.options.normalize_static_newlines,
        )
    }

    /// Decodes text or RCDATA after delimiter scanning, so `&#123;&#123;` stays literal text
    pub(super) fn decode_text<'a>(&'a self, range: Range<usize>) -> Option<Decoded<'a>> {
        decode_run(
            self.src,
            range,
            DecodeContext::Text,
            self.options.normalize_static_newlines,
        )
    }

    /// Emits one decoded text node with the original source span
    pub(super) fn push_text_node(
        &self,
        range: Range<usize>,
        sink: &mut Vec<Node>,
    ) -> ParseResult<()> {
        let decoded = self.decode_text(range.clone()).ok_or_else(|| {
            self.error_at(ParseErrorKind::InvalidSourceRange, range.start, range.end)
        })?;
        sink.push(Node::Text(
            FervidAtom::from(decoded.as_str()),
            self.to_swc_span(range.start, range.end),
        ));
        Ok(())
    }

    /// Scans ordinary text and emits nodes, stopping at
    /// a markup boundary outside interpolation syntax (or at EOF).
    /// Detects interpolations when `allow_interp = true`.
    /// `v-pre` passes `allow_interp = false`.
    pub(super) fn push_text_until_markup(
        &mut self,
        allow_interp: bool,
        sink: &mut Vec<Node>,
    ) -> ParseResult<()> {
        let text_start = self.pos;
        let interp_open = self.options.interpolation_delimiters.0.as_bytes();
        let interp_close = self.options.interpolation_delimiters.1.as_bytes();
        let mut seg_start = text_start;
        let mut cursor = text_start;
        let mut next_markup_boundary = 0;

        // General note: we search using memchr on sub-slices of original
        // input, which means the indices we get back are relative. They are
        // explicitly marked with `rel_` prefix here.

        loop {
            // Find interpolation opening marker (e.g. `{{`)
            let (next_tok_pos, next_tok_type) =
                self.find_interp_open_or_lt(cursor, allow_interp, interp_open);

            // Not found - plain text up to the `<` or Eof
            if !matches!(next_tok_type, NextTextToken::Interpolation) {
                self.pos = next_tok_pos;

                // Push text node regardless if it is whitespace only.
                // condense_whitespace_gaps will discard whitespace selectively
                if seg_start < next_tok_pos {
                    self.push_text_node(seg_start..next_tok_pos, sink)?;
                }

                return Ok(());
            }

            // Found - interpolation content starts at opener position + marker length
            let inner_start = next_tok_pos + interp_open.len();

            // Find interpolation closing marker (e.g. `}}`)
            let Some(rel_interp_close_idx) = self.find_interp_close(inner_start, interp_close)
            else {
                // Use the next markup boundary or EOF for the diagnostic.
                // Zero is unset because the search starts after a nonempty opener.
                if next_markup_boundary == 0 {
                    next_markup_boundary = self
                        .find_template_boundary(inner_start)
                        .unwrap_or(self.len());
                }

                // Keep the opener in the text segment and resume scanning after it
                let outer = self.to_swc_span(next_tok_pos, next_markup_boundary);
                let inner = self.to_swc_span(inner_start, next_markup_boundary);
                self.report_inner_errors(
                    ParseContext::Interpolation,
                    outer,
                    Some(inner),
                    [self.error_at(
                        ParseErrorKind::MissingInterpolationEnd,
                        next_markup_boundary,
                        next_markup_boundary,
                    )],
                );
                cursor = inner_start;
                continue;
            };

            let close_pos = inner_start + rel_interp_close_idx;
            let outer_range = next_tok_pos..(close_pos + interp_close.len());

            if seg_start < next_tok_pos {
                // Close previous segment as text
                self.push_text_node(seg_start..next_tok_pos, sink)?;
            }

            // Range of the content inside {{x ... y}}, excluding markers themselves (x..y)
            let inner_range = inner_start..close_pos;

            cursor = outer_range.end;

            if let Some(node) = self.parse_interpolation(outer_range, inner_range)? {
                sink.push(node);
            }

            seg_start = cursor;
        }
    }

    fn is_template_boundary(&self, at: usize) -> bool {
        let Some(rest) = self.bytes.get(at..) else {
            return false;
        };
        match rest {
            // A trailing `<` needs its own EOF recovery
            [b'<'] | [b'<', b'/', ..] => true,
            [b'<', b'!', ..] => rest.starts_with(b"<!--") || rest.starts_with(b"<![CDATA["),
            [b'<', next, ..] => next.is_ascii_alphabetic(),
            _ => false,
        }
    }

    fn find_template_boundary(&self, from: usize) -> Option<usize> {
        let rest = self.bytes.get(from..)?;
        memchr::memchr_iter(b'<', rest)
            .map(|offset| from + offset)
            .find(|&at| self.is_template_boundary(at))
    }

    /// Scans the text for interpolation start or a markup boundary.
    /// Safety: this always returns such an index that: pos <= index <= self.len()
    fn find_interp_open_or_lt(
        &self,
        pos: usize,
        allow_interp: bool,
        interp_open: &[u8],
    ) -> (usize, NextTextToken) {
        let Some(cursor) = self.bytes.get(pos..) else {
            return (self.len(), NextTextToken::Eof);
        };

        // Scan for interpolation or `<`
        if allow_interp && let Some(interp_opening_byte) = interp_open.first() {
            for matching_idx in memchr::memchr2_iter(b'<', *interp_opening_byte, cursor) {
                let matching_byte = cursor[matching_idx];

                if matching_byte == *interp_opening_byte
                    && cursor[matching_idx..].starts_with(interp_open)
                {
                    return (matching_idx + pos, NextTextToken::Interpolation);
                }

                if matching_byte == b'<' && self.is_template_boundary(matching_idx + pos) {
                    return (matching_idx + pos, NextTextToken::Lt);
                }
            }
        }
        // Scan for a markup boundary with interpolation disabled
        else if let Some(at) = self.find_template_boundary(pos) {
            return (at, NextTextToken::Lt);
        }

        (self.len(), NextTextToken::Eof)
    }

    /// Scan text for an interpolation close marker
    fn find_interp_close(&mut self, pos: usize, interp_close: &[u8]) -> Option<usize> {
        // If a previous search hasn't found interpolation close marker,
        // do not repeat the search
        if self.no_interp_end_from <= pos {
            return None;
        }

        let searched = self.bytes.get(pos..)?;
        let first_byte = interp_close.first()?;

        for matching_idx in memchr::memchr_iter(*first_byte, searched) {
            if searched[matching_idx..].starts_with(interp_close) {
                return Some(matching_idx);
            }
        }

        // Not found - remember that
        self.no_interp_end_from = pos;
        None
    }

    /// Parses the body of `<textarea>` or `<title>`.
    /// Decodes entities and reads interpolations.
    ///
    /// HTML entities are decoded (e.g. `&amp;`).
    ///
    /// `v-pre` on a parent will suppress this and interpret everything as text,
    /// which is done outside this function.
    pub(super) fn parse_rcdata_content(
        &mut self,
        range: Range<usize>,
        children: &mut Vec<Node>,
    ) -> ParseResult<()> {
        let open = self.options.interpolation_delimiters.0.as_bytes();
        let close = self.options.interpolation_delimiters.1.as_bytes();
        if open.is_empty() || close.is_empty() {
            // Using != here so `push_text_node` can detect an invalid range,
            // but also to not push an empty text node
            if range.start != range.end {
                self.push_text_node(range, children)?;
            }
            return Ok(());
        }

        let body = self.slice_or_error(range.start, range.end)?.as_bytes();
        let mut seg_start = range.start;
        let mut cursor = range.start;

        while let Some(open_rel) = body
            .get(cursor - range.start..)
            .and_then(|rest| memchr::memmem::find(rest, open))
        {
            let op = cursor + open_rel;
            let inner_start = op + open.len();
            let Some(close_rel) = body
                .get(inner_start - range.start..)
                .and_then(|rest| memchr::memmem::find(rest, close))
            else {
                // Report the unterminated interpolation and keep the remaining body as text
                let outer = self.to_swc_span(op, range.end);
                let inner = self.to_swc_span(inner_start, range.end);
                self.report_inner_errors(
                    ParseContext::Interpolation,
                    outer,
                    Some(inner),
                    [self.error_at(
                        ParseErrorKind::MissingInterpolationEnd,
                        range.end,
                        range.end,
                    )],
                );
                break;
            };
            let close_pos = inner_start + close_rel;
            let outer = op..close_pos + close.len();
            if seg_start < op {
                self.push_text_node(seg_start..op, children)?;
            }
            let raw = inner_start..close_pos;
            cursor = outer.end;
            if let Some(node) = self.parse_interpolation(outer, raw)? {
                children.push(node);
            }
            seg_start = cursor;
        }

        if seg_start < range.end {
            self.push_text_node(seg_start..range.end, children)?;
        }
        Ok(())
    }

    /// Keeps raw text unchanged and decodes entities in RCDATA
    ///
    /// `is_pre` means `v-pre` is active, so RCDATA skips interpolation
    pub(super) fn raw_or_rcdata_children(
        &mut self,
        mode: NativeMode,
        is_pre: bool,
        range: Range<usize>,
    ) -> ParseResult<Vec<Node>> {
        if mode != NativeMode::RcData || is_pre {
            let text = if mode == NativeMode::RcData {
                // Decode HTML entities in RCDATA mode but don't parse interpolations
                let decoded = self.decode_text(range.clone()).ok_or_else(|| {
                    self.error_at(ParseErrorKind::InvalidSourceRange, range.start, range.end)
                })?;
                FervidAtom::from(decoded.as_str())
            } else {
                // Do not decode HTML entities in RawText mode
                FervidAtom::from(self.slice_or_error(range.start, range.end)?)
            };
            return Ok(vec![Node::Text(
                text,
                self.to_swc_span(range.start, range.end),
            )]);
        }

        // Parse in RCDATA mode
        let mut children = Vec::new();
        self.parse_rcdata_content(range, &mut children)?;
        Ok(children)
    }

    /// Reads the outer `<template>` body and consumes its end tag if present
    ///
    /// Returns the children and the end tag's original byte range, or no range at EOF
    pub(crate) fn parse_template_children(&mut self) -> ParseResult<TemplateChildren> {
        let mut roots: Vec<Node> = Vec::new();
        let mut stack: Vec<Frame> = Vec::new();

        // Beyond the depth limit, track open tags and namespaces without building nodes
        let mut discarded: Vec<DiscardedEl> = Vec::new();

        // Count discarded `<template>` tags so their end tags do not close the root
        let mut discarded_templates = 0usize;

        // After `HARD_MAX_DEPTH` discarded frames, track only nested `<template>` tags
        let mut coarse = false;
        let root_ns = self.options.template_root_ns;

        // Cap AST depth to bound stack use in recursive visitors
        // TODO: Reduce recursion inside transform and codegen and remove limit
        let effective_max_depth = self.options.max_depth.min(HARD_MAX_DEPTH);

        loop {
            if self.eof() {
                break;
            }

            if self.is_template_boundary(self.pos) {
                match self.peek_at(1) {
                    Some(b'!') if self.starts_with(b"<!--") => {
                        let (content, whole) = self.parse_comment()?;
                        if discarded.is_empty() && !coarse {
                            let text =
                                FervidAtom::from(self.slice_or_error(content.start, content.end)?);
                            push_node(
                                &mut stack,
                                &mut roots,
                                Node::Comment(text, self.to_swc_span(whole.start, whole.end)),
                            );
                        }
                    }
                    Some(b'!') if self.starts_with(b"<![CDATA[") => {
                        let (content, whole) = self.parse_cdata()?;
                        if discarded.is_empty() && !coarse {
                            let ns = stack.last().map_or(root_ns, |f| f.element_node.namespace);
                            if ns == Namespace::Html {
                                // Reject CDATA in the HTML namespace
                                self.report_error(self.error_at(
                                    ParseErrorKind::CdataInHtml,
                                    whole.start,
                                    whole.end,
                                ));
                            } else {
                                // Keep foreign CDATA as literal text
                                let text = FervidAtom::from(
                                    self.slice_or_error(content.start, content.end)?,
                                );
                                push_node(
                                    &mut stack,
                                    &mut roots,
                                    Node::Text(text, self.to_swc_span(content.start, content.end)),
                                );
                            }
                        }
                    }
                    Some(b'/') => {
                        let close_start = self.pos;
                        let end = self.consume_end_tag()?;

                        if let Some(slash) = end.slash {
                            // `</name/>` closes but is a syntax error
                            self.report_error(self.error_at(
                                ParseErrorKind::MalformedEndTagSlash,
                                slash,
                                slash + 1,
                            ));
                        }
                        let found = self.slice_or_error(end.name.start, end.name.end)?;

                        if coarse {
                            // In coarse recovery, a `</template>` closes the root
                            // only when no nested template is open.
                            if found.eq_ignore_ascii_case("template") {
                                if discarded_templates == 0
                                    && !stack.iter().any(|f| {
                                        f.element_node
                                            .starting_tag
                                            .tag_name
                                            .eq_ignore_ascii_case("template")
                                    })
                                {
                                    while !stack.is_empty() {
                                        self.close_open_frame(&mut stack, &mut roots, close_start);
                                    }
                                    return Ok((roots, Some(close_start..end.after)));
                                }
                                discarded_templates = discarded_templates.saturating_sub(1);
                            }
                            continue;
                        }

                        if !discarded.is_empty() {
                            if found.eq_ignore_ascii_case("template")
                                && discarded_templates == 0
                                && !stack.iter().any(|f| {
                                    f.element_node
                                        .starting_tag
                                        .tag_name
                                        .eq_ignore_ascii_case("template")
                                })
                            {
                                // Finish open frames before returning the root end tag
                                while !stack.is_empty() {
                                    self.close_open_frame(&mut stack, &mut roots, close_start);
                                }
                                return Ok((roots, Some(close_start..end.after)));
                            }

                            if let Some(dropped) = discarded.pop()
                                && dropped.template
                            {
                                discarded_templates -= 1;
                            }
                            continue;
                        }

                        // Search from the innermost open element so balanced end tags match in one step
                        match stack.iter().rposition(|f| {
                            f.element_node
                                .starting_tag
                                .tag_name
                                .eq_ignore_ascii_case(found)
                        }) {
                            Some(index) => {
                                // Deeper frames finish at the start of this
                                // ancestor close, keeping their children.
                                while stack.len() > index + 1 {
                                    self.close_open_frame(&mut stack, &mut roots, close_start);
                                }
                                if let Some(frame) = stack.pop() {
                                    let mut element = frame.element_node;
                                    if !frame.preserve_whitespace {
                                        condense_whitespace_gaps(&mut element.children);
                                    }
                                    self.finish_with_end_tag(&mut element, close_start, &end);
                                    push_node(&mut stack, &mut roots, Node::Element(element));
                                }
                            }
                            None => {
                                if found.eq_ignore_ascii_case("template") {
                                    // Finish unclosed elements at the root end tag so later SFC blocks can be read
                                    while !stack.is_empty() {
                                        self.close_open_frame(&mut stack, &mut roots, close_start);
                                    }
                                    return Ok((roots, Some(close_start..end.after)));
                                }
                                // Unmatched end tag: consumes only itself.
                                self.report_error(self.error_at(
                                    ParseErrorKind::UnmatchedEndTag {
                                        found: FervidAtom::from(found),
                                    },
                                    end.name.start,
                                    end.name.end,
                                ));
                            }
                        }
                    }
                    Some(byte) if byte.is_ascii_alphabetic() => {
                        let start = self.pos;
                        self.pos += 1;
                        let Range {
                            start: name_start,
                            end: name_end,
                        } = self.scan_tag_name()?;
                        let name = self.slice_or_error(name_start, name_end)?;
                        let (mut located, self_closing) = self.parse_attributes()?;

                        if coarse {
                            if name.eq_ignore_ascii_case("template") {
                                discarded_templates = discarded_templates.saturating_add(1);
                            }
                            continue;
                        }

                        if !discarded.is_empty() {
                            // Keep namespace rules when skipping void and raw-text elements in a discarded subtree
                            let (parent_ns, parent_tag, parent_enc) = match discarded.last() {
                                Some(d) => (
                                    d.ns,
                                    self.slice_or_error(d.name_range.start, d.name_range.end)?,
                                    d.encoding_html,
                                ),
                                None => (root_ns, "", false),
                            };
                            let ns = child_namespace(parent_ns, parent_tag, parent_enc, name);
                            let mode = native_mode(ns, name, self.options.strict_raw);
                            match mode {
                                NativeMode::Void if !self_closing => {}
                                NativeMode::RawText | NativeMode::RcData if !self_closing => {
                                    // Skip the whole body without tracking tags inside it
                                    match self.find_close_tag(name.as_bytes(), self.pos) {
                                        Some(close) => {
                                            self.pos = close;
                                            self.consume_end_tag()?;
                                        }
                                        None => self.pos = self.len(),
                                    }
                                }
                                _ => {
                                    if !self_closing {
                                        let template = name.eq_ignore_ascii_case("template");
                                        if discarded.len() >= HARD_MAX_DEPTH as usize {
                                            // Drop per-element records but keep the nested template count
                                            discarded.clear();
                                            coarse = true;
                                            if template {
                                                discarded_templates += 1;
                                            }
                                            self.report_error(self.error_at(
                                                ParseErrorKind::SuppressionBudgetExceeded {
                                                    budget: HARD_MAX_DEPTH,
                                                },
                                                name_start,
                                                name_end,
                                            ));
                                        } else {
                                            if template {
                                                discarded_templates += 1;
                                            }
                                            discarded.push(DiscardedEl {
                                                ns,
                                                name_range: name_start..name_end,
                                                encoding_html: self
                                                    .annotation_encoding_html(name, &located),
                                                template,
                                            });
                                        }
                                    }
                                }
                            }
                            continue;
                        }

                        // Popping a frame restores the parent's namespace for the next sibling
                        let (parent_ns, parent_tag, parent_enc) = match stack.last() {
                            Some(f) => (
                                f.element_node.namespace,
                                f.element_node.starting_tag.tag_name.as_str(),
                                f.encoding_html,
                            ),
                            None => (root_ns, "", false),
                        };
                        let ns = child_namespace(parent_ns, parent_tag, parent_enc, name);
                        let mode = native_mode(ns, name, self.options.strict_raw);

                        if mode == NativeMode::Normal
                            && ns == Namespace::Html
                            && name == "plaintext"
                        {
                            // Keep parsing markup after `<plaintext>` so later SFC blocks remain visible
                            self.report_error(self.error_at(
                                ParseErrorKind::UnsupportedPlaintext,
                                name_start,
                                name_end,
                            ));
                        }

                        // Set aside the `v-pre` that starts suppression and store it as a directive below.
                        // If suppression is inherited, leave any local `v-pre` as a literal attribute.
                        let inherited_pre = stack.last().is_some_and(|f| f.pre);
                        let current_pre = if inherited_pre {
                            None
                        } else {
                            let prefix = b"v-pre";
                            located
                                .iter()
                                .position(|a| {
                                    // Find v-pre, even if it is followed by an argument or modifier
                                    self.bytes
                                        .get(a.name.clone())
                                        .and_then(|name| name.strip_prefix(prefix))
                                        .is_some_and(|suffix| match suffix.first() {
                                            // Just v-pre
                                            None => true,

                                            // v-pre with a suffix, will emit warning below
                                            Some(b'.' | b':') => true,

                                            // Other directives, e.g. v-pre-foo
                                            Some(_) => false,
                                        })
                                })
                                .map(|index| {
                                    let attr = located.remove(index);
                                    let prefix_end = attr.name.start + prefix.len();

                                    // Warn for v-pre with suffix, e.g. `v-pre.`, `v-pre:foo`
                                    if prefix_end < attr.name.end {
                                        let suffix = self.to_swc_span(prefix_end, attr.name.end);
                                        self.warn(ParseError {
                                            kind: ParseErrorKind::VPreUnusedSuffix,
                                            span: suffix,
                                            context: Some(ParseContext::Attribute),
                                            outer_span: Some(
                                                self.to_swc_span(attr.whole.start, attr.whole.end),
                                            ),
                                            inner_span: Some(suffix),
                                        });
                                    }

                                    self.parse_name_only_directive(
                                        &attr,
                                        DirectiveKind::Pre,
                                        attr.name.start..prefix_end,
                                        None,
                                        &[],
                                    )
                                })
                        };
                        let pre = inherited_pre || current_pre.is_some();

                        let (attributes, mut directives) = if pre {
                            (self.parse_regular_attrs(&located)?, None)
                        } else {
                            self.parse_attrs_and_directives(&located)?
                        };

                        let tag_name = FervidAtom::from(name);
                        let kind = if pre {
                            // `v-pre` treats components and slot syntax as plain elements
                            ElementKind::Element
                        } else {
                            recognize_element_kind(name, &attributes, directives.as_deref())
                        };

                        // Add the removed v-pre attribute back as directive
                        if let Some(marker) = current_pre {
                            directives.get_or_insert_default().v_pre = Some(marker);
                        }

                        let element_open = self.to_swc_span(start, self.pos);
                        let starting_tag = StartingTag {
                            tag_name,
                            attributes,
                            directives,
                        };

                        let mut element = ElementNode {
                            tag_type: kind,
                            starting_tag,
                            children: Vec::new(),
                            template_scope: 0,
                            patch_hints: Default::default(),
                            span: element_open,
                            codegen_node: None,
                            namespace: ns,
                            spans: Some(ElementSpans {
                                open: element_open,
                                name: self.to_swc_span(name_start, name_end),
                                close: None,
                                close_name: None,
                            }),
                        };

                        if self_closing || mode == NativeMode::Void {
                            push_node(&mut stack, &mut roots, Node::Element(element));
                        } else if matches!(mode, NativeMode::RawText | NativeMode::RcData) {
                            // Find the matching end tag before reading text or RCDATA interpolations
                            let content_start = self.pos;
                            let close = self.find_close_tag(name.as_bytes(), content_start);
                            let content_end = close.unwrap_or(self.len());

                            element.children =
                                self.raw_or_rcdata_children(mode, pre, content_start..content_end)?;

                            self.pos = content_end;
                            if let Some(close_start) = close {
                                let end = self.consume_end_tag()?;
                                if let Some(slash) = end.slash {
                                    self.report_error(self.error_at(
                                        ParseErrorKind::MalformedEndTagSlash,
                                        slash,
                                        slash + 1,
                                    ));
                                }
                                self.finish_with_end_tag(&mut element, close_start, &end);
                            } else {
                                // Raw body ran into EOF: keep the partial element and diagnose it
                                self.finish_without_end_tag(&mut element, content_end);
                            }
                            push_node(&mut stack, &mut roots, Node::Element(element));
                        } else if stack.len() >= effective_max_depth as usize {
                            // Over the stack depth: no frame and no AST below this point
                            let template = name.eq_ignore_ascii_case("template");
                            if template {
                                discarded_templates += 1;
                            }
                            discarded.push(DiscardedEl {
                                ns,
                                name_range: name_start..name_end,
                                encoding_html: self.annotation_encoding_html(name, &located),
                                template,
                            });
                            self.report_error(self.error_at(
                                ParseErrorKind::DepthLimitExceeded {
                                    limit: effective_max_depth,
                                },
                                name_start,
                                name_end,
                            ));
                        } else {
                            let preserve_whitespace = (ns == Namespace::Html && name == "pre")
                                || stack
                                    .last()
                                    .is_some_and(|parent| parent.preserve_whitespace);

                            stack.push(Frame {
                                element_node: element,
                                encoding_html: self.annotation_encoding_html(name, &located),
                                pre,
                                preserve_whitespace,
                            });
                        }
                    }
                    None => {
                        let start = self.pos;
                        self.pos = self.len();
                        self.report_error(self.eof_error(ParseErrorKind::UnexpectedEof));
                        if discarded.is_empty() && !coarse {
                            push_node(
                                &mut stack,
                                &mut roots,
                                Node::Text("<".into(), self.to_swc_span(start, self.pos)),
                            );
                        }
                    }
                    _ => {
                        // Stray `<`
                        return Err(self.error_at(
                            ParseErrorKind::MalformedMarkup,
                            self.pos,
                            self.pos + 1,
                        ));
                    }
                }
                continue;
            }

            if discarded.is_empty() && !coarse {
                // Ordinary text / interpolation - stop at markup outside interpolation syntax
                let interp_active = !stack.last().is_some_and(|f| f.pre);
                let children = match stack.last_mut() {
                    Some(frame) => frame.element_node.children.as_mut(),
                    None => &mut roots,
                };
                self.push_text_until_markup(interp_active, children)?;
            } else {
                // Suppressed regions scan markup boundaries without building nodes
                self.pos = self.find_template_boundary(self.pos).unwrap_or(self.len());
            }
        }

        // EOF: finish every open frame with a source-end span and a missing-close diagnostic.
        while !stack.is_empty() {
            self.close_open_frame(&mut stack, &mut roots, self.len());
        }

        Ok((roots, None))
    }

    /// Checks whether `annotation-xml` has a static `text/html` or `application/xhtml+xml` encoding
    ///
    /// Compares the raw value case-insensitively (ASCII)
    pub(super) fn annotation_encoding_html(
        &self,
        name: &str,
        located: &[LocatedAttribute],
    ) -> bool {
        name == "annotation-xml"
            && located.iter().any(|attr| {
                self.bytes.get(attr.name.clone()) == Some(b"encoding")
                    && attr.value_content.as_ref().is_some_and(|range| {
                        self.src.get(range.clone()).is_some_and(|value| {
                            value.eq_ignore_ascii_case("text/html")
                                || value.eq_ignore_ascii_case("application/xhtml+xml")
                        })
                    })
            })
    }

    fn finish_with_end_tag(&self, element: &mut ElementNode, close_start: usize, end: &EndTag) {
        strip_initial_newline(element);
        let close = self.to_swc_span(close_start, end.after);
        element.span.hi = close.hi;
        if let Some(source) = &mut element.spans {
            source.close = Some(close);
            source.close_name = Some(self.to_swc_span(end.name.start, end.name.end));
        }
    }

    fn finish_without_end_tag(&mut self, element: &mut ElementNode, at: usize) {
        strip_initial_newline(element);
        element.span.hi = self.to_swc_span(at, at).hi;
        if let Some(source) = &element.spans {
            self.report_error(ParseError::new(
                ParseErrorKind::MissingEndTag {
                    name: element.starting_tag.tag_name.clone(),
                },
                source.name,
            ));
        }
    }

    /// Finishes the innermost open element at `at` and reports its missing end tag
    pub(super) fn close_open_frame(
        &mut self,
        stack: &mut Vec<Frame>,
        roots: &mut Vec<Node>,
        at: usize,
    ) {
        if let Some(frame) = stack.pop() {
            let mut element = frame.element_node;
            if !frame.preserve_whitespace {
                condense_whitespace_gaps(&mut element.children);
            }
            self.finish_without_end_tag(&mut element, at);
            push_node(stack, roots, Node::Element(element));
        }
    }

    /// Compares exact attribute names for duplicate detection, so `A` and `a` are distinct
    pub(crate) fn same_attr_name(&self, a: &LocatedAttribute, b: &LocatedAttribute) -> bool {
        self.bytes.get(a.name.clone()) == self.bytes.get(b.name.clone())
    }

    /// Finds a header attribute by name (ASCII-case-insensitive).
    pub(crate) fn attr<'a>(
        &self,
        attrs: &'a [LocatedAttribute],
        name: &str,
    ) -> Option<&'a LocatedAttribute> {
        attrs.iter().find(|attr| {
            self.bytes
                .get(attr.name.clone())
                .is_some_and(|bytes| bytes.eq_ignore_ascii_case(name.as_bytes()))
        })
    }

    /// Checks whether the range is empty after trimming whitespace (e.g. used by `ignore_empty`)
    pub(crate) fn range_is_blank(&self, range: Range<usize>) -> bool {
        self.src.get(range).is_none_or(|raw| raw.trim().is_empty())
    }
}

/// Recognizes the AST element kind.
/// For example, `<template>` is just a native HTML element,
/// but `<template v-if="foo">` is a Template carrier.
pub fn recognize_element_kind(
    tag_name: &str,
    attributes: &[AttributeOrBinding],
    directives: Option<&VueDirectives>,
) -> ElementKind {
    // Template Fragment case
    if tag_name == "template"
        && directives.is_some_and(|d| {
            d.v_if.is_some()
                || d.v_else.is_some()
                || d.v_else_if.is_some()
                || d.v_for.is_some()
                || d.v_slot.is_some()
        })
    {
        return ElementKind::Template;
    }

    // First, check for a built-in
    if let Some(builtin_type) = VUE_BUILTINS.get(tag_name) {
        // Special case for `<component>`. If it does not have `is`, this is not a built-in
        if tag_name == "component" {
            let has_is = attributes
                .iter()
                .any(|attr| check_attribute_name(attr, "is"));

            if !has_is {
                return ElementKind::Component;
            }
        }

        return ElementKind::Builtin(*builtin_type);
    }

    if is_native_tag(tag_name) {
        ElementKind::Element
    } else {
        ElementKind::Component
    }
}

/// From the spec:
/// If the next token is a U+000A LINE FEED (LF) character token, then ignore that token and move on to the next one. (Newlines at the start of pre blocks are ignored as an authoring convenience.)
/// If the next token is a U+000A LINE FEED (LF) character token, then ignore that token and move on to the next one. (Newlines at the start of textarea elements are ignored as an authoring convenience.)
/// https://html.spec.whatwg.org/multipage/parsing.html#parsing-main-inbody
///
/// We additionally strip CR (\r) due to newline normalization:
/// https://infra.spec.whatwg.org/#normalize-newlines
fn strip_initial_newline(element: &mut ElementNode) {
    if element.namespace == Namespace::Html
        && matches!(element.starting_tag.tag_name.as_str(), "pre" | "textarea")
        && let Some(Node::Text(text, _)) = element.children.first_mut()
        && let Some(rest) = text
            .strip_prefix("\r\n")
            .or_else(|| text.strip_prefix('\n'))
    {
        *text = FervidAtom::from(rest);
    }
}

fn push_node(stack: &mut [Frame], roots: &mut Vec<Node>, node: Node) {
    match stack.last_mut() {
        Some(frame) => frame.element_node.children.push(node),
        None => roots.push(node),
    }
}

/// Applies void, raw-text, and RCDATA rules to lowercase HTML names only
///
/// `<svg><textarea>` takes ordinary children, but `<foreignObject>` can restore HTML rules
fn native_mode(ns: Namespace, name: &str, strict_raw: bool) -> NativeMode {
    if ns != Namespace::Html {
        return NativeMode::Normal;
    }
    if VOID_ELEMENTS.contains(&name) {
        NativeMode::Void
    } else if RAW_TEXT_ELEMENTS.contains(&name)
        || (strict_raw && STRICT_RAW_ELEMENTS.contains(&name))
    {
        NativeMode::RawText
    } else if RC_DATA_ELEMENTS.contains(&name) {
        NativeMode::RcData
    } else {
        NativeMode::Normal
    }
}

/// Resolves a child's namespace from its parent and both tag names
///
/// For `annotation-xml`, only a static `encoding` selects HTML children
fn child_namespace(
    parent_ns: Namespace,
    parent_tag: &str,
    parent_encoding_html: bool,
    child: &str,
) -> Namespace {
    let integration = match parent_ns {
        Namespace::Svg => matches!(parent_tag, "foreignObject" | "desc" | "title"),
        Namespace::MathMl => {
            // MathML text elements integrate HTML except for their
            // `mglyph`/`malignmark` children, which stay MathML
            (matches!(parent_tag, "mi" | "mo" | "mn" | "ms" | "mtext")
                && !matches!(child, "mglyph" | "malignmark"))
                || (parent_tag == "annotation-xml" && parent_encoding_html)
        }
        Namespace::Html => false,
    };
    if parent_ns == Namespace::Html || integration {
        // A nested `svg` or `math` starts a new foreign namespace
        if child == "svg" {
            Namespace::Svg
        } else if child == "math" {
            Namespace::MathMl
        } else {
            Namespace::Html
        }
    } else if parent_tag == "annotation-xml" && child == "svg" {
        // MathML `annotation-xml` hosts an SVG child directly
        Namespace::Svg
    } else {
        parent_ns
    }
}

#[cfg(test)]
mod tests {
    use crate::parse_sfc;
    use swc_core::ecma::ast::Expr;

    use super::*;

    /// Special case: `<component>` without `is` attribute is not a builtin
    #[test]
    fn it_distinguishes_component_builtin_and_not() {
        assert!(matches!(
            recognize_element_kind("component", &[], None),
            ElementKind::Component
        ));
    }

    // Adapted from https://github.com/vuejs/core/blob/5a8aa0b2ba575e098cbb63b396e9bcb751eb3a0f/packages/compiler-core/__tests__/parse.spec.ts#L557-L564
    #[test]
    fn it_marks_template_element_with_directives_as_template() {
        let parsed = parse_sfc(r#"<template><template v-if="ok"></template></template>"#)
            .expect("Should parse");
        let template = parsed.descriptor.template.expect("Should have template");
        let Node::Element(element) = template
            .content
            .as_inline()
            .expect("inline template")
            .first()
            .expect("Should have one root")
        else {
            panic!("Root is not an element")
        };

        assert!(matches!(element.tag_type, ElementKind::Template));
    }

    // Adapted from https://github.com/vuejs/core/blob/5a8aa0b2ba575e098cbb63b396e9bcb751eb3a0f/packages/compiler-core/__tests__/parse.spec.ts#L566-L573
    #[test]
    fn it_marks_template_element_without_directives_as_element() {
        let parsed =
            parse_sfc(r#"<template><template></template></template>"#).expect("Should parse");
        let template = parsed.descriptor.template.expect("Should have template");
        let Node::Element(element) = template
            .content
            .as_inline()
            .expect("inline template")
            .first()
            .expect("Should have one root")
        else {
            panic!("Root is not an element")
        };

        assert!(matches!(element.tag_type, ElementKind::Element));
    }

    // Vue source: https://github.com/vuejs/core/blob/bf5f0dd877dd3c23ce85c2cbc1dd771567e84c8c/packages/compiler-core/src/parser.ts#L638-L648
    // Structural template directives: https://github.com/vuejs/core/blob/bf5f0dd877dd3c23ce85c2cbc1dd771567e84c8c/packages/compiler-core/src/parser.ts#L767-L780
    #[test]
    fn it_marks_template_with_v_cloak_as_element() {
        // <template><template v-cloak><div /></template></template>
        let parsed = parse_sfc("<template><template v-cloak><div /></template></template>")
            .expect("template should parse");
        let template = parsed
            .descriptor
            .template
            .expect("SFC should contain a template");
        let [Node::Element(element)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("SFC template should have one element child")
        };

        assert!(matches!(element.tag_type, ElementKind::Element));
        assert!(
            element
                .starting_tag
                .directives
                .as_ref()
                .is_some_and(|d| d.v_cloak.is_some())
        );
    }

    #[test]
    fn it_marks_template_with_v_pre_as_element() {
        // <template><template v-pre><div /></template></template>
        let parsed = parse_sfc("<template><template v-pre><div /></template></template>")
            .expect("template should parse");
        let template = parsed
            .descriptor
            .template
            .expect("SFC should contain a template");
        let [Node::Element(element)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!("SFC template should have one element child")
        };

        assert!(matches!(element.tag_type, ElementKind::Element));
        assert!(
            element
                .starting_tag
                .directives
                .as_ref()
                .is_some_and(|d| d.v_pre.is_some())
        );
    }

    #[test]
    fn it_acknowledges_v_pre() {
        let parsed = parse_sfc(
            r#"
        <template><div :parse-this="false" v-pre><h1>  {{ msg }}  </h1><input v-model="msg" v-pre></div></template>"#,
        ).expect("Should parse");
        let template = parsed.descriptor.template.expect("Should have template");
        let first_root = template
            .content
            .as_inline()
            .expect("inline template")
            .first()
            .expect("Should have one root");
        let Node::Element(first_div) = first_root else {
            panic!("Root is not an element")
        };

        // Check the presence of a directive
        let first_div_directives = first_div
            .starting_tag
            .directives
            .as_ref()
            .expect("Should have directives");
        assert!(first_div_directives.v_pre.is_some());

        // Check that exactly one attribute is there, and it is regular (not parsed)
        assert_eq!(1, first_div.starting_tag.attributes.len());
        assert!(matches!(
            first_div.starting_tag.attributes.first(),
            Some(AttributeOrBinding::RegularAttribute { name, value: Some(value), .. }) if name == ":parse-this" && value == "false"
        ));

        // Check the <h1>
        let Some(Node::Element(h1)) = first_div.children.first() else {
            panic!("First child of div is not h1")
        };
        assert!(h1.starting_tag.attributes.is_empty());
        assert_eq!(1, h1.children.len());
        let Some(Node::Text(h1_text, _)) = h1.children.first() else {
            panic!("First child of h1 is not text")
        };
        assert!(h1_text.trim() == "{{ msg }}");

        // Check the <input>
        let Some(Node::Element(input)) = first_div.children.last() else {
            panic!("Last child of div is not input")
        };
        assert!(input.starting_tag.directives.is_none());
        assert_eq!(2, input.starting_tag.attributes.len());

        // Check the <input> attrs
        let input_attr_1 = input.starting_tag.attributes.first().unwrap();
        let input_attr_2 = input.starting_tag.attributes.get(1).unwrap();
        assert!(
            matches!(input_attr_1, AttributeOrBinding::RegularAttribute { name, value: Some(value), .. } if name == "v-model" && value == "msg")
        );
        assert!(
            // Second v-pre should not be recognized as a directive, because it is inside the first
            matches!(input_attr_2, AttributeOrBinding::RegularAttribute { name, value: None, .. } if name == "v-pre")
        );
    }

    #[test]
    fn v_pre_suffix_warns_and_still_suppresses_directives() {
        use crate::tests::slice_of;

        for suffix in [".foo", ":arg.mod", ".", ":"] {
            let source = format!(
                r#"<template><div :id="value" v-pre{suffix}><span>{{{{ value }}}}</span></div></template>"#
            );
            let parsed = parse_sfc(&source).expect("v-pre with an unused suffix");
            let [warning] = parsed.warnings.as_slice() else {
                panic!("expected one suffix warning, got {:?}", parsed.warnings);
            };
            assert_eq!(warning.kind, ParseErrorKind::VPreUnusedSuffix);
            assert_eq!(slice_of(&source, warning.span), suffix);
            assert_eq!(
                slice_of(&source, warning.outer_span.expect("attribute span")),
                format!("v-pre{suffix}"),
            );

            let template = parsed.descriptor.template.expect("template");
            let [Node::Element(div)] = template
                .content
                .as_inline()
                .expect("inline template")
                .as_slice()
            else {
                panic!("expected div");
            };
            let marker = div
                .starting_tag
                .directives
                .as_ref()
                .and_then(|directives| directives.v_pre.as_ref())
                .expect("v-pre marker");
            assert_eq!(slice_of(&source, marker.name_span), "v-pre");
            assert!(matches!(
                div.starting_tag.attributes.as_slice(),
                [AttributeOrBinding::RegularAttribute { name, .. }] if name == ":id"
            ));
            let [Node::Element(span)] = div.children.as_slice() else {
                panic!("expected span");
            };
            assert!(
                matches!(span.children.as_slice(), [Node::Text(text, _)] if text == "{{ value }}")
            );
        }
    }

    #[test]
    fn it_resets_state_after_v_pre() {
        let parsed = parse_sfc(
            r#"
        <template><div v-pre></div><h1>{{ msg }}</h1></template>"#,
        )
        .expect("Should parse");
        let template = parsed.descriptor.template.expect("Should have template");

        // Check div
        let Some(Node::Element(div)) = template
            .content
            .as_inline()
            .expect("inline template")
            .first()
        else {
            panic!("First child of root is not div")
        };
        let div_directives = div
            .starting_tag
            .directives
            .as_ref()
            .expect("Should have directives");
        assert!(div_directives.v_pre.is_some());

        // Check h1
        let Some(Node::Element(h1)) = template
            .content
            .as_inline()
            .expect("inline template")
            .last()
        else {
            panic!("Last child of root is not h1")
        };
        assert!(h1.starting_tag.directives.is_none());
        assert_eq!(1, h1.children.len());

        // Check h1 child
        let Some(Node::Interpolation(interpolation)) = h1.children.first() else {
            panic!("First child of h1 is not interpolation")
        };
        assert!(interpolation.value.is_ident());
    }

    #[test]
    fn it_supports_shorthand_v_bind() {
        let parsed = parse_sfc(
            r#"
        <template><div :foo-bar-baz></div></template>"#,
        )
        .expect("Should parse");
        let template = parsed.descriptor.template.expect("Should have template");

        // Check div
        let Some(Node::Element(div)) = template
            .content
            .as_inline()
            .expect("inline template")
            .first()
        else {
            panic!("First child of root is not div")
        };

        // Check directive
        let Some(AttributeOrBinding::VBind(v_bind)) = div.starting_tag.attributes.first() else {
            panic!("v-bind not found")
        };
        assert!(matches!(v_bind.value.as_ref(), Expr::Ident(ident) if ident.sym == "fooBarBaz"));
    }
}
