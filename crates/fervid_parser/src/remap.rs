use swc_core::{
    common::{
        BytePos, Span,
        comments::{Comment, Comments, SingleThreadedComments},
    },
    ecma::visit::VisitMut,
};

use crate::decode::{Decoded, UnchangedRun};

/// Maps spans from decoded text back to the original source.
/// For example, `a &amp;&amp; b` becomes `a && b` before parsing.
/// The span for `b` still points to `b`, and the span for `&&` covers
/// the full `&amp;&amp;` in the source.
pub struct RemapSpans<'a> {
    decoded: &'a Decoded<'a>,
    base: u32,
    cached_run: Option<UnchangedRun>,
    input_prefix: usize,
}

impl<'a> RemapSpans<'a> {
    pub(crate) fn new(decoded: &'a Decoded<'a>, base: u32) -> Self {
        Self {
            decoded,
            base,
            cached_run: None,
            input_prefix: 0,
        }
    }

    pub(crate) fn with_input_prefix(
        decoded: &'a Decoded<'a>,
        base: u32,
        input_prefix: usize,
    ) -> Self {
        Self {
            decoded,
            base,
            cached_run: None,
            input_prefix,
        }
    }

    pub(crate) fn remap_span(&mut self, span: Span) -> Span {
        let decoded_len = self.decoded.as_str().len();

        let lo = span.lo.0 as usize;
        let hi = span.hi.0 as usize;

        let mapped = if self.input_prefix == 0 {
            self.decoded.map_span(lo, hi, &mut self.cached_run)
        } else {
            let lo = lo.saturating_sub(self.input_prefix).min(decoded_len);
            let hi = hi.saturating_sub(self.input_prefix).min(decoded_len);
            self.decoded.map_span(lo, hi, &mut self.cached_run)
        };

        Span::new(
            BytePos(self.base + mapped.start as u32),
            BytePos(self.base + mapped.end as u32),
        )
    }
}

impl VisitMut for RemapSpans<'_> {
    fn visit_mut_span(&mut self, span: &mut Span) {
        *span = self.remap_span(*span);
    }
}

pub fn remap_error_span(error: &mut crate::ParseError, decoded: &Decoded, base: u32) {
    let mapped = decoded.map_span(
        error.span.lo.0 as usize,
        error.span.hi.0 as usize,
        &mut None,
    );
    error.span.lo = BytePos(base + mapped.start as u32);
    error.span.hi = BytePos(base + mapped.end as u32);
}

/// Remaps the comment storage keys and comment spans together.
pub fn remap_comments(
    comments: SingleThreadedComments,
    decoded: &Decoded,
    base: u32,
) -> SingleThreadedComments {
    let result = SingleThreadedComments::default();
    let (leading, trailing) = comments.take_all();
    let (leading, trailing) = (leading.borrow(), trailing.borrow());
    let mut remap = RemapSpans::new(decoded, base);
    for (pos, list) in leading.iter() {
        let at = BytePos(base + decoded.map_start(pos.0 as usize) as u32);
        let list = list
            .iter()
            .map(|comment| Comment {
                kind: comment.kind,
                span: remap.remap_span(comment.span),
                text: comment.text.clone(),
            })
            .collect();
        result.add_leading_comments(at, list);
    }
    for (pos, list) in trailing.iter() {
        // Trailing keys bias to the replacement end, matching the span rule
        let at = BytePos(base + decoded.map_end(pos.0 as usize) as u32);
        let list = list
            .iter()
            .map(|comment| Comment {
                kind: comment.kind,
                span: remap.remap_span(comment.span),
                text: comment.text.clone(),
            })
            .collect();
        result.add_trailing_comments(at, list);
    }
    result
}
