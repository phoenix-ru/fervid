use std::ops::Range;

use fervid_core::{
    AttributeOrBinding, ConstantTypes, DirectiveArgumentSpans, DirectiveSpans, DirectiveValueSpans,
    FervidAtom, StaticStr, StrOrExpr, VBindDirective, VForDirective, VueDirectives, is_js_space,
};
use swc_core::common::comments::SingleThreadedComments;
use swc_core::common::{BytePos, Span};
use swc_core::ecma::ast::{Expr, Ident};
use swc_core::ecma::visit::VisitMutWith;

use super::v_for::parse_v_for;
use crate::decode::{DecodeContext, decode_run};
use crate::expression::{BoundedFailure, BoundedParse, js_trim};
use crate::remap::{RemapSpans, remap_error_span};
use crate::structs::{DirectiveKind, ParseResult};
use crate::structs::{LocatedAttribute, SfcParser};
use crate::utils::to_camel_case;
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
                let v_for = self.build_for(attr, &parsed_directive_name, argument, &modifiers)?;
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

    // TODO: Move to its own module
    fn parse_v_bind(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<AttributeOrBinding>> {
        let mut is_camel = false;
        let mut is_prop = parsed_name.prop_prefix;
        let mut is_attr = false;
        let outer_span = self.to_swc_span(attr.whole.start, attr.whole.end);
        for modifier in modifiers {
            let name = self.slice_or_error(modifier.start, modifier.end)?;
            let known = match name {
                "camel" => {
                    is_camel = true;
                    true
                }
                "prop" => {
                    is_prop = true;
                    true
                }
                "attr" => {
                    is_attr = true;
                    true
                }
                _ => false,
            };
            let kind = if argument.is_none() {
                // `v-bind.attr` is really unused, regardless if it is known
                ParseErrorKind::VBindUnusedArgumentlessModifier
            } else if !known {
                // Unknown modifier, only the 3 above are supported
                ParseErrorKind::VBindUnknownModifier
            } else {
                continue;
            };
            let modifier_span = self.to_swc_span(modifier.start, modifier.end);
            self.warn(ParseError {
                kind,
                span: modifier_span,
                context: Some(ParseContext::DirectiveModifier(DirectiveKind::Bind)),
                outer_span: Some(outer_span),
                inner_span: Some(modifier_span),
            });
        }

        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );

        let value = match self.directive_value(attr) {
            Some((trimmed, value_spans)) => {
                let value = match self.parse_directive_expr(
                    DirectiveKind::Bind,
                    spans.whole,
                    trimmed,
                    value_spans.trimmed,
                )? {
                    ParsedDirectiveExpr::Valid(expr) => expr,
                    ParsedDirectiveExpr::Invalid => return Ok(None),

                    // Empty value in this branch means e.g. `:foo=""` or `:foo=" &nbsp; "`,
                    // both are missing value and are not accepted
                    ParsedDirectiveExpr::Empty => {
                        self.report_error(ParseError {
                            kind: ParseErrorKind::DirectiveMissingValue,
                            span: value_spans.content,
                            context: Some(ParseContext::DirectiveValue(DirectiveKind::Bind)),
                            outer_span: Some(spans.whole),
                            inner_span: Some(value_spans.content),
                        });
                        return Ok(None);
                    }
                };

                spans.value = Some(value_spans);
                value
            }

            None => {
                let Some(StrOrExpr::Str(arg)) = argument.as_ref().map(|arg| &arg.value) else {
                    if let Some(argument) = &argument {
                        // Bare `:[foo]` is invalid
                        let inner_span = argument.spans.content;
                        self.report_inner_errors(
                            ParseContext::DirectiveArgument(parsed_name.kind.clone()),
                            spans.whole,
                            Some(inner_span),
                            [crate::ParseError::new(
                                ParseErrorKind::DirectiveSyntaxInvalidSameNameArgument,
                                inner_span,
                            )],
                        );
                    } else {
                        // Bare `v-bind` is invalid
                        self.report_inner_errors(
                            ParseContext::DirectiveValue(DirectiveKind::Bind),
                            spans.whole,
                            None,
                            [self.error_at(
                                ParseErrorKind::DirectiveMissingValue,
                                attr.name.end,
                                attr.name.end,
                            )],
                        );
                    }
                    return Ok(None);
                };

                // Shorthand, e.g. `:foo-bar` -> `:foo-bar="fooBar"`
                let mut sym = String::with_capacity(arg.value.len());
                to_camel_case(arg.value.as_str(), &mut sym);
                spans.shorthand_synthetic = true;

                Box::new(Expr::Ident(Ident {
                    span: arg.span,
                    ctxt: Default::default(),
                    sym: FervidAtom::from(sym),
                    optional: false,
                }))
            }
        };

        Ok(Some(AttributeOrBinding::VBind(VBindDirective {
            argument: argument.map(|a| a.value),
            value,
            is_camel,
            is_prop,
            is_attr,
            span: outer_span,
            const_type: ConstantTypes::NotConstant,
            spans: Some(Box::new(spans)),
        })))
    }

    fn build_for(
        &mut self,
        attr: &LocatedAttribute,
        parsed_name: &ParsedDirectiveName,
        argument: Option<ParsedArgument>,
        modifiers: &[Range<usize>],
    ) -> ParseResult<Option<VForDirective>> {
        let mut spans = self.create_directive_spans(
            attr,
            parsed_name,
            argument.as_ref(),
            modifiers,
            None,
            false,
        );
        let outer_span = spans.whole;

        // Report errors on unexpected directive parts
        self.warn_on_unused_argument(argument.as_ref(), DirectiveKind::For, outer_span);
        self.warn_on_unused_modifiers(modifiers, DirectiveKind::For, outer_span);

        let Some(content) = &attr.value_content else {
            let inner_span = self.to_swc_span(attr.name.end, attr.name.end);
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
            return Ok(None);
        };

        // Trim and compute spans
        let trimmed = js_trim(self.src, content.clone());
        let inner_span = self.to_swc_span(trimmed.start, trimmed.end);
        let content_span = self.to_swc_span(content.start, content.end);
        spans.value = Some(DirectiveValueSpans {
            syntax: attr
                .value_outer
                .as_ref()
                .map_or(content_span, |v| self.to_swc_span(v.start, v.end)),
            content: content_span,
            trimmed: inner_span,
        });

        // Decode value
        let Some(decoded) = decode_run(self.src, trimmed.clone(), DecodeContext::Attribute, false)
        else {
            // Decode only fails on invalid ranges - this is an invariant break
            return Err(ParseError {
                kind: ParseErrorKind::InvalidSourceRange,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
        };

        // Check that value is not empty and not all whitespace
        // (e.g. `&nbsp;` decodes to whitespace)
        if decoded.as_str().chars().all(is_js_space) {
            self.report_error(ParseError {
                kind: ParseErrorKind::DirectiveMissingValue,
                span: inner_span,
                context: Some(ParseContext::DirectiveValue(DirectiveKind::For)),
                outer_span: Some(outer_span),
                inner_span: Some(inner_span),
            });
            return Ok(None);
        }

        let needs_remap = !decoded.is_borrowed();
        let decoded_span = if needs_remap {
            Span::new(BytePos(0), BytePos(decoded.as_str().len() as u32))
        } else {
            inner_span
        };

        // TODO Comments - correct or can be reused somehow? What to do next with them?
        let comments = SingleThreadedComments::default();
        let mut value_errors = Vec::new();
        let parsed_result =
            parse_v_for(decoded.as_str(), decoded_span, &comments, &mut value_errors);

        // Remap and report recovered errors
        if !value_errors.is_empty() {
            if needs_remap {
                for error in value_errors.iter_mut() {
                    remap_error_span(error, &decoded, self.base);
                }
            }
            self.report_inner_errors(
                ParseContext::DirectiveValue(DirectiveKind::For),
                outer_span,
                Some(inner_span),
                value_errors,
            );
        }

        let mut parsed = match parsed_result {
            Ok(value) => value,
            Err(mut e) => {
                if needs_remap {
                    remap_error_span(&mut e, &decoded, self.base);
                }

                self.report_inner_errors(
                    ParseContext::DirectiveValue(DirectiveKind::For),
                    outer_span,
                    Some(inner_span),
                    [e],
                );
                return Ok(None);
            }
        };

        // Remap value
        if needs_remap {
            let mut remap = RemapSpans::new(&decoded, self.base);
            parsed.source.visit_mut_with(&mut remap);
            parsed.value.visit_mut_with(&mut remap);

            if let Some(key) = parsed.key.as_mut() {
                key.visit_mut_with(&mut remap);
            }
            if let Some(index) = parsed.index.as_mut() {
                index.visit_mut_with(&mut remap);
            }
        }

        Ok(Some(VForDirective {
            parse_result: Box::new(parsed),
            patch_flags: Default::default(),
            span: outer_span,
            spans: Some(Box::new(spans.into())),
        }))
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
    use fervid_core::{AttributeOrBinding, StrOrExpr, VBindDirective};
    use swc_core::{
        common::{BytePos, Span, Spanned},
        ecma::ast::BinaryOp,
    };

    use super::super::test_utils::{
        at, directive_diags, element, parse, parse_binding_attribute,
        test_parse_into_attr_or_binding,
    };
    use super::parse_directive_name;
    use crate::structs::DirectiveKind;
    use crate::tests::ParseInspection;
    use crate::{ParseContext, ParseErrorKind, parse_sfc};
    use swc_ecma_parser::error::SyntaxError;

    #[test]
    fn v_bind_modifier_warnings_do_not_fail_parsing() {
        let cases = [
            (
                r#":[key].camel.typo="value""#,
                "typo",
                ParseErrorKind::VBindUnknownModifier,
            ),
            (
                r#"v-bind.camel="attrs""#,
                "camel",
                ParseErrorKind::VBindUnusedArgumentlessModifier,
            ),
            (
                r#"v-bind.typo="attrs""#,
                "typo",
                ParseErrorKind::VBindUnusedArgumentlessModifier,
            ),
        ];
        for (binding, modifier, kind) in cases {
            let source = format!("<template><div {binding}/></template>");
            let parsed = parse_sfc(&source).expect("warnings allow a successful parse");
            let [warning] = parsed.warnings.as_slice() else {
                panic!("{binding}: expected one warning, got {:?}", parsed.warnings);
            };
            assert_eq!(warning.kind, kind);
            assert_eq!(at(&source, warning.span), modifier);
            assert_eq!(warning.inner_span, Some(warning.span));
            assert_eq!(
                warning.context,
                Some(ParseContext::DirectiveModifier(DirectiveKind::Bind)),
            );
            assert_eq!(
                at(&source, warning.outer_span.expect("binding span")),
                binding
            );
        }
    }

    #[test]
    fn v_bind_modifier_warning_survives_parse_failure() {
        let source = r#"<template><div :id.typo=""/></template>"#;
        let failure = parse_sfc(source).expect_err("empty binding is an error");
        assert_eq!(failure.diagnostics.len(), 1);
        assert_eq!(
            failure.diagnostics[0].kind,
            ParseErrorKind::DirectiveMissingValue
        );
        let [warning] = failure.partial.warnings.as_slice() else {
            panic!("expected the modifier warning in the partial parse");
        };
        assert_eq!(warning.kind, ParseErrorKind::VBindUnknownModifier);
        assert_eq!(at(source, warning.span), "typo");
    }

    fn only_bind(outcome: &ParseInspection) -> &VBindDirective {
        let [AttributeOrBinding::VBind(bind)] = element(outcome).starting_tag.attributes.as_slice()
        else {
            panic!("{:?}", element(outcome).starting_tag.attributes);
        };
        bind
    }

    #[test]
    fn it_parses_regular_attr() {
        test_parse_into_attr("disabled", "true");
        test_parse_into_attr("foo.bar", "true");
        test_parse_into_attr("foo:bar", "true");
        test_parse_into_attr("foo@bar", "true");
        test_parse_into_attr("foo#bar", "true");
        test_parse_into_attr("v.", "true");
    }

    #[test]
    fn it_parses_v_bind() {
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: None,
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind:arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.mod1", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.prop", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.attr", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel.attr.prop.mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: true,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(".foo", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "foo"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg.name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg[name]]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg].mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg[name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg[name]"
        ));
    }

    #[test]
    fn it_supports_shorthand_v_bind() {
        fn test_parse_into_bind(name: &str) -> Option<AttributeOrBinding> {
            parse_binding_attribute(name)
        }

        assert!(matches!(
            test_parse_into_bind(":msg"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "msg" && value.as_ident().is_some_and(|v| v.sym == "msg")
        ));
        assert!(matches!(
            test_parse_into_bind(":foo-bar"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "foo-bar" && value.as_ident().is_some_and(|v| v.sym == "fooBar")
        ));
    }

    #[test]
    fn it_tracks_static_argument_span() {
        const SOURCE: &str = r#"v-bind:argument="value""#;

        let Some(AttributeOrBinding::VBind(VBindDirective {
            argument: Some(StrOrExpr::Str(argument)),
            ..
        })) = parse_binding_attribute(SOURCE)
        else {
            panic!("Expected v-bind with a static argument")
        };

        assert_eq!(
            argument.span,
            Span {
                lo: BytePos(8),
                hi: BytePos(16),
            }
        );
        assert_eq!(at(SOURCE, argument.span), "argument");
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
    fn bind_forms_carry_located_syntax() {
        let source = r#"<template><div v-bind:a="v" :b="v" .c="v" ::foo="v"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let expected = [
            ("v-bind:a=\"v\"", "v-bind", "a"),
            (":b=\"v\"", ":", "b"),
            (".c=\"v\"", ".", "c"),
            ("::foo=\"v\"", ":", ":foo"),
        ];
        assert_eq!(attrs.len(), expected.len());
        for (attr, (whole, prefix, arg)) in attrs.iter().zip(expected) {
            let AttributeOrBinding::VBind(bind) = attr else {
                panic!("expected typed bind, got {attr:?}");
            };
            let source_meta = bind.spans.as_deref().expect("directive source");
            assert_eq!(at(source, source_meta.whole), whole);
            assert_eq!(
                at(source, source_meta.name),
                whole.split('=').next().unwrap()
            );
            assert_eq!(at(source, source_meta.prefix), prefix);
            let arg_src = source_meta.argument.as_ref().expect("argument");
            assert_eq!(at(source, arg_src.outer), arg);
            assert_eq!(at(source, arg_src.content), arg);
            let Some(StrOrExpr::Str(argument)) = &bind.argument else {
                panic!("expected static argument for {whole}");
            };
            assert_eq!(argument.value, arg);
            let value = bind.value.as_ident().expect("ident value");
            assert_eq!(value.sym, "v");
            // Synthetic shorthand flag stays false for real values
            assert!(!source_meta.shorthand_synthetic);
        }
        // `.c` implies the prop flag
        let AttributeOrBinding::VBind(prop_bind) = &attrs[2] else {
            unreachable!()
        };
        assert!(prop_bind.is_prop);
    }

    #[test]
    fn bind_spacing_contract_matches_design_doc() {
        // Design doc section 4's exact fragment inside a real tag. The
        // fragment starts at local byte 15 (`<template><div `), so the
        // doc's local ranges gain 15, and the one-based `BytePos` base
        // gains 1 more. `some value` is INVALID JavaScript: correct
        // locations do not authorize accepting it, but every range in the
        // diagnostic must still be exact and the element must survive.
        let source = "<template><div :attribute-name   = \n \"   some value\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::UnexpectedTrailingTokens
            )]
        );
        let diag = &outcome.diagnostics[0];
        let outer = diag.outer_span.expect("whole attribute");
        assert_eq!(
            at(source, outer),
            ":attribute-name   = \n \"   some value\""
        );
        assert_eq!(
            at(source, diag.inner_span.expect("trimmed value")),
            "some value"
        );
        // `some value` parses as an ident with leftover tokens: the
        // leftover is the whole failure, no separate SWC error exists.
        assert_eq!((diag.span.lo.0, diag.span.hi.0), (47, 47));
        assert!(element(&outcome).starting_tag.attributes.is_empty());

        // The same spacing shape with a VALID expression: located syntax
        // and a single parse over the TRIMMED raw range — the trim cannot
        // drift the expression span.
        let source = source.replace("some value", "some_value");
        let outcome = parse(&source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let bind = only_bind(&outcome);
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!((meta.name.lo.0, meta.name.hi.0), (16, 31));
        assert_eq!((meta.prefix.lo.0, meta.prefix.hi.0), (16, 17));
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!((arg.outer.lo.0, arg.outer.hi.0), (17, 31));
        assert_eq!((arg.content.lo.0, arg.content.hi.0), (17, 31));
        let value = meta.value.as_ref().expect("value");
        assert_eq!((value.syntax.lo.0, value.syntax.hi.0), (38, 53));
        assert_eq!((value.content.lo.0, value.content.hi.0), (39, 52));
        assert_eq!((value.trimmed.lo.0, value.trimmed.hi.0), (42, 52));
        assert_eq!(at(&source, value.trimmed), "some_value");
        assert_eq!(at(&source, bind.value.span()), "some_value");

        // CRLF instead of LF: ranges after the newline shift by one byte,
        // the ranges before it do not change.
        let crlf = source.replace("= \n", "= \r\n");
        let outcome = parse(&crlf);
        let bind = only_bind(&outcome);
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!((meta.name.lo.0, meta.name.hi.0), (16, 31));
        let value = meta.value.as_ref().expect("value");
        assert_eq!((value.syntax.lo.0, value.syntax.hi.0), (39, 54));
        assert_eq!((value.content.lo.0, value.content.hi.0), (40, 53));
        assert_eq!((value.trimmed.lo.0, value.trimmed.hi.0), (43, 53));
        assert_eq!(at(&crlf, value.trimmed), "some_value");
    }

    #[test]
    fn same_name_shorthand_is_synthetic_anchored_to_argument() {
        let source = "<template><div :msg :foo-bar .baz v-bind:qux-x/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        assert_eq!(attrs.len(), 4);
        let expected = [
            ("msg", "msg", false),
            ("foo-bar", "fooBar", false),
            ("baz", "baz", true),
            ("qux-x", "quxX", false),
        ];
        for (attr, (arg, sym, prop)) in attrs.iter().zip(expected) {
            let AttributeOrBinding::VBind(bind) = attr else {
                panic!("expected typed bind, got {attr:?}");
            };
            assert_eq!(bind.is_prop, prop);
            let value = bind.value.as_ident().expect("synthetic ident");
            assert_eq!(value.sym, sym);
            let meta = bind.spans.as_deref().expect("directive source");
            // Explicit synthetic provenance, anchored to the static
            // argument: the span is the ARGUMENT's bytes, never a fake
            // slice of the camelized spelling.
            assert!(meta.shorthand_synthetic);
            let arg_src = meta.argument.as_ref().expect("argument");
            assert_eq!(value.span, arg_src.content);
            assert_eq!(at(source, value.span), arg);
            assert!(
                meta.value.is_none(),
                "valueless shorthand has no value syntax"
            );
        }
    }

    #[test]
    fn nested_dynamic_arguments_use_the_grammar_boundary() {
        // Only a `]` token AFTER the complete expression closes the
        // argument: member chains, arrays and strings keep their inner
        // `]` inside the expression.
        let cases = [
            (":[foo[bar].baz]=\"v\"", "[foo[bar].baz]", "foo[bar].baz"),
            (":[foo[bar]].camel=\"v\"", "[foo[bar]]", "foo[bar]"),
            (":[\"a]b\"]=\"v\"", "[\"a]b\"]", "\"a]b\""),
            (":[[1,2][0]]=\"v\"", "[[1,2][0]]", "[1,2][0]"),
            (":[a[b]]=\"v\"", "[a[b]]", "a[b]"),
            // A JS sequence parses fully, then `]` closes it (Vue parity)
            (":[a,b]=\"v\"", "[a,b]", "a,b"),
        ];
        for (attrs, syntax, content) in cases {
            let source = format!("<template><div {attrs}/></template>");
            let outcome = parse(&source);
            assert!(
                outcome.diagnostics.is_empty(),
                "{attrs}: {:?}",
                outcome.diagnostics
            );
            let bind = only_bind(&outcome);
            assert!(
                matches!(bind.argument, Some(StrOrExpr::Expr(_))),
                "{attrs} must carry an expression argument"
            );
            let meta = bind.spans.as_deref().expect("directive source");
            let arg = meta.argument.as_ref().expect("argument");
            assert_eq!(at(&source, arg.outer), syntax, "{attrs}");
            assert_eq!(at(&source, arg.content), content, "{attrs}");
            // Modifiers after a dynamic argument stay ordered and located
            if attrs.ends_with(".camel") {
                assert!(bind.is_camel);
                assert_eq!(meta.modifiers.len(), 1);
                assert_eq!(at(&source, meta.modifiers[0]), "camel");
            }
        }
    }

    #[test]
    fn malformed_dynamic_names_diagnose_and_keep_neighbors() {
        // Unclosed inside the HTML-bounded name: the parse never reaches
        // the neighboring attribute, which survives as a regular one.
        let source = "<template><div :[foo bar=\"x\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::DirectiveSyntaxDynamicArgument
            )]
        );
        let diag = &outcome.diagnostics[0];
        assert_eq!(
            at(source, diag.outer_span.expect("whole attribute")),
            ":[foo"
        );
        assert_eq!(at(source, diag.inner_span.expect("argument")), "foo");
        let attrs = &element(&outcome).starting_tag.attributes;
        let [AttributeOrBinding::RegularAttribute { name, .. }] = attrs.as_slice() else {
            panic!("neighbor attribute must survive: {attrs:?}");
        };
        assert_eq!(name, "bar");

        // Junk after the matched `]` and a JS error inside the argument
        // both stay inside the name bounds. A comma is NOT junk: JS
        // sequences parse fully and a `]` token follows, which is also
        // what the old parser and Vue produce for `:[a,b]`.
        for (bad, what) in [
            (
                ":[a]x=\"v\"",
                ParseErrorKind::DirectiveSyntaxUnexpectedCharacterAfterDynamicArgument,
            ),
            (
                ":[a+=\"v\"",
                ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::TS1109)),
            ),
        ] {
            let source = format!("<template><div {bad}/></template>");
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                vec![(DirectiveKind::Bind, what)],
                "{bad}"
            );
            assert!(
                element(&outcome).starting_tag.attributes.is_empty(),
                "{bad}"
            );
        }
    }

    #[test]
    fn invalid_bind_value_reports_error_and_keeps_element() {
        let source = "<template><div :foo=\"a +\" ok=1/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::EcmaSyntaxError(Box::new(SyntaxError::TS1109))
            )]
        );
        let diag = &outcome.diagnostics[0];
        assert_eq!(
            at(source, diag.outer_span.expect("whole attribute")),
            ":foo=\"a +\""
        );
        assert_eq!(at(source, diag.inner_span.expect("value")), "a +");
        assert_eq!(at(source, diag.span), "a", "primary SWC error must survive");
        // Owning element survives; the invalid binding is not in IR and
        // never degraded into a regular attribute.
        let attrs = &element(&outcome).starting_tag.attributes;
        let [AttributeOrBinding::RegularAttribute { name, .. }] = attrs.as_slice() else {
            panic!("only `ok` must remain: {attrs:?}");
        };
        assert_eq!(name, "ok");

        // Leftover tokens after a parseable prefix.
        let source = "<template><div :foo=\"a b\"/></template>";
        let outcome = parse(source);
        assert_eq!(
            directive_diags(&outcome),
            vec![(
                DirectiveKind::Bind,
                ParseErrorKind::UnexpectedTrailingTokens
            )]
        );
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
    fn empty_and_valueless_binds_diagnose() {
        // `:foo=""` is a directive with an EMPTY expression, distinct
        // from the valueless same-name shorthand: always diagnosed.
        for (binding, error) in [
            (r#":foo="""#, ParseErrorKind::DirectiveMissingValue),
            (r#":foo="  ""#, ParseErrorKind::DirectiveMissingValue),
            (r#":foo="&nbsp;""#, ParseErrorKind::DirectiveMissingValue),
            (r#"v-bind="""#, ParseErrorKind::DirectiveMissingValue),
            (
                ":[foo]",
                ParseErrorKind::DirectiveSyntaxInvalidSameNameArgument,
            ),
        ] {
            let source = format!("<template><div {binding}/></template>");
            let outcome = parse(&source);
            assert_eq!(
                directive_diags(&outcome),
                [(DirectiveKind::Bind, error)],
                "{binding}: {:?}",
                outcome.diagnostics
            );
            assert!(
                element(&outcome).starting_tag.attributes.is_empty(),
                "{binding}"
            );
        }
        // The spread form genuinely needs a value.
        let source = "<template><div v-bind=\"obj\"/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty());
        let bind = only_bind(&outcome);
        assert!(bind.argument.is_none());
        let meta = bind.spans.as_deref().expect("directive source");
        assert!(meta.argument.is_none());
    }

    #[test]
    fn decoded_and_crlf_directive_values_keep_source_bounds() {
        // Entities decode for JS semantics (attribute context), physical
        // CRLF is NOT folded for expressions, and every remapped span
        // still slices to the original bytes.
        let source = "<template><div :ok=\"a &amp;&amp; b\" :x=\"a\r\n && b\"/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let AttributeOrBinding::VBind(ok) = &attrs[0] else {
            unreachable!()
        };
        assert!(
            ok.value
                .as_bin()
                .is_some_and(|bin| matches!(bin.op, BinaryOp::LogicalAnd))
        );
        assert_eq!(at(source, ok.value.span()), "a &amp;&amp; b");
        let AttributeOrBinding::VBind(x) = &attrs[1] else {
            unreachable!();
        };
        let bin = x.value.as_bin().expect("binary after raw CRLF");
        assert_eq!(at(source, bin.right.span()), "b");
        assert_eq!(at(source, x.value.span()), "a\r\n && b");
    }

    #[test]
    fn dynamic_arguments_keep_entity_spellings_in_attribute_names() {
        // The argument is part of the attribute name; only values decode entities.
        let source = r#"<template><div :['&amp;']="v"/></template>"#;
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let bind = only_bind(&outcome);
        let expr = match &bind.argument {
            Some(StrOrExpr::Expr(expr)) => expr,
            other => panic!("expected expression argument, got {other:?}"),
        };
        let key = expr
            .as_lit()
            .and_then(|literal| literal.as_str())
            .expect("string key");
        assert_eq!(key.value.as_str(), Some("&amp;"));
        let meta = bind.spans.as_deref().expect("directive source");
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!(at(source, arg.content), "'&amp;'");
        assert_eq!(at(source, expr.span()), "'&amp;'");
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

    #[test]
    fn unicode_names_and_arguments_keep_byte_offsets() {
        // Byte ranges, not char counts: `é` and astral text before a
        // directive must not shift its located syntax.
        // cspell:disable-next-line
        let source = "<template><div ünïcödé=\"é\" :é-foo/></template>";
        let outcome = parse(source);
        assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
        let attrs = &element(&outcome).starting_tag.attributes;
        let AttributeOrBinding::VBind(bind) = &attrs[1] else {
            unreachable!()
        };
        let meta = bind.spans.as_deref().expect("directive source");
        assert_eq!(at(source, meta.name), ":é-foo");
        let arg = meta.argument.as_ref().expect("argument");
        assert_eq!(at(source, arg.content), "é-foo");
        let value = bind.value.as_ident().expect("synthetic ident");
        assert_eq!(value.sym, "éFoo");
        assert!(meta.shorthand_synthetic);
    }
}
