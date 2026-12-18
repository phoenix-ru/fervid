//! Decodes HTML entities in text and attribute values.
//!
//! Keeps a mapping back to the original source so spans still line up
//! after a change such as `&amp;` becoming `&`. If newline normalization
//! is enabled, it applies to newlines in the source, before entity decoding.

use std::{borrow::Cow, ops::Range};

use swc_html_utils::HTML_ENTITIES;

/// Decode context - whether decoding happens inside HTML attribute value, or elsewhere.
/// The spec dictates different behavior between the two, see below:
/// https://html.spec.whatwg.org/multipage/parsing.html#named-character-reference-state
/// https://html.spec.whatwg.org/multipage/parsing.html#ambiguous-ampersand-state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeContext {
    /// Attribute value - keep a match without `;` literal
    /// when the next byte is `=` or ASCII alphanumeric.
    Attribute,
    /// Ordinary or RCDATA text, no ambiguity rule.
    Text,
}

/// Represents a decode. Contains range in the decoded buffer and the
/// matching range in the original source.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Replacement {
    pub decoded: Range<usize>,
    pub original: Range<usize>,
}

/// Decoded text with a mapping back to the original source
pub(crate) struct Decoded<'s> {
    value: Cow<'s, str>,
    /// Where this value starts in the original source
    source_start: usize,
    replacements: Vec<Replacement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnchangedRun {
    start: usize,
    end: usize,
    original_start: usize,
}

impl UnchangedRun {
    fn map(self, at: usize) -> usize {
        self.original_start + (at - self.start)
    }

    fn map_span(self, lo: usize, hi: usize) -> Option<Range<usize>> {
        (self.start <= lo && hi <= self.end).then(|| self.map(lo)..self.map(hi))
    }
}

impl<'s> Decoded<'s> {
    pub fn new_borrowed(raw: &'s str, range: Range<usize>) -> Option<Decoded<'s>> {
        let source_start = range.start;
        Some(Decoded {
            value: Cow::Borrowed(raw.get(range)?),
            source_start,
            replacements: vec![],
        })
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Fast path: nothing was actually replaced.
    pub fn is_borrowed(&self) -> bool {
        matches!(self.value, Cow::Borrowed(_))
    }

    /// Maps a span START from decoded bytes back to source bytes.
    /// If it lands inside a replacement, use the start of the replaced text.
    pub fn map_start(&self, at: usize) -> usize {
        debug_assert!(at <= self.value.len(), "decoded position out of bounds");
        let mut passed: Option<&Replacement> = None;
        for record in &self.replacements {
            if at < record.decoded.start {
                break;
            }
            if at < record.decoded.end {
                return record.original.start;
            }
            passed = Some(record);
        }
        // Map unchanged text from the last replacement or the start of the range
        match passed {
            None => self.source_start + at,
            Some(past) => past.original.end + (at - past.decoded.end),
        }
    }

    /// Maps a span END from decoded bytes back to source bytes.
    /// If it lands inside a replacement, use the end of the replaced text.
    pub fn map_end(&self, at: usize) -> usize {
        debug_assert!(at <= self.value.len(), "decoded position out of bounds");
        let mut passed: Option<&Replacement> = None;
        for record in &self.replacements {
            if at <= record.decoded.start {
                break;
            }
            if at <= record.decoded.end {
                return record.original.end;
            }
            passed = Some(record);
        }
        match passed {
            None => self.source_start + at,
            Some(past) => past.original.end + (at - past.decoded.end),
        }
    }

    /// Maps a span from decoded bytes back to source bytes.
    /// Reuse the cache across spans of the same value and reset it to `None` for a new value.
    pub(crate) fn map_span(
        &self,
        lo: usize,
        hi: usize,
        cached_run: &mut Option<UnchangedRun>,
    ) -> Range<usize> {
        debug_assert!(lo <= self.value.len() && hi <= self.value.len());
        if lo > hi {
            return self.map_start(lo)..self.map_end(hi);
        }
        if let Some(mapped) = cached_run.and_then(|run| run.map_span(lo, hi)) {
            return mapped;
        }

        let mut run = UnchangedRun {
            start: 0,
            end: self.value.len(),
            original_start: self.source_start,
        };
        let mut mapped_start = None;
        // TODO Use binary tree for offset lookups
        for record in &self.replacements {
            run.end = record.decoded.start;
            if hi <= run.end {
                break;
            }
            if mapped_start.is_none() && lo < record.decoded.end {
                mapped_start = Some(if lo <= run.end {
                    run.map(lo)
                } else {
                    record.original.start
                });
            }
            if hi <= record.decoded.end {
                // Keep an empty span at the end of the replacement empty
                return mapped_start.unwrap_or(record.original.end)..record.original.end;
            }
            run = UnchangedRun {
                start: record.decoded.end,
                end: self.value.len(),
                original_start: record.original.end,
            };
        }

        if let Some(start) = mapped_start {
            start..run.map(hi)
        } else {
            *cached_run = Some(run);
            run.map(lo)..run.map(hi)
        }
    }
}

/// Decodes HTML entities in the source range, such as `&amp;` to `&`.
/// With `normalize_newlines`, `"\r\n"` and `"\r"` become `"\n"`.
/// Returns `None` if the byte range is invalid.
pub(crate) fn decode_run<'s>(
    src: &'s str,
    range: Range<usize>,
    context: DecodeContext,
    normalize_newlines: bool,
) -> Option<Decoded<'s>> {
    let raw = src.get(range.clone())?;
    let bytes = raw.as_bytes();

