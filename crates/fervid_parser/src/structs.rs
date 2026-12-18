use std::ops::Range;

use fervid_core::{FervidAtom, Namespace, SfcDescriptor, fervid_atom};
use swc_core::common::comments::SingleThreadedComments;
use swc_ecma_parser::{Syntax, TsSyntax};

use crate::ParseError;

pub(crate) type ParseResult<T> = Result<T, ParseError>;

/// SWC `Span`s start from 1
pub(crate) const SOURCE_BASE: u32 = 1;

/// Options for the parse
#[derive(Debug, Clone)]
pub struct SfcParseOptions {
    /// Byte position assigned to the start of the source.
    /// Defaults to 1 because SWC Spans start from 1.
    pub source_base: u32,

    /// Drop empty blocks from the typed descriptor unless they carry `src`.
    pub ignore_empty: bool,

    /// Maximum number of nested elements the parser keeps open in a template.
    /// This is a temporary (I hope) measure to allow recursive descent
    /// visitors to not overflow the program stack.
    /// The parser skips deeper subtrees and reports `DepthLimitExceeded`.
    pub max_depth: u16,

    /// Root namespace for template bodies.
    /// Defaults to HTML.
    pub template_root_ns: Namespace,

    /// Treat the contents of `iframe`, `xmp`, `noembed` and `noframes`
    /// as literal text.
    /// Set to `false` to parse tags and interpolations inside them.
    pub strict_raw: bool,

    /// Convert CR and CRLF in template text and regular attribute values to LF.
    /// Raw text stays unchanged.
    pub normalize_static_newlines: bool,

    /// Opening and closing markers for interpolations.
    /// Defaults to `{{` and `}}`.
    pub interpolation_delimiters: (FervidAtom, FervidAtom),

    /// SWC syntax for template expressions, including interpolations and
    /// directive arguments and values. Defaults to TypeScript.
    pub expression_syntax: Syntax,
}

impl Default for SfcParseOptions {
    fn default() -> Self {
        Self {
            source_base: SOURCE_BASE,
            ignore_empty: true,
            max_depth: 256,
            template_root_ns: Namespace::Html,
            strict_raw: true,
            normalize_static_newlines: true,
            interpolation_delimiters: (fervid_atom!("{{"), fervid_atom!("}}")),
            expression_syntax: Syntax::Typescript(TsSyntax::default()),
        }
    }
}

/// Byte cursor over immutable source. Positions are zero-based UTF-8 byte
/// offsets, half-open ranges. Every scanned delimiter is ASCII and cannot
/// occur inside a UTF-8 continuation byte, so slices at these boundaries
/// are always valid UTF-8.
///
/// Invariant: `pos <= bytes.len()` always holds; all advances clamp to the
/// source length so the cursor never moves past EOF.
pub(crate) struct SfcParser<'s> {
    pub(crate) src: &'s str,
    pub(super) bytes: &'s [u8],
    pub(super) pos: usize,

    /// SWC `BytePos` added to local offsets when building spans.
    /// Normally SOURCE_BASE, i.e. 1
    pub(crate) base: u32,
    pub(crate) options: &'s SfcParseOptions,
    pub(super) errors: Vec<ParseError>,
    pub(super) warnings: Vec<ParseError>,
    pub(super) comments: Vec<SfcRootComment>,
    pub(super) script_comments: Vec<SfcScriptComments>,
    pub(crate) interpolation_comments: Vec<SfcInterpolationComments>,

    /// Performance hint - when interpolation end wasn't found once,
    /// remember where the search started to avoid later searches.
    /// Initially set to usize::MAX, meaning no lookup failures yet.
    pub(super) no_interp_end_from: usize,
}

/// The descriptor, comments, and warnings produced by the parser
#[derive(Debug, Default)]
pub struct ParsedSfc {
    pub descriptor: SfcDescriptor,
    /// Diagnostics which do not block further parsing,
    /// e.g. directive modifiers having no effect
    pub warnings: Vec<ParseError>,
    /// Root level comments
    pub comments: Vec<SfcRootComment>,
    /// SWC comments per parsed script body, in source order
    pub script_comments: Vec<SfcScriptComments>,
    /// Comments grouped by interpolation, in source order
    pub interpolation_comments: Vec<SfcInterpolationComments>,
}

/// The parser found errors. Use the partial result for editor features only.
#[derive(Debug)]
pub struct SfcParseFailure {
    pub partial: Box<ParsedSfc>,
    /// Recoverable errors in reporting order, excluding the stopping error.
    pub diagnostics: Vec<ParseError>,
    /// The stopping error, if scanning did not finish.
    pub stopped_by: Option<ParseError>,
}

/// Comments from one `<script>` block, with positions in the original source
#[derive(Debug)]
pub struct SfcScriptComments {
    pub is_setup: bool,
    /// Script body range the comments belong to
    pub content: Range<usize>,
    pub comments: SingleThreadedComments,
}

/// SWC-collected comments for one interpolation
#[derive(Debug)]
pub struct SfcInterpolationComments {
    /// Interpolation outer range `{{ ... }}` the comments belong to
    pub outer: Range<usize>,
    pub comments: SingleThreadedComments,
}

#[derive(Debug, PartialEq)]
pub struct SfcRootComment {
    pub content: Range<usize>,
    pub whole: Range<usize>,
}

/// Byte ranges for an attribute's name and optional value.
/// A bare attribute has no value range. `a=""` has an empty value range.
#[derive(Debug, PartialEq)]
pub(crate) struct LocatedAttribute {
    /// Whole attribute: first name byte to just after the value
    pub whole: Range<usize>,
    /// Full raw name, including any directive prefix bytes
    pub name: Range<usize>,
    /// Value outer: quoted values include both quotes; unquoted values
    /// equal the content range. `None` only when there is no `=`
    pub value_outer: Option<Range<usize>>,
    /// Inner value content between quotes; empty for `a=""`
    pub value_content: Option<Range<usize>>,
    /// Quote byte for quoted values; `None` for unquoted
    pub value_quote: Option<u8>,
}

/// The kind of a parsed directive.
/// https://vuejs.org/api/built-in-directives.html
#[derive(Debug, Clone, PartialEq)]
pub enum DirectiveKind {
    Bind,
    Cloak,
    For,
    Else,
    ElseIf,
    Html,
    If,
    Memo,
    Model,
    On,
    Once,
    Pre,
    Show,
    Slot,
    Text,
    Custom,
}
