use std::ops::Range;

use fervid_core::{
    AttributeOrBinding, DirectiveArgumentSpans, DirectiveSpans, DirectiveValueSpans, FervidAtom,
    StaticStr, StrOrExpr, VueDirectives,
};
use swc_core::common::Span;
use swc_core::ecma::ast::Expr;

use crate::decode::DecodeContext;
use crate::expression::{BoundedFailure, BoundedParse, js_trim};
use crate::structs::{DirectiveKind, ParseResult};
use crate::structs::{LocatedAttribute, SfcParser};
use crate::{ParseContext, ParseError, ParseErrorKind};

pub(crate) struct ParsedDirectiveName {
    /// What did the prefix parse as
    pub(crate) kind: DirectiveKind,

    /// Absolute range of directive prefix
    pub(crate) range: Range<usize>,

    /// The `.` prefix implies `.prop` (e.g. `.foo` is `:foo.prop`)
    pub(crate) prop_prefix: bool,

    /// Whether the name is a shorthand (i.e. `:` and not `v-bind`)
    is_shorthand: bool,
}

// TODO Cleanup this struct
pub(crate) struct ParsedArgument {
    pub(super) value: StrOrExpr,
    pub(super) spans: DirectiveArgumentSpans,
    end: usize,
    errors: Vec<crate::ParseError>,
}

struct DynamicArgument {
    pub expr: Box<Expr>,
    pub close: usize,
    /// Recovered errors
    pub errors: Vec<crate::ParseError>,
}

/// Boundary failure for one dynamic directive argument.
enum DynamicArgFailure {
    Syntax(Vec<crate::ParseError>),
    /// The expression is not followed by a `]` token inside the bounded
    /// attribute name: no grammar-owned boundary exists
    NoBoundary,
}

pub(crate) enum ParsedDirectiveExpr {
    Valid(Box<Expr>),
    Empty,
    Invalid,
}

