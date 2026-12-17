//! Reads tags, attributes, comments and CDATA and returns their source ranges

use std::ops::Range;

use swc_core::common::{DUMMY_SP, Span};

use crate::{
    ParseContext, ParseError, ParseErrorKind,
    structs::{LocatedAttribute, ParseResult, SfcParseOptions, SfcParser},
    utils::{is_html_ws, is_tag_name_delimiter, swc_span_at},
};

/// A closing tag read from the source
pub(super) struct EndTag {
    pub(super) name: Range<usize>,
    /// Offset just after `>`
    pub(super) after: usize,
    /// Byte offset of the `/` in a malformed `</name/>`
    pub(super) slash: Option<usize>,
}

impl<'s> SfcParser<'s> {
    pub(super) fn new(src: &'s str, base: u32, options: &'s SfcParseOptions) -> Self {
        SfcParser {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            base,
            options,
            errors: Vec::new(),
            warnings: Vec::new(),
            comments: Vec::new(),
            script_comments: Vec::new(),
            interpolation_comments: Vec::new(),
            no_interp_end_from: usize::MAX,
        }
    }

    #[inline]
    pub(super) fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    pub(super) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    pub(super) fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }
    pub(super) fn starts_with(&self, needle: &[u8]) -> bool {
        self.bytes
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(needle))
    }

    /// Reads a source byte range. An invalid range stops parsing.
    pub(crate) fn slice_or_error(&self, from: usize, to: usize) -> ParseResult<&'s str> {
        self.src
            .get(from..to)
            .ok_or_else(|| ParseError::new(ParseErrorKind::InvalidSourceRange, DUMMY_SP))
    }

    /// Skips HTML whitespace
    pub(super) fn skip_ws(&mut self) {
        while let Some(byte) = self.peek() {
            if is_html_ws(byte) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    pub(super) fn eof_error(&self, kind: ParseErrorKind) -> ParseError {
        let end = self.src.len();
        self.error_at(kind, end, end)
    }
    pub(crate) fn error_at(&self, kind: ParseErrorKind, from: usize, to: usize) -> ParseError {
        let span = if self.src.get(from..to).is_some() {
            self.to_swc_span(from, to)
        } else {
            DUMMY_SP
        };
        ParseError::new(kind, span)
    }

    /// Reports a "self-sufficient" error, i.e. an error which
    /// already has all the necessary context attached to it
    pub(crate) fn report_error(&mut self, error: ParseError) {
        self.errors.push(error);
    }

    pub(crate) fn warn(&mut self, warning: ParseError) {
        self.warnings.push(warning);
    }

    /// Reports multiple errors originating from a "low knowledge"
    /// function, enriching them with the context information.
    /// Often useful for recoverable errors produced by SWC.
    pub(crate) fn report_inner_errors(
        &mut self,
        context: ParseContext,
        outer_span: Span,
        inner_span: Option<Span>,
        errors: impl IntoIterator<Item = ParseError>,
    ) {
        self.errors.extend(errors.into_iter().map(|mut error| {
            error.context = Some(context.clone());
            error.outer_span = Some(outer_span);
            error.inner_span = inner_span;
            error
        }));
    }

    /// Builds an SWC span from source byte offsets
    pub(crate) fn to_swc_span(&self, from: usize, to: usize) -> Span {
        swc_span_at(self.base, from, to)
    }

    /// Reads a tag name starting with an ASCII letter
    pub(super) fn scan_tag_name(&mut self) -> ParseResult<Range<usize>> {
        let start = self.pos;
        match self.peek() {
            None => return Err(self.eof_error(ParseErrorKind::MalformedMarkup)),
            Some(byte) if !byte.is_ascii_alphabetic() => {
                let width = self
                    .src
                    .get(start..)
                    .and_then(|rest| rest.chars().next())
                    .map_or(1, |ch| ch.len_utf8());
                let end = (start + width).min(self.len());
                return Err(self.error_at(ParseErrorKind::MalformedMarkup, start, end));
            }
            Some(_) => {}
        }
        while let Some(byte) = self.peek() {
            if is_tag_name_delimiter(byte) {
                break;
            }
            self.pos += 1;
        }
        Ok(start..self.pos)
    }

    /// Reads the attributes and consumes the end of the opening tag.
    /// Returns `true` in the second field if the tag ended with `/>`.
    pub(super) fn parse_attributes(&mut self) -> ParseResult<(Vec<LocatedAttribute>, bool)> {
        let mut attributes = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => return Err(self.eof_error(ParseErrorKind::UnexpectedEof)),
                Some(b'>') => {
                    self.pos += 1;
                    return Ok((attributes, false));
                }
                Some(b'/') if self.peek_at(1) == Some(b'>') => {
                    self.pos += 2;
                    return Ok((attributes, true));
                }
                Some(b'/') => {
                    // Report a stray `/` before an attribute
                    let at = self.pos;
                    self.pos += 1;
                    return Err(self.error_at(ParseErrorKind::MalformedMarkup, at, self.pos));
                }
                _ => attributes.push(self.parse_attribute()?),
            }
        }
    }

    /// Reads the name and optional value of one attribute
    pub(super) fn parse_attribute(&mut self) -> ParseResult<LocatedAttribute> {
        let start = self.pos;
        let name_start = self.pos;
        while let Some(byte) = self.peek() {
            if is_html_ws(byte) || byte == b'=' || byte == b'/' || byte == b'>' {
                break;
            }
            self.pos += 1;
        }
        if self.pos == name_start {
            // An attribute cannot start with `=`
            let end = (name_start + 1).min(self.len());
            return Err(self.error_at(ParseErrorKind::MalformedAttribute, name_start, end));
        }
        let name = name_start..self.pos;

        let after_name = self.pos;
        self.skip_ws();
        let mut value_syntax = None;
        let mut value_content = None;
        let mut value_quote = None;
        if self.peek() == Some(b'=') {
            self.pos += 1;
            self.skip_ws();
            match self.peek() {
                None => return Err(self.eof_error(ParseErrorKind::UnexpectedEof)),
                Some(quote @ (b'"' | b'\'')) => {
                    let quote_start = self.pos;
                    self.pos += 1;
                    let content_start = self.pos;
                    let Some(rel) = self
                        .bytes
                        .get(self.pos..)
                        .and_then(|rest| memchr::memchr(quote, rest))
                    else {
                        return Err(self.eof_error(ParseErrorKind::UnexpectedEof));
                    };
                    let content_end = content_start + rel;
                    self.pos = content_end + 1;
                    value_syntax = Some(quote_start..self.pos);
                    value_content = Some(content_start..content_end);
                    value_quote = Some(quote);
                }
                _ => {
                    // In `<img src=photo.png/>`, the value is `photo.png/`
                    let content_start = self.pos;
                    while let Some(byte) = self.peek() {
                        if is_html_ws(byte) || byte == b'>' {
                            break;
                        }
                        self.pos += 1;
                    }
                    if self.pos == content_start {
                        // `a=>` is missing a value
                        return Err(self.error_at(
                            ParseErrorKind::MalformedAttribute,
                            content_start,
                            content_start,
                        ));
                    }
                    value_syntax = Some(content_start..self.pos);
                    value_content = Some(content_start..self.pos);
                }
            }
        } else {
            // Leave trailing whitespace outside a bare attribute
            self.pos = after_name;
        }

        Ok(LocatedAttribute {
            whole: start..self.pos,
            name,
            value_outer: value_syntax,
            value_content,
            value_quote,
        })
    }

    /// Finds the start of the next matching closing tag without moving the cursor.
    /// Matches the full name ignoring ASCII case, so `</scriptx>` won't match `script`.
    pub(super) fn find_close_tag(&self, name: &[u8], search_from: usize) -> Option<usize> {
        let mut search = search_from;
        while let Some(rel) = self
            .bytes
            .get(search..)
            .and_then(|rest| memchr::memmem::find(rest, b"</"))
        {
            let open = search + rel;
            let name_start = open + 2;
            if let Some(head) = self
                .bytes
                .get(name_start..)
                .and_then(|rest| rest.get(..name.len()))
                && head.eq_ignore_ascii_case(name)
            {
                let boundary = self.bytes.get(name_start + name.len());
                let closed = boundary.is_none_or(|b| is_tag_name_delimiter(*b));
                if closed {
                    return Some(open);
                }
            }
            search = name_start;
        }
        None
    }

    /// Reads a closing tag starting at `</`.
    /// Leaves the caller to handle a stray slash in `</name/>`.
    pub(super) fn consume_end_tag(&mut self) -> ParseResult<EndTag> {
        debug_assert!(self.starts_with(b"</"));
        if !self.starts_with(b"</") {
            let at = self.pos;
            let end = (at + 2).min(self.len());
            return Err(self.error_at(ParseErrorKind::MalformedMarkup, at, end));
        }

        self.pos += 2;
        let name_range = self.scan_tag_name()?;
        self.skip_ws();
        let mut slash = None;
        if self.peek() == Some(b'/') {
            slash = Some(self.pos);
            self.pos += 1;
            self.skip_ws();
        }
        if self.peek() != Some(b'>') {
            let at = self.pos;
            let end = (at + 1).min(self.len());
            return Err(self.error_at(ParseErrorKind::MalformedMarkup, at, end));
        }
        self.pos += 1;
        Ok(EndTag {
            name: name_range,
            after: self.pos,
            slash,
        })
    }

    /// Reads `<!--...-->`.
    /// Returns (the body range, the whole comment range including the markers).
    pub(super) fn parse_comment(&mut self) -> ParseResult<(Range<usize>, Range<usize>)> {
        let start = self.pos;
        debug_assert!(self.starts_with(b"<!--"));
        if !self.starts_with(b"<!--") {
            let at = self.pos;
            let end = (at + 1).min(self.len());
            return Err(self.error_at(ParseErrorKind::MalformedMarkup, at, end));
        }
        self.pos += 4; // `<!--`
        let content_start = self.pos;
        match self
            .bytes
            .get(self.pos..)
            .and_then(|rest| memchr::memmem::find(rest, b"-->"))
        {
            Some(rel) => {
                let content_end = self.pos + rel;
                self.pos = content_end + 3;
                Ok((content_start..content_end, start..self.pos))
            }
            None => Err(self.eof_error(ParseErrorKind::UnexpectedEof)),
        }
    }

    /// Reads `<![CDATA[...]]>` and returns the body and whole section ranges
    pub(super) fn parse_cdata(&mut self) -> ParseResult<(Range<usize>, Range<usize>)> {
        let start = self.pos;
        debug_assert!(self.starts_with(b"<![CDATA["));
        if !self.starts_with(b"<![CDATA[") {
            let at = self.pos;
            let end = (at + 1).min(self.len());
            return Err(self.error_at(ParseErrorKind::MalformedMarkup, at, end));
        }
        self.pos += 9; // `<![CDATA[`
        let content_start = self.pos;
        match self
            .bytes
            .get(self.pos..)
            .and_then(|rest| memchr::memmem::find(rest, b"]]>"))
        {
            Some(rel) => {
                let content_end = self.pos + rel;
                self.pos = content_end + 3;
                Ok((content_start..content_end, start..self.pos))
            }
            None => Err(self.eof_error(ParseErrorKind::UnexpectedEof)),
        }
    }

    /// Skips HTML whitespace and returns whether any input remains
    pub(super) fn skip_ws_then_has_content(&mut self) -> bool {
        self.skip_ws();
        !self.eof()
    }
}