    let mut out = Replacing {
        raw,
        source_start: range.start,
        // Allocate only when the text changes
        buffer: None,
        copied: 0,
        replacements: Vec::new(),
    };
    let mut at = 0usize;

    // Scan for entities and CR in one pass
    while let Some(rel) = bytes
        .get(at..)
        .and_then(|rest| rest.iter().position(|byte| *byte == b'&' || *byte == b'\r'))
    {
        let pos = at + rel;
        if bytes.get(pos) == Some(&b'\r') {
            if !normalize_newlines {
                at = pos + 1;
                continue;
            }
            let consumed = if bytes.get(pos + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            out.push(pos, consumed, ReplacementText::Char('\n'), 1)?;
            at = pos + consumed;
            continue;
        }
        let Some((consumed, reference)) = parse_reference(bytes, pos, context) else {
            // Leave the `&` as text
            at = pos + 1;
            continue;
        };
        let decoded_len = reference.len();
        out.push(pos, consumed, reference.into_text(), decoded_len)?;
        at = pos + consumed;
    }

    let value = match out.buffer {
        Some(mut buf) => {
            buf.push_str(raw.get(out.copied..)?);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(raw),
    };
    Some(Decoded {
        value,
        source_start: range.start,
        replacements: out.replacements,
    })
}

/// Text to insert in place of a source range
enum ReplacementText<'a> {
    Str(&'a str),
    Char(char),
}

impl ReplacementText<'_> {
    fn push_to(self, buf: &mut String) {
        match self {
            ReplacementText::Str(text) => buf.push_str(text),
            ReplacementText::Char(ch) => buf.push(ch),
        }
    }
}

/// Builds the decoded text and tracks which source ranges changed
struct Replacing<'s> {
    raw: &'s str,
    source_start: usize,
    buffer: Option<String>,
    copied: usize,
    replacements: Vec<Replacement>,
}

impl Replacing<'_> {
    /// Copies the unchanged text before the replacement, then adds and records the replacement
    fn push(
        &mut self,
        pos: usize,
        consumed: usize,
        text: ReplacementText<'_>,
        decoded_len: usize,
    ) -> Option<()> {
        debug_assert!(self.copied <= pos && pos + consumed <= self.raw.len());
        let gap = self.raw.get(self.copied..pos)?;
        let mut buf = self
            .buffer
            .take()
            .unwrap_or_else(|| String::with_capacity(self.raw.len()));
        buf.push_str(gap);
        text.push_to(&mut buf);
        self.copied = pos + consumed;
        self.replacements.push(Replacement {
            decoded: buf.len() - decoded_len..buf.len(),
            original: self.source_start + pos..self.source_start + pos + consumed,
        });
        self.buffer = Some(buf);
        Some(())
    }
}