impl SfcParser<'_> {
    /// Parses located attributes as either regular attributes or directives.
    /// This must only run when the element is NOT `v-pre`-suppressed.
    /// When it is, use [Cursor::parse_regular_attrs]
    pub(crate) fn parse_attrs_and_directives(
        &mut self,
        located: &[LocatedAttribute],
    ) -> ParseResult<(Vec<AttributeOrBinding>, Option<Box<VueDirectives>>)> {
        let mut bindings = Vec::with_capacity(located.len());
        let mut directives = None;
        for attr in located {
            if !self.try_parse_directive(attr, &mut bindings, &mut directives)? {
                bindings.push(self.regular_binding(attr)?);
            }
        }
        Ok((bindings, directives))
    }

    pub(super) fn try_parse_directive(
        &mut self,
        attr: &LocatedAttribute,
        out: &mut Vec<AttributeOrBinding>,
        directives: &mut Option<Box<VueDirectives>>,
    ) -> ParseResult<bool> {
        let abs_offset = attr.name.start;
        let bytes = self
            .slice_or_error(attr.name.start, attr.name.end)?
            .as_bytes();

        // Parse directive prefix and name (e.g. `:foo`, `v-foo`, etc.)
        let Some(parsed_directive_name) = parse_directive_name(bytes, abs_offset) else {
            return Ok(false);
        };

        // Figure out ranges
        let name_end = parsed_directive_name.range.end;
        let name_end_rel = name_end - abs_offset;
        let skip_separator =
            if !parsed_directive_name.is_shorthand && bytes.get(name_end_rel) == Some(&b':') {
                1
            } else {
                0
            };
        let argument_start = name_end + skip_separator;
        let argument_start_rel = name_end_rel + skip_separator;

        let outer_span = self.to_swc_span(attr.whole.start, attr.whole.end);

        // Parse argument
        let (argument, modifiers_start) = match bytes.get(argument_start_rel) {
            // No argument. Keep a leading dot for parsing modifiers
            None | Some(b'.') => (None, argument_start),

            // Some content left inside HTML attribute name,
            // it's not a `.`, try parsing it as a directive argument
            Some(_) => match self.parse_directive_argument(
                &parsed_directive_name.kind,
                argument_start..attr.name.end,
            )? {
                Ok(mut argument) => {
                    if !argument.errors.is_empty() {
                        self.report_inner_errors(
                            ParseContext::DirectiveArgument(parsed_directive_name.kind.clone()),
                            outer_span,
                            Some(argument.spans.content),
                            std::mem::take(&mut argument.errors),
                        );
                    }
                    let end = argument.end;
                    (Some(argument), end)
                }
                Err(failure) => {
                    let inner_span = self.to_swc_span(argument_start + 1, attr.name.end);
                    let errors = match failure {
                        DynamicArgFailure::Syntax(errors) => errors,
                        DynamicArgFailure::NoBoundary => vec![self.error_at(
                            ParseErrorKind::DirectiveSyntaxDynamicArgument,
                            attr.name.end,
                            attr.name.end,
                        )],
                    };
                    self.report_inner_errors(
                        ParseContext::DirectiveArgument(parsed_directive_name.kind.clone()),
                        outer_span,
                        Some(inner_span),
                        errors,
                    );
                    // This attribute was handled (even though with an error),
                    // so don't fall back to a regular binding.
                    return Ok(true);
                }
            },
        };

        let rest = self.slice_or_error(modifiers_start, attr.name.end)?;
        let modifiers = match split_modifiers(rest.as_bytes(), modifiers_start) {
            Ok(modifiers) => modifiers,
            Err((kind, at)) => {
                self.report_inner_errors(
                    ParseContext::DirectiveModifier(parsed_directive_name.kind.clone()),
                    outer_span,
                    Some(self.to_swc_span(modifiers_start, attr.name.end)),
                    [self.error_at(kind, at, at)],
                );

                return Ok(true);
            }
        };

        /// The duplicate directive check happens after fully building the directive,
        /// so that we can report errors even if we reject the directive in the end.
        macro_rules! insert_non_duplicate_dir {
            ($name: ident, $value: expr) => {
                let directives = directives.get_or_insert_default();
                if directives.$name.is_none() {
                    directives.$name = $value;
                } else {
                    self.report_duplicate_directive(attr);
                }
            };
        }

        /// Handle simple directives the same way (e.g. v-if)
        macro_rules! insert_simple {
            ($field:ident) => {{
                let value = self.parse_simple_directive(
                    attr,
                    parsed_directive_name.kind,
                    argument.as_ref(),
                    &modifiers,
                )?;
                insert_non_duplicate_dir!($field, value);
                return Ok(true);
            }};
        }

        /// Handle "marker-only" directives the same way (e.g. v-once)
        macro_rules! insert_marker {
            ($field:ident) => {{
                let marker = self.parse_name_only_directive(
                    attr,
                    parsed_directive_name.kind,
                    parsed_directive_name.range,
                    argument.as_ref(),
                    &modifiers,
                );
                insert_non_duplicate_dir!($field, Some(marker));
                return Ok(true);
            }};
        }

        // Build and push directive.
        let built = match parsed_directive_name.kind {
            DirectiveKind::Bind => {
                self.parse_v_bind(attr, &parsed_directive_name, argument, &modifiers)?
            }
            DirectiveKind::On => {
                self.parse_v_on(attr, &parsed_directive_name, argument, &modifiers)?
            }

            DirectiveKind::For => {
                let v_for = self.parse_v_for(attr, &parsed_directive_name, argument, &modifiers)?;
                insert_non_duplicate_dir!(v_for, v_for);

                return Ok(true);
            }

            DirectiveKind::Cloak => insert_marker!(v_cloak),
            DirectiveKind::Else => insert_marker!(v_else),
            DirectiveKind::ElseIf => insert_simple!(v_else_if),
            DirectiveKind::Html => insert_simple!(v_html),
            DirectiveKind::If => insert_simple!(v_if),
            DirectiveKind::Memo => insert_simple!(v_memo),
            DirectiveKind::Model => {
                let v_model =
                    self.parse_v_model(attr, &parsed_directive_name, argument, &modifiers)?;
                if let Some(v_model) = v_model {
                    let directives = directives.get_or_insert_default();
                    directives.v_model.push(v_model);
                }
                return Ok(true);
            }
            DirectiveKind::Once => insert_marker!(v_once),
            DirectiveKind::Pre => {
                // Only the exact attribute name can activate v-pre in the start-tag pass
                self.parse_name_only_directive(
                    attr,
                    DirectiveKind::Pre,
                    parsed_directive_name.range,
                    argument.as_ref(),
                    &modifiers,
                );
                return Ok(true);
            }
            DirectiveKind::Show => insert_simple!(v_show),
            DirectiveKind::Slot => {
                let v_slot =
                    self.build_v_slot(attr, &parsed_directive_name, argument, &modifiers)?;
                insert_non_duplicate_dir!(v_slot, v_slot);
                return Ok(true);
            }
            DirectiveKind::Text => insert_simple!(v_text),
            DirectiveKind::Custom => {
                if let Some(custom_dir) =
                    self.parse_custom_directive(attr, &parsed_directive_name, argument, &modifiers)?
                {
                    let directives = directives.get_or_insert_default();
                    directives.custom.push(custom_dir);
                }
                return Ok(true);
            }
        };

        if let Some(value) = built {
            out.push(value);
        }

        Ok(true)
    }

    /// Parses the directive argument, supporting static (`:foo`) and
    /// dynamic (`:[foo]`) arguments.
    fn parse_directive_argument(
        &self,
        kind: &DirectiveKind,
        bounds: Range<usize>,
    ) -> ParseResult<Result<ParsedArgument, DynamicArgFailure>> {
        // The caller ensures that at least 1 byte is there
        let start = bounds.start;
        let raw = self.slice_or_error(start, bounds.end)?;

        let (value, content_start, content_end, end, errors) = if raw.starts_with('[') {
            // Starts with `[` - this is a dynamic argument
            let DynamicArgument {
                expr,
                close,
                errors,
            } = match self.parse_dynamic_argument(start + 1..bounds.end)? {
                Ok(argument) => argument,
                Err(failure) => return Ok(Err(failure)),
            };

            (StrOrExpr::Expr(expr), start + 1, close, close + 1, errors)
        } else {
            let name = if matches!(kind, DirectiveKind::Slot) {
                // `#item.name` is the whole static slot name
                raw
            } else {
                raw.split_once('.').map_or(raw, |(name, _)| name)
            };

            debug_assert!(
                !name.is_empty(),
                "Name cannot be empty here: {}..{}",
                bounds.start,
                bounds.end
            );

            let end = start + name.len();
            let value = StrOrExpr::Str(StaticStr {
                value: FervidAtom::from(name),
                span: self.to_swc_span(start, end),
            });
            (value, start, end, end, Vec::new())
        };

        Ok(Ok(ParsedArgument {
            value,
            spans: DirectiveArgumentSpans {
                outer: self.to_swc_span(start, end),
                content: self.to_swc_span(content_start, content_end),
            },
            end,
            errors,
        }))
    }

    /// Parses a dynamic directive argument (`:[...]`).
    ///
    /// `content` starts from right after `[` and goes all the way to the end of the HTML-bounded
    /// attribute NAME (i.e. till `=`).
    ///
    /// Tricky characters like:
    ///   `>` (`foo>bar`),
    ///   `]` (`foo[bar].baz`),
    ///   array literals and strings (`'a]b'`)
    /// are consumed by the SWC expr parser.
    ///
    /// Only a `]` token left after the complete expression can close the dynamic argument.
    ///
    /// Content inside a dynamic argument is not decoded as HTML spec does not support it:
    /// https://html.spec.whatwg.org/multipage/parsing.html#attribute-name-state
    ///
    /// Quotes and spaces are also not supported (they don't make it to this helper
    /// in the first place):
    /// https://github.com/vuejs/rfcs/blob/master/active-rfcs/0003-dynamic-directive-arguments.md#constraints-on-expressions
    fn parse_dynamic_argument(
        &self,
        content: Range<usize>,
    ) -> ParseResult<Result<DynamicArgument, DynamicArgFailure>> {
        Ok(match self.parse_expr_bounded(content, None)? {
            // Parsing succeeded, and `]` was the tail
            Ok(BoundedParse {
                expr,
                tail: Some((at, true)),
                errors,
                ..
            }) => Ok(DynamicArgument {
                expr,
                close: at,
                errors,
            }),

            // Explicit unrecoverable error
            Err(BoundedFailure::Syntax { errors, .. }) => Err(DynamicArgFailure::Syntax(errors)),

            // Recoverable errors, but the tail was not correct - errors take precedence
            Ok(BoundedParse { errors, .. }) if !errors.is_empty() => {
                Err(DynamicArgFailure::Syntax(errors))
            }

            // Leftover token that is not `]`, or Eof with no `]` in the name
            Ok(_) | Err(BoundedFailure::Empty) => Err(DynamicArgFailure::NoBoundary),
        })
    }

    /// Get the trimmed value and corresponding spans
    pub(crate) fn directive_value(
        &self,
        attr: &LocatedAttribute,
    ) -> Option<(Range<usize>, DirectiveValueSpans)> {
        let content = attr.value_content.as_ref()?;
        let trimmed = js_trim(self.src, content.clone());
        let content_span = self.to_swc_span(content.start, content.end);
        let source = DirectiveValueSpans {
            syntax: attr.value_outer.as_ref().map_or(content_span, |range| {
                self.to_swc_span(range.start, range.end)
            }),
            content: content_span,
            trimmed: self.to_swc_span(trimmed.start, trimmed.end),
        };
        Some((trimmed, source))
    }

    /// Parse the directive expression and handle common errors
    pub(super) fn parse_directive_expr(
        &mut self,
        kind: DirectiveKind,
        outer: Span,
        trimmed: Range<usize>,
        inner: Span,
    ) -> ParseResult<ParsedDirectiveExpr> {
        let (result, errors) = match self
            .parse_expr_bounded(trimmed, Some(DecodeContext::Attribute))?
        {
            // Parsed OK
            Ok(BoundedParse {
                expr,
                tail: None,
                errors,
                ..
            }) => (ParsedDirectiveExpr::Valid(expr), errors),

            // Trailing tokens
            Ok(BoundedParse {
                tail: Some((at, _)),
                mut errors,
                ..
            }) => {
                if errors.is_empty() {
                    errors.push(self.error_at(ParseErrorKind::UnexpectedTrailingTokens, at, at));
                }
                (ParsedDirectiveExpr::Invalid, errors)
            }

            // Parsing failed
            Err(BoundedFailure::Syntax { errors, .. }) => (ParsedDirectiveExpr::Invalid, errors),

            // Nothing was parsed - let caller handle this
            Err(BoundedFailure::Empty) => return Ok(ParsedDirectiveExpr::Empty),
        };

        self.report_inner_errors(
            ParseContext::DirectiveValue(kind),
            outer,
            Some(inner),
            errors,
        );

        Ok(result)
    }

    fn report_duplicate_directive(&mut self, attr: &LocatedAttribute) {
        // TODO Maybe also say what directive kind it is and where it was first seen?
        let attr_name_span = self.to_swc_span(attr.name.start, attr.name.end);
        self.report_error(ParseError {
            kind: ParseErrorKind::DuplicateDirective,
            span: attr_name_span,
            context: Some(ParseContext::Attribute),
            outer_span: Some(self.to_swc_span(attr.whole.start, attr.whole.end)),
            inner_span: Some(attr_name_span),
        });
    }

    /// Warn when the directive has an argument which will be skipped
    pub(crate) fn warn_on_unused_argument(
        &mut self,
        argument: Option<&ParsedArgument>,
        directive_kind: DirectiveKind,
        outer_span: Span,
    ) {
        let Some(argument) = argument else {
            return;
        };

        self.warn(ParseError {
            kind: ParseErrorKind::DirectiveUnsupportedArgument,
            span: argument.spans.outer,
            context: Some(ParseContext::DirectiveArgument(directive_kind)),
            outer_span: Some(outer_span),
            inner_span: Some(argument.spans.outer),
        });
    }

    /// Warn when directive has modifiers which will be skipped
    pub(crate) fn warn_on_unused_modifiers(
        &mut self,
        modifiers: &[Range<usize>],
        directive_kind: DirectiveKind,
        outer_span: Span,
    ) {
        let (Some(first), Some(last)) = (modifiers.first(), modifiers.last()) else {
            return;
        };

        // Subtract 1 here for the first modifier `.`
        let inner_span = self.to_swc_span(first.start - 1, last.end);

        self.warn(ParseError {
            kind: ParseErrorKind::DirectiveUnsupportedModifiers,
            span: inner_span,
            context: Some(ParseContext::DirectiveModifier(directive_kind)),
            outer_span: Some(outer_span),
            inner_span: Some(inner_span),
        });
    }

    pub(crate) fn create_directive_spans(
        &self,
        attr: &LocatedAttribute,
        name: &ParsedDirectiveName,
        argument: Option<&ParsedArgument>,
        modifiers: &[Range<usize>],
        value: Option<DirectiveValueSpans>,
        shorthand_synthetic: bool,
    ) -> DirectiveSpans {
        DirectiveSpans {
            whole: self.to_swc_span(attr.whole.start, attr.whole.end),
            name: self.to_swc_span(attr.name.start, attr.name.end),
            prefix: self.to_swc_span(name.range.start, name.range.end),
            argument: argument.map(|a| a.spans.clone()),
            modifiers: modifiers
                .iter()
                .map(|range| self.to_swc_span(range.start, range.end))
                .collect(),
            value,
            shorthand_synthetic,
        }
    }
}

