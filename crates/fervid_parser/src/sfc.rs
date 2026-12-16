//! Parses top-level SFC blocks into a descriptor

use std::ops::Range;

use fervid_core::{
    ElementSpans, FervidAtom, Node, SfcCustomBlock, SfcDescriptor, SfcScriptBlock,
    SfcScriptContent, SfcScriptLang, SfcStyleBlock, SfcStyleContent, SfcTemplateBlock,
    SfcTemplateContent, StartingTag, StaticStr,
};
use swc_core::{
    common::{Span, comments::SingleThreadedComments},
    ecma::ast::{EsVersion, Module},
};
use swc_ecma_parser::{EsSyntax, Parser, StringInput, Syntax, TsSyntax, lexer::Lexer};

use crate::{
    ParseContext, ParseError, ParseErrorKind,
    structs::{LocatedAttribute, ParseResult, SfcParser, SfcRootComment, SfcScriptComments},
    utils::condense_whitespace_gaps,
};

#[derive(Default)]
pub(super) struct ScriptSlotState {
    script_options: bool,
    script_setup: bool,
    options_has_src: bool,
    setup_has_src: bool,
    options_whole: Range<usize>,
    setup_whole: Range<usize>,
    template_taken: bool,
}

impl<'s> SfcParser<'s> {
    /// Parses `self.src` as an SFC into the supplied `SfcDescriptor`.
    /// When `Err(ParseError)` is returned, that means unrecoverable error was discovered.
    /// Recoverable errors are recorded as diagnostics and do not stop the scan
    pub fn parse_sfc_into(&mut self, descriptor: &mut SfcDescriptor) -> ParseResult<()> {
        let mut state = ScriptSlotState::default();

        while self.skip_ws_then_has_content() {
            if self.starts_with(b"<!--") {
                // Record root-level comments
                let (content, whole) = self.parse_comment()?;
                self.comments.push(SfcRootComment { content, whole });
                continue;
            }
            if self.peek() != Some(b'<') {
                // Scan to the next `<` and report non-blank text inside root as a diagnostic
                let text_start = self.pos;
                match self
                    .bytes
                    .get(self.pos..)
                    .and_then(|rest| memchr::memchr(b'<', rest))
                {
                    Some(rel) => self.pos += rel,
                    None => self.pos = self.len(),
                }
                if !self.range_is_blank(text_start..self.pos) {
                    self.report_error(self.error_at(
                        ParseErrorKind::StrayRootText,
                        text_start,
                        self.pos,
                    ));
                }
                continue;
            }

            let block_start = self.pos;
            self.pos += 1;
            let name = self.scan_tag_name()?;
            let block_name = self.slice_or_error(name.start, name.end)?;
            let (attributes, self_closing) = self.parse_attributes()?;
            let header = block_start..self.pos;

            // Check duplicate attributes
            for (index, attr) in attributes.iter().enumerate() {
                let duplicate = attributes
                    .iter()
                    .take(index)
                    .any(|prev| self.same_attr_name(prev, attr));
                if duplicate {
                    self.report_error(self.error_at(
                        ParseErrorKind::DuplicateAttribute,
                        attr.whole.start,
                        attr.whole.end,
                    ));
                }
            }

            // Get the `src` attribute of either blocks
            let is_template = block_name.eq_ignore_ascii_case("template");
            let is_script = block_name.eq_ignore_ascii_case("script");
            let is_style = block_name.eq_ignore_ascii_case("style");
            let src = if is_template || is_script || is_style {
                self.attr(&attributes, "src")
                    .and_then(|attr| attr.value_content.clone())
                    .filter(|range| !range.is_empty())
                    .map(|range| {
                        let value = self.decode_attr(range.clone()).ok_or_else(|| {
                            self.error_at(
                                ParseErrorKind::InvalidSourceRange,
                                range.start,
                                range.end,
                            )
                        })?;
                        Ok::<_, ParseError>(StaticStr {
                            value: FervidAtom::from(value.as_str()),
                            span: self.to_swc_span(range.start, range.end),
                        })
                    })
                    .transpose()?
            } else {
                None
            };

            // Use the decoded `lang` to decide whether to parse the template as HTML
            let is_template_not_parseable = is_template
                && self
                    .attr(&attributes, "lang")
                    .and_then(|attr| attr.value_content.clone())
                    .and_then(|range| self.decode_attr(range))
                    .is_some_and(|lang| {
                        !lang.as_str().is_empty() && !lang.as_str().eq_ignore_ascii_case("html")
                    });

            let mut content_range = self.pos..self.pos;
            let mut close = None;
            let mut close_name = None;
            let mut roots: Vec<Node> = Vec::new();

            if self_closing {
                // The empty body starts just after the self-closing tag
            } else if is_template && !is_template_not_parseable && src.is_none() {
                let content_start = self.pos;
                let (mut children, close_range) = self.parse_template_children()?;
                condense_whitespace_gaps(&mut children);
                roots = children;
                match close_range {
                    Some(close_range) => {
                        content_range = content_start..close_range.start;
                    }
                    None => {
                        // Keep the unclosed template body up to EOF
                        content_range = content_start..self.len();
                        self.report_error(self.error_at(
                            ParseErrorKind::MissingEndTag {
                                name: FervidAtom::from("template"),
                            },
                            name.start,
                            name.end,
                        ));
                    }
                }
            } else {
                // Scan raw bodies for a matching end tag without parsing their contents as HTML
                let content_start = self.pos;
                let search_name: &[u8] = if is_template {
                    b"template"
                } else {
                    block_name.as_bytes()
                };

                let Some(close_open) = self.find_close_tag(search_name, content_start) else {
                    let mut error = self.eof_error(ParseErrorKind::MissingEndTag {
                        name: FervidAtom::from(block_name),
                    });
                    error.outer_span = Some(self.to_swc_span(block_start, header.end));
                    return Err(error);
                };

                content_range = content_start..close_open;
                self.pos = close_open;
                let end = self.consume_end_tag()?;

                // Report the trailing slash but still use `</script/>` as the end tag
                if let Some(slash) = end.slash {
                    self.report_error(self.error_at(
                        ParseErrorKind::MalformedEndTagSlash,
                        slash,
                        slash + 1,
                    ));
                }

                close = Some(close_open..end.after);
                close_name = Some(self.to_swc_span(end.name.start, end.name.end));
            }

            let whole = block_start..self.pos;
            if is_template {
                if self.attr(&attributes, "functional").is_some() {
                    // Vue no longer supports Vue 2's `<template functional>`
                    self.report_error(self.error_at(
                        ParseErrorKind::TemplateFunctional,
                        whole.start,
                        whole.end,
                    ));
                }

                if state.template_taken {
                    self.report_error(self.error_at(
                        ParseErrorKind::DuplicateTemplate,
                        whole.start,
                        whole.end,
                    ));
                } else {
                    // Any stored template occupies the slot, including self-closing ones
                    state.template_taken = true;
                    let lang = match self
                        .attr(&attributes, "lang")
                        .and_then(|attr| attr.value_content.as_ref())
                    {
                        Some(range) => {
                            let decoded = self.decode_attr(range.clone()).ok_or_else(|| {
                                self.error_at(
                                    ParseErrorKind::InvalidSourceRange,
                                    range.start,
                                    range.end,
                                )
                            })?;
                            FervidAtom::from(decoded.as_str())
                        }
                        None => FervidAtom::from("html"),
                    };
                    descriptor.template = Some(SfcTemplateBlock {
                        lang,
                        content: if let Some(src) = src {
                            SfcTemplateContent::External(src)
                        } else if is_template_not_parseable {
                            SfcTemplateContent::Raw(self.raw_block_content(&content_range)?)
                        } else {
                            SfcTemplateContent::Inline(roots)
                        },
                        content_span: self.to_swc_span(content_range.start, content_range.end),
                        span: self.to_swc_span(whole.start, whole.end),
                    });
                }
            } else if is_script {
                self.interpret_script(
                    &attributes,
                    content_range,
                    whole,
                    src,
                    &mut state,
                    descriptor,
                )?;
            } else if is_style {
                if self.block_is_usable(&content_range, &attributes) {
                    let content = match src {
                        Some(src) => SfcStyleContent::External(src),
                        None => SfcStyleContent::Inline(self.raw_block_content(&content_range)?),
                    };
                    let mut style = SfcStyleBlock {
                        lang: FervidAtom::from("css"),
                        content,
                        is_scoped: self.attr(&attributes, "scoped").is_some(),
                        is_module: self.attr(&attributes, "module").is_some(),
                        content_span: self.to_swc_span(content_range.start, content_range.end),
                        span: self.to_swc_span(whole.start, whole.end),
                    };
                    if let Some(range) = self
                        .attr(&attributes, "lang")
                        .and_then(|attr| attr.value_content.as_ref())
                    {
                        let decoded = self.decode_attr(range.clone()).ok_or_else(|| {
                            self.error_at(
                                ParseErrorKind::InvalidSourceRange,
                                range.start,
                                range.end,
                            )
                        })?;
                        style.lang = FervidAtom::from(decoded.as_str());
                    }
                    if style.is_scoped
                        && !descriptor.slotted
                        && let SfcStyleContent::Inline(content) = &style.content
                    {
                        let css = content.value.as_bytes();
                        // Match both `:slotted(` and `::v-slotted(`
                        descriptor.slotted =
                            memchr::memmem::find_iter(css, b"slotted(").any(|at| {
                                css.get(..at).is_some_and(|head| {
                                    head.ends_with(b":") || head.ends_with(b"::v-")
                                })
                            });
                    }
                    descriptor.styles.push(style);
                }
            } else if self.block_is_usable(&content_range, &attributes) {
                let content = self.raw_block_content(&content_range)?;
                let starting_tag = StartingTag {
                    tag_name: FervidAtom::from(block_name),
                    attributes: self.parse_regular_attrs(&attributes)?,
                    directives: None,
                };
                descriptor.custom_blocks.push(SfcCustomBlock {
                    name: starting_tag.tag_name.clone(),
                    starting_tag,
                    content,
                    spans: ElementSpans {
                        open: self.to_swc_span(header.start, header.end),
                        name: self.to_swc_span(name.start, name.end),
                        close: close.map(|range| self.to_swc_span(range.start, range.end)),
                        close_name,
                    },
                    span: self.to_swc_span(whole.start, whole.end),
                });
            }
        }

        // Emit an error if neither of `<template>` and both `<script>`s are present
        if descriptor.template.is_none()
            && descriptor.script_options.is_none()
            && descriptor.script_setup.is_none()
        {
            self.report_error(self.error_at(
                ParseErrorKind::MissingTemplateOrScript,
                0,
                self.len(),
            ));
        }

        // Check retained scripts after scanning so tag order does not matter.
        // Following vuejs-core, reject `src` on `<script setup>` and on a
        // regular `<script>` paired with `<script setup>`.
        if state.script_setup {
            if state.setup_has_src {
                self.report_error(self.error_at(
                    ParseErrorKind::InvalidScriptSetupSrc,
                    state.setup_whole.start,
                    state.setup_whole.end,
                ));
                descriptor.script_setup = None;
            }
            if state.script_options && state.options_has_src {
                self.report_error(self.error_at(
                    ParseErrorKind::ConflictingScriptSrc,
                    state.options_whole.start,
                    state.options_whole.end,
                ));
                descriptor.script_options = None;
            }
        }

        Ok(())
    }