/// The decoded value of an HTML reference
enum Reference {
    /// A named reference can decode to two characters
    Named(&'static str),
    Codepoint(char),
}

impl Reference {
    fn into_text(self) -> ReplacementText<'static> {
        match self {
            Reference::Named(text) => ReplacementText::Str(text),
            Reference::Codepoint(ch) => ReplacementText::Char(ch),
        }
    }

    fn len(&self) -> usize {
        match self {
            Reference::Named(text) => text.len(),
            Reference::Codepoint(ch) => ch.len_utf8(),
        }
    }
}

/// Length of the longest entity name, `CounterClockwiseContourIntegral`, without `&` or `;`
const MAX_NAMED_NAME: usize = 31;

/// Parses a reference starting at `&`.
/// Returns its source byte count (including `&`) and decoded value, or `None` if `&` stays as text.
fn parse_reference(bytes: &[u8], at: usize, context: DecodeContext) -> Option<(usize, Reference)> {
    match bytes.get(at + 1) {
        // `&` followed by anything but an alphanumeric or `#` is literal.
        Some(b'#') => parse_numeric(bytes, at),
        Some(byte) if byte.is_ascii_alphanumeric() => parse_named(bytes, at, context),
        _ => None,
    }
}

fn parse_named(bytes: &[u8], at: usize, context: DecodeContext) -> Option<(usize, Reference)> {
    let run_start = at + 1;
    // Stop scanning at the longest entity name
    let mut name_len = 0;
    while name_len < MAX_NAMED_NAME
        && bytes
            .get(run_start + name_len)
            .is_some_and(u8::is_ascii_alphanumeric)
    {
        name_len += 1;
    }
    if name_len == 0 {
        return None;
    }
    let name_end = run_start + name_len;

    // Try the full name with `;` first
    if bytes.get(name_end) == Some(&b';')
        && let Some(entity) = lookup_entity(bytes, at, name_end + 1)
    {
        return Some((name_end + 1 - at, Reference::Named(&entity.characters)));
    }
    // Then try names without `;`, longest first
    for cut in (1..=name_len).rev() {
        if let Some(entity) = lookup_entity(bytes, at, run_start + cut) {
            // cspell:disable-next-line
            // Leave `&amp=x` and `&ampx` as text in attributes
            let next = bytes.get(run_start + cut);
            if context == DecodeContext::Attribute
                && next.is_some_and(|byte| *byte == b'=' || byte.is_ascii_alphanumeric())
            {
                return None;
            }
            return Some((run_start + cut - at, Reference::Named(&entity.characters)));
        }
    }
    None
}

/// Looks up a named reference, including `&` and any trailing `;`
fn lookup_entity(bytes: &[u8], from: usize, to: usize) -> Option<&'static swc_html_utils::Entity> {
    let key = std::str::from_utf8(bytes.get(from..to)?).ok()?;
    HTML_ENTITIES.get(key)
}

fn parse_numeric(bytes: &[u8], at: usize) -> Option<(usize, Reference)> {
    let hex = matches!(bytes.get(at + 2), Some(b'x') | Some(b'X'));
    let radix = if hex { 16 } else { 10 };
    let digits_start = if hex { at + 3 } else { at + 2 };
    let mut cursor = digits_start;
    let mut value: u32 = 0;
    while let Some(digit) = bytes
        .get(cursor)
        .and_then(|byte| (*byte as char).to_digit(radix))
    {
        value = value.saturating_mul(radix).saturating_add(digit);
        cursor += 1;
    }
    if cursor == digits_start {
        return None;
    }
    // Numeric references can omit `;`, even in attributes
    let has_semicolon = bytes.get(cursor) == Some(&b';');
    let consumed = if has_semicolon {
        cursor + 1 - at
    } else {
        cursor - at
    };
    Some((consumed, Reference::Codepoint(numeric_codepoint(value))))
}