/// Parses the name of the directive, interpreting the prefix.
/// Every directive starts with a prefix: `@`, `:`, `.`, `#` or `v-`.
/// `None` returned means this is not a directive (i.e. regular attribute).
/// https://vuejs.org/api/built-in-directives.html
fn parse_directive_name(bytes: &[u8], abs_offset: usize) -> Option<ParsedDirectiveName> {
    let mut bytes_iter = bytes.iter();

    let (directive_kind, next_tok_idx, prop_prefix, is_shorthand) = match bytes_iter.next() {
        // E.g. `:foo`
        Some(b':') => (DirectiveKind::Bind, 1, false, true),

        // E.g. `@click`
        Some(b'@') => (DirectiveKind::On, 1, false, true),

        // E.g. `#default`
        Some(b'#') => (DirectiveKind::Slot, 1, false, true),

        // E.g. `.foo` - this is equivalent to `:foo.prop`
        Some(b'.') => (DirectiveKind::Bind, 1, true, true),

        // E.g. `v-foo`, `v-on`, `v-bind`
        Some(b'v') if let Some(b'-') = bytes_iter.next() => {
            // Find argument or modifier separator
            let sep_idx = 2 + bytes_iter
                .position(|b| *b == b':' || *b == b'.')
                .unwrap_or(bytes.len() - 2);

            let directive_kind = match bytes.get(2..sep_idx) {
                // Note: we could provide diagnostic to user since this looks like a directive,
                // but is not (e.g. `v-="foo"`)
                None | Some(b"") => return None,

                Some(b"bind") => DirectiveKind::Bind,
                Some(b"on") => DirectiveKind::On,
                Some(b"model") => DirectiveKind::Model,
                Some(b"slot") => DirectiveKind::Slot,
                Some(b"for") => DirectiveKind::For,
                Some(b"if") => DirectiveKind::If,
                Some(b"else-if") => DirectiveKind::ElseIf,
                Some(b"else") => DirectiveKind::Else,
                Some(b"show") => DirectiveKind::Show,
                Some(b"memo") => DirectiveKind::Memo,
                Some(b"pre") => DirectiveKind::Pre,
                Some(b"html") => DirectiveKind::Html,
                Some(b"text") => DirectiveKind::Text,
                Some(b"once") => DirectiveKind::Once,
                Some(b"cloak") => DirectiveKind::Cloak,
                Some(_) => DirectiveKind::Custom,
            };

            (directive_kind, sep_idx, false, false)
        }

        _ => return None,
    };

    Some(ParsedDirectiveName {
        kind: directive_kind,
        range: abs_offset..(abs_offset + next_tok_idx),
        prop_prefix,
        is_shorthand,
    })
}

