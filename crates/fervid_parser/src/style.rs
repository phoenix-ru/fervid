use fervid_core::{SfcStyleBlock, SfcStyleContent, StaticStr, fervid_atom};
use swc_core::common::DUMMY_SP;
use swc_html_ast::{Child, Element};

use crate::{ParseError, SwcHtmlSfcParser, error::ParseErrorKind};

impl SwcHtmlSfcParser<'_, '_, '_> {
    pub fn parse_sfc_style_element(&mut self, mut element: Element) -> Option<SfcStyleBlock> {
        // Find the attributes
        let mut lang = fervid_atom!("css");
        let mut is_scoped = false;
        let mut is_module = false;

        for attr in element.attributes.into_iter() {
            if attr.name.eq("lang") {
                let Some(attr_val) = attr.value else {
                    continue;
                };

                lang = attr_val;
            } else if attr.name.eq("scoped") {
                is_scoped = true;
            } else if attr.name.eq("module") {
                is_module = true;
            }
        }

        // `<style>` must have exactly one Text child
        let style_content = match element.children.pop() {
            Some(Child::Text(t)) => t,
            Some(_) => {
                self.report_error(ParseError::new(
                    ParseErrorKind::UnexpectedNonRawTextContent,
                    element.span,
                ));
                return None;
            }
            None if self.ignore_empty => {
                return None;
            }
            None => {
                return Some(SfcStyleBlock {
                    lang,
                    content: SfcStyleContent::Inline(StaticStr {
                        value: fervid_atom!(""),
                        span: DUMMY_SP,
                    }),
                    is_scoped,
                    is_module,
                    content_span: DUMMY_SP,
                    span: element.span,
                });
            }
        };

        // Ignore empty unless allowed
        if self.ignore_empty && style_content.data.trim().is_empty() {
            return None;
        }

        Some(SfcStyleBlock {
            lang,
            content: SfcStyleContent::Inline(StaticStr {
                value: style_content.data,
                span: style_content.span,
            }),
            is_scoped,
            is_module,
            content_span: style_content.span,
            span: style_content.span,
        })
    }
}