    /// Parses the `<script>` and `<script setup>`, both in EcmaScript and TypeScript
    pub(super) fn parse_script_module(
        &mut self,
        range: Range<usize>,
        outer_span: Span,
        typescript: bool,
        is_setup: bool,
    ) -> ParseResult<Option<Module>> {
        let raw = self.slice_or_error(range.start, range.end)?;
        let span = self.to_swc_span(range.start, range.end);

        let syntax = if typescript {
            Syntax::Typescript(TsSyntax::default())
        } else {
            Syntax::Es(EsSyntax::default())
        };

        let comments = SingleThreadedComments::default();
        let lexer = Lexer::new(
            syntax,
            EsVersion::latest(),
            StringInput::new(raw, span.lo, span.hi),
            Some(&comments),
        );
        let mut parser = Parser::new_from(lexer);

        let result = parser.parse_module();
        self.report_inner_errors(
            ParseContext::Script,
            outer_span,
            Some(span),
            parser.take_errors().into_iter().map(ParseError::from),
        );

        // Keep script comments even if parsing the module fails
        self.script_comments.push(SfcScriptComments {
            is_setup,
            content: range,
            comments,
        });

        match result {
            Ok(module) => Ok(Some(module)),
            Err(error) => {
                self.report_inner_errors(
                    ParseContext::Script,
                    outer_span,
                    Some(span),
                    [ParseError::from(error)],
                );
                Ok(None)
            }
        }
    }