/// Splits the modifier region into absolute ranges.
/// Empty segments (`..` or a trailing `.`) are errors.
/// A region that does not start with `.` is also an error (e.g. `:[a]x`).
fn split_modifiers(
    rest: &[u8],
    abs_offset: usize,
) -> Result<Vec<Range<usize>>, (ParseErrorKind, usize)> {
    let mut modifiers = Vec::new();
    let mut at = 0usize;
    while at < rest.len() {
        if rest[at] != b'.' {
            return Err((
                ParseErrorKind::DirectiveSyntaxUnexpectedCharacterAfterDynamicArgument,
                abs_offset + at,
            ));
        }
        at += 1;
        let name_start = at;
        while at < rest.len() && rest[at] != b'.' {
            at += 1;
        }
        if at == name_start {
            return Err((ParseErrorKind::DirectiveSyntaxModifier, abs_offset + at));
        }
        modifiers.push((abs_offset + name_start)..(abs_offset + at));
    }
    Ok(modifiers)
}

#[cfg(test)]
mod tests {
    use fervid_core::AttributeOrBinding;
    use swc_ecma_parser::error::SyntaxError;

    use super::super::test_utils::{at, directive_diags, element, parse, parse_binding_attribute};
    use super::parse_directive_name;
    use crate::{DirectiveKind, ParseErrorKind};

