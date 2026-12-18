use fervid_core::Node;
use swc_core::common::{BytePos, Span};

/// Builds an SWC span from source byte offsets and a validated base.
pub(crate) fn swc_span_at(base: u32, from: usize, to: usize) -> Span {
    debug_assert!(from <= to);
    debug_assert!((base as u64 + to as u64) <= u32::MAX as u64);
    Span::new(BytePos(base + from as u32), BytePos(base + to as u32))
}

/// HTML ASCII whitespace
#[inline]
pub fn is_html_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r')
}

/// Bytes that terminate a tag name or an attribute name.
/// E.g. ` ` in `<foo `
#[inline]
pub fn is_tag_name_delimiter(byte: u8) -> bool {
    is_html_ws(byte) || byte == b'/' || byte == b'>'
}

/// Discards or condenses whitespace-only text nodes
pub fn condense_whitespace_gaps(children: &mut Vec<Node>) {
    for index in 0..children.len() {
        let Some(Node::Text(text, _)) = children.get(index) else {
            continue;
        };
        if !text.bytes().all(is_html_ws) {
            continue;
        }

        let left = index.checked_sub(1).and_then(|i| children.get(i));
        let right = children.get(index + 1);
        let discard = match (left, right) {
            (None, _) | (_, None) => true,
            (Some(Node::Element(_)), Some(Node::Element(_))) => {
                memchr::memchr2(b'\r', b'\n', text.as_bytes()).is_some()
            }
            (Some(Node::Element(_)), Some(Node::Comment(..)))
            | (Some(Node::Comment(..)), Some(Node::Element(_) | Node::Comment(..))) => true,
            _ => false,
        };

        if let Some(Node::Text(text, _)) = children.get_mut(index) {
            *text = if discard { "" } else { " " }.into();
        }
    }

    children.retain(|node| !matches!(node, Node::Text(text, _) if text.is_empty()));
}

/// `foo-bar-baz` -> `fooBarBaz`
#[inline]
pub(crate) fn to_camel_case(raw: &str, out: &mut String) {
    for (idx, word) in raw.split('-').enumerate() {
        if idx == 0 {
            out.push_str(word);
            continue;
        }

        let first_char = word.chars().next();
        if let Some(ch) = first_char {
            // Uppercase the first char and append to buf
            for ch_component in ch.to_uppercase() {
                out.push(ch_component);
            }

            // Push the rest of the word
            out.push_str(&word[ch.len_utf8()..]);
        }
    }
}