    fn interpret_script(
        &mut self,
        attributes: &[LocatedAttribute],
        content_range: Range<usize>,
        whole: Range<usize>,
        src: Option<StaticStr>,
        state: &mut ScriptSlotState,
        descriptor: &mut SfcDescriptor,
    ) -> ParseResult<()> {
        let is_setup = self.attr(attributes, "setup").is_some();

        // Unsupported script language allows a later script take its place,
        // but it will still emit a diagnostic
        let lang = match self
            .attr(attributes, "lang")
            .and_then(|attr| attr.value_content.as_ref())
        {
            None => SfcScriptLang::Es,
            Some(range) => {
                // Decode `lang` (e.g. `&#116;s` selects TypeScript)
                let decoded = self.decode_attr(range.clone()).ok_or_else(|| {
                    self.error_at(ParseErrorKind::InvalidSourceRange, range.start, range.end)
                })?;

                let raw = decoded.as_str();
                if raw.eq_ignore_ascii_case("js") || raw.eq_ignore_ascii_case("javascript") {
                    SfcScriptLang::Es
                } else if raw.eq_ignore_ascii_case("ts") || raw.eq_ignore_ascii_case("typescript") {
                    SfcScriptLang::Typescript
                } else {
                    self.report_error(self.error_at(
                        ParseErrorKind::UnsupportedLang,
                        range.start,
                        range.end,
                    ));
                    return Ok(());
                }
            }
        };

        if !self.block_is_usable(&content_range, attributes) {
            return Ok(());
        }

        let has_src = self.attr(attributes, "src").is_some();

        let content_span = self.to_swc_span(content_range.start, content_range.end);
        let span = self.to_swc_span(whole.start, whole.end);
        let content = if let Some(src) = src {
            SfcScriptContent::External(src)
        } else if self.range_is_blank(content_range.clone()) {
            // A blank script still has a source span covering its body whitespace, if any
            SfcScriptContent::Inline(Box::new(Module {
                span: content_span,
                body: Vec::new(),
                shebang: None,
            }))
        } else {
            let typescript = matches!(lang, SfcScriptLang::Typescript);
            match self.parse_script_module(content_range, span, typescript, is_setup)? {
                Some(module) => SfcScriptContent::Inline(Box::new(module)),
                // Leave the slot free if SWC could not produce a module
                None => return Ok(()),
            }
        };

        let duplicate = if is_setup {
            seen(&mut state.script_setup)
        } else {
            seen(&mut state.script_options)
        };
        if duplicate {
            // Duplicate: keep the first, diagnose the second
            self.report_error(self.error_at(
                if is_setup {
                    ParseErrorKind::DuplicateScriptSetup
                } else {
                    ParseErrorKind::DuplicateScriptOptions
                },
                whole.start,
                whole.end,
            ));
            return Ok(());
        }

        if is_setup {
            state.setup_has_src = has_src;
            state.setup_whole = whole;
            descriptor.script_setup = Some(SfcScriptBlock {
                content,
                lang,
                is_setup: true,
                content_span,
                span,
            });
        } else {
            state.options_has_src = has_src;
            state.options_whole = whole;
            descriptor.script_options = Some(SfcScriptBlock {
                content,
                lang,
                is_setup: false,
                content_span,
                span,
            });
        }
        Ok(())
    }

    /// Checks if a block is either not empty, has `src` attribute, or `ignore_empty` is false
    fn block_is_usable(&self, content: &Range<usize>, attributes: &[LocatedAttribute]) -> bool {
        !self.options.ignore_empty
            || !self.range_is_blank(content.clone())
            || self.attr(attributes, "src").is_some()
    }
    fn raw_block_content(&self, content: &Range<usize>) -> ParseResult<StaticStr> {
        let Range { start, end } = *content;
        Ok(StaticStr {
            value: FervidAtom::from(self.slice_or_error(start, end)?),
            span: self.to_swc_span(start, end),
        })
    }
}

/// Marks a slot as taken, returning whether it was already taken
fn seen(slot: &mut bool) -> bool {
    let was = *slot;
    *slot = true;
    was
}