    #[test]
    fn it_parses_regular_attr() {
        test_parse_into_attr("disabled", "true");
        test_parse_into_attr("foo.bar", "true");
        test_parse_into_attr("foo:bar", "true");
        test_parse_into_attr("foo@bar", "true");
        test_parse_into_attr("foo#bar", "true");
        test_parse_into_attr("v.", "true");
    }

    fn test_parse_into_attr(name: &str, value: &str) {
        let source = format!(r#"{name}="{value}""#);
        assert!(matches!(
            parse_binding_attribute(&source),
            Some(AttributeOrBinding::RegularAttribute { name: actual, value: Some(actual_value), span })
                if actual == name && actual_value == value && at(&source, span) == source
        ));
    }

    #[test]
    fn argumentless_forms_and_malformed_suffixes() {
        // Vue accepts argumentless bindings with a value, including bare
        // shorthand and a long-form name followed by a colon.
        for source in [
            "<template><div :=\"h\"/></template>",
            "<template><div :.mod=\"h\"/></template>",
            "<template><div @=\"h\"/></template>",
            "<template><div v-bind:=\"h\"/></template>",
            "<template><div v-on:=\"h\"/></template>",
        ] {
            let outcome = parse(source);
            assert!(
                outcome.diagnostics.is_empty(),
                "{source}: {:?}",
                outcome.diagnostics
            );
            assert!(matches!(
                element(&outcome).starting_tag.attributes.as_slice(),
                [AttributeOrBinding::VBind(_)] | [AttributeOrBinding::VOn(_)]
            ));
        }

        let cases = [
            (
                "<template><div :/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveMissingValue,
            ),
            // Empty dynamic content, and a JS error inside the brackets:
            (
                "<template><div :[=\"h\"/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveSyntaxDynamicArgument,
            ),
            (
                "<template><div :[]=\"h\"/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::TS1109)),
            ),
            // Empty modifier segments are structural errors:
            (
                "<template><div :arg..mod=\"h\"/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveSyntaxModifier,
            ),
            (
                "<template><div :arg.=\"h\"/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveSyntaxModifier,
            ),
            // Bare `v-bind` is the spread form: it needs a VALUE, not an argument
            (
                "<template><div v-bind/></template>",
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveMissingValue,
            ),
        ];
        for (source, directive, what) in cases {
            let outcome = parse(source);
            assert_eq!(
                directive_diags(&outcome),
                vec![(directive, what)],
                "{source}: {:?}",
                outcome.diagnostics
            );
        }
    }

    #[test]
    fn v_pre_two_pass_keeps_directive_looking_names_regular() {
        // The `v-pre` pass runs before directive interpretation: a broken
        // directive-looking attribute is retained verbatim, decoded, and
        // produces no directive diagnostics.
        let source = "<template><div :x=\"broken +\" v-pre/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let [AttributeOrBinding::RegularAttribute { name, value, .. }] = attrs.as_slice() else {
            panic!("{attrs:?}");
        };
        assert_eq!(name, ":x");
        assert_eq!(value.as_deref(), Some("broken +"));
    }

    #[test]
    fn long_directive_names_distinguish_builtins_and_custom_names() {
        for (name, kind) in [
            ("v-if", DirectiveKind::If),
            ("v-custom:b.c", DirectiveKind::Custom),
            // cspell:disable-next-line
            ("v-bindx", DirectiveKind::Custom),
        ] {
            let parsed = parse_directive_name(name.as_bytes(), 0).expect("directive name");
            assert_eq!(parsed.kind, kind, "{name}");
        }
    }
}