/// Applies HTML's rules for numeric references.
/// Zero, surrogates and out-of-range values become `U+FFFD`.
fn numeric_codepoint(value: u32) -> char {
    const REPLACEMENT: char = '\u{FFFD}';
    match value {
        0 => REPLACEMENT,
        0x80..=0x9F => {
            debug_assert!(((value - 0x80) as usize) < C1_REPLACEMENTS.len());
            C1_REPLACEMENTS
                .get((value - 0x80) as usize)
                .copied()
                .unwrap_or(REPLACEMENT)
        }
        0xD800..=0xDFFF => REPLACEMENT,
        _ => char::from_u32(value).unwrap_or(REPLACEMENT),
    }
}

/// HTML's Windows-1252 mapping for `0x80..=0x9F`.
/// Undefined entries keep their original code point.
const C1_REPLACEMENTS: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_span_map_expansion_contraction_and_adjacency() {
        // Spec section 5 example (local coordinates): at source byte 0,
        // `a &amp;&amp; b` occupies `[0,14)`. Give the decoder `a && b`:
        // its `b` at `[5,6)` maps to `[13,14)`; its `&&` at `[2,4)` maps
        // to `[2,12)` across BOTH entities.
        let source = "a &amp;&amp; b";
        let decoded =
            decode_run(source, 0..source.len(), DecodeContext::Text, false).expect("valid range");
        assert_eq!(decoded.as_str(), "a && b");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[
                Replacement {
                    decoded: 2..3,
                    original: 2..7
                },
                Replacement {
                    decoded: 3..4,
                    original: 7..12
                },
            ]
        );
        assert_eq!((decoded.map_start(5), decoded.map_end(6)), (13, 14));
        assert_eq!((decoded.map_start(2), decoded.map_end(4)), (2, 12));
        // Positions outside replacements stay identity
        assert_eq!((decoded.map_start(0), decoded.map_end(1)), (0, 1));
        assert_eq!((decoded.map_start(4), decoded.map_end(5)), (12, 13));
        // End bias: a span ending exactly at the first entity's decoded
        // end covers the whole original entity
        assert_eq!((decoded.map_start(2), decoded.map_end(3)), (2, 7));

        // UTF-8 expansion (`&#9786;` -> 3 bytes), contraction (`&lt;`),
        // adjacent entities as one mapped span, and one record carrying
        // a two-code-point reference.
        let source = "&#9786;&lt;&gt;&NotEqualTilde;";
        let decoded =
            decode_run(source, 0..source.len(), DecodeContext::Text, false).expect("valid range");
        assert_eq!(decoded.as_str(), "\u{263A}<>\u{2242}\u{338}");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[
                Replacement {
                    decoded: 0..3,
                    original: 0..7
                },
                Replacement {
                    decoded: 3..4,
                    original: 7..11
                },
                Replacement {
                    decoded: 4..5,
                    original: 11..15
                },
                Replacement {
                    decoded: 5..10,
                    original: 15..30
                },
            ]
        );
        // `<>` as one decoded span maps across both original entities
        assert_eq!((decoded.map_start(3), decoded.map_end(5)), (7, 15));
        // The two code points share one original reference
        assert_eq!((decoded.map_start(5), decoded.map_end(10)), (15, 30));
    }

    // Fervid extra: decoder maps must work inside a file, not just byte zero
    #[test]
    fn review_decoder_map_nonzero_source_range() {
        let source = "prefix:a &amp;&amp; b";
        let decoded = decode_run(source, 7..source.len(), DecodeContext::Text, false)
            .expect("valid file range");
        assert_eq!(decoded.as_str(), "a && b");
        assert_eq!((decoded.map_start(0), decoded.map_end(1)), (7, 8));
        assert_eq!((decoded.map_start(5), decoded.map_end(6)), (20, 21));
    }

    #[test]
    fn decoder_borrows_unchanged_ampersands_and_unknown_refs() {
        // Ordinary `&&`, a lone `&`, unknown named references and digit-
        // less numeric candidates change nothing: borrowed, no records.
        for source in ["a && b", "x & y", "&unknownname;", "&# nope and &#x nope"] {
            let decoded = decode_run(source, 0..source.len(), DecodeContext::Text, false)
                .expect("valid range");
            assert!(decoded.is_borrowed(), "{source} must stay borrowed");
            assert!(decoded.replacements.is_empty(), "{source}");
            assert_eq!(decoded.as_str(), source);
        }
    }

    #[test]
    fn ambiguous_named_reference_differs_by_context() {
        // Attribute context: `&amp` is not consumed when `=` follows, so
        // the value stays literal and borrowed.
        let source = "&amp=x";
        let attribute = decode_run(source, 0..source.len(), DecodeContext::Attribute, false)
            .expect("valid range");
        assert_eq!(attribute.as_str(), "&amp=x");
        assert!(attribute.is_borrowed());
        // Text context: no ambiguity rule, the reference decodes.
        let text =
            decode_run(source, 0..source.len(), DecodeContext::Text, false).expect("valid range");
        assert_eq!(text.as_str(), "&=x");
        assert_eq!(
            text.replacements.as_slice(),
            &[Replacement {
                decoded: 0..1,
                original: 0..4
            }]
        );
        // With the semicolon the match is unambiguous in both contexts.
        let source = "&amp;=x";
        for context in [DecodeContext::Attribute, DecodeContext::Text] {
            let decoded = decode_run(source, 0..source.len(), context, false).expect("valid");
            assert_eq!(decoded.as_str(), "&=x", "{context:?}");
        }
    }

    #[test]
    fn numeric_references_semicolon_optional_and_invalid_values() {
        // Optional semicolon decodes; invalid scalars and out-of-range
        // values become U+FFFD; the C1 range applies the Windows-1252
        // overrides, with unmapped slots keeping their own code point.
        let cases = [
            ("&#38 rest", "& rest"),
            ("&#x263A", "\u{263A}"),
            ("&#0;", "\u{FFFD}"),
            ("&#xD800;", "\u{FFFD}"),
            ("&#x110000;", "\u{FFFD}"),
            ("&#x80;", "\u{20AC}"),
            ("&#x81;", "\u{0081}"),
            ("&#59;=x", ";=x"),
        ];
        for (source, want) in cases {
            let decoded = decode_run(source, 0..source.len(), DecodeContext::Text, false)
                .expect("valid range");
            assert_eq!(decoded.as_str(), want, "{source}");
        }
        // Digit-less numeric candidates stay literal and borrowed
        let decoded = decode_run("a &# b &#x c", 0..11, DecodeContext::Text, false).expect("ok");
        assert!(decoded.is_borrowed());
    }

    #[test]
    fn newline_policy_folds_physical_cr_before_decoding() {
        // Physical CRLF/CR fold to LF first; the CR produced by `&#13;`
        // is decoded content and is never renormalized again. Every
        // record addresses the RAW source bytes: no normalized
        // intermediate exists.
        let source = "a\r\nb\rc&#13;";
        let decoded =
            decode_run(source, 0..source.len(), DecodeContext::Text, true).expect("valid range");
        assert_eq!(decoded.as_str(), "a\nb\nc\u{000D}");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[
                // CRLF at raw [1,3)
                Replacement {
                    decoded: 1..2,
                    original: 1..3
                },
                // lone CR at raw [4,5)
                Replacement {
                    decoded: 3..4,
                    original: 4..5
                },
                // `&#13;` decodes to a CR that stays content, unfolded
                Replacement {
                    decoded: 5..6,
                    original: 6..11
                },
            ]
        );
        // Map round-trips through raw positions
        assert_eq!((decoded.map_start(0), decoded.map_end(1)), (0, 1));
        assert_eq!((decoded.map_start(1), decoded.map_end(2)), (1, 3));
        assert_eq!(decoded.map_start(6), 11);

        // Policy off: physical newlines stay as-is; decoding still runs
        let decoded =
            decode_run(source, 0..source.len(), DecodeContext::Text, false).expect("valid range");
        assert_eq!(decoded.as_str(), "a\r\nb\rc\u{000D}");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[Replacement {
                decoded: 6..7,
                original: 6..11
            }]
        );

        // Newline-only folding (no entities) owns the copy once
        let decoded = decode_run("a\r\nb", 0..4, DecodeContext::Text, true).expect("ok");
        assert_eq!(decoded.as_str(), "a\nb");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[Replacement {
                decoded: 1..2,
                original: 1..3
            }]
        );
    }

    #[test]
    fn fused_maps_at_nonzero_range_mix_crlf_and_entities() {
        // Nonzero file range: unchanged prefix/tail map through the
        // range start, CRLF and entity records interleave at RAW bytes.
        let source = "prefix:line1\r\na&copy;tail";
        let decoded = decode_run(source, 7..source.len(), DecodeContext::Text, true)
            .expect("valid file range");
        assert_eq!(decoded.as_str(), "line1\na\u{00A9}tail");
        assert_eq!(
            decoded.replacements.as_slice(),
            &[
                Replacement {
                    decoded: 5..6,
                    original: 12..14
                },
                Replacement {
                    decoded: 7..9,
                    original: 15..21
                },
            ]
        );
        // Unchanged prefix position maps at the range start, not 0
        assert_eq!((decoded.map_start(0), decoded.map_end(5)), (7, 12));
        // Inside the CRLF record: raw start, raw end bias
        assert_eq!((decoded.map_start(5), decoded.map_end(6)), (12, 14));
        // `a` between the records: end-delta from the newline record
        assert_eq!((decoded.map_start(6), decoded.map_end(7)), (14, 15));
        // Inside the two-code-point entity
        assert_eq!((decoded.map_start(7), decoded.map_end(9)), (15, 21));
        // Unchanged tail after all records: last original end + offset
        assert_eq!((decoded.map_start(9), decoded.map_end(13)), (21, 25));

        // Unchanged range at nonzero start: no records, pure base shift
        let decoded = decode_run("prefix:a && b", 7..13, DecodeContext::Text, true).expect("ok");
        assert!(decoded.is_borrowed());
        assert!(decoded.replacements.is_empty());
        assert_eq!((decoded.map_start(0), decoded.map_end(6)), (7, 13));
    }

    #[test]
    fn span_cache_reuses_only_an_unchanged_run() {
        let source = "prefix:a&amp;&NotEqualTilde;xy&#98;z";
        let decoded = decode_run(source, 7..source.len(), DecodeContext::Attribute, false)
            .expect("valid decode range");
        let mut cache = None;
        let xy = source.find("xy").expect("unchanged run");

        assert_eq!(decoded.map_span(7, 9, &mut cache), xy..xy + 2);
        let run = cache.expect("whole unchanged run cached");
        assert_eq!(run.map_span(8, 9), Some(xy + 1..xy + 2));
        assert_eq!(decoded.map_span(8, 9, &mut cache), xy + 1..xy + 2);
        assert_eq!(run.map_span(9, 9), Some(xy + 2..xy + 2));
        assert_eq!(run.map_span(6, 8), None);
        assert_eq!(run.map_span(8, 10), None);
        assert_eq!(
            decoded.map_span(8, 10, &mut cache),
            xy + 1..source.len() - 1
        );
        assert_eq!(cache, Some(run));

        // Compare with separate endpoint lookups, with and without a cached run
        for lo in 0..=decoded.as_str().len() {
            for hi in lo..=decoded.as_str().len() {
                let expected = decoded.map_start(lo)..decoded.map_end(hi);
                assert_eq!(decoded.map_span(lo, hi, &mut None), expected);
                assert_eq!(decoded.map_span(lo, hi, &mut cache), expected);
            }
        }
    }
}
