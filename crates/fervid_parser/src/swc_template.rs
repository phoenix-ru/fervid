use fervid_core::{
    AttributeOrBinding, ElementNode, FervidAtom, Interpolation, Node, PatchHints, SfcTemplateBlock,
    SfcTemplateContent, StartingTag, StaticStr, VueDirectives, fervid_atom, is_html_tag,
};
use swc_core::common::{BytePos, DUMMY_SP, Span};
use swc_ecma_parser::{Syntax, TsSyntax};
use swc_html_ast::{Child, Element, Text};

use crate::{SwcHtmlSfcParser, template::recognize_element_kind};

impl SwcHtmlSfcParser<'_, '_, '_> {
    pub fn parse_template_to_ir(&mut self, root_element: Element) -> Option<SfcTemplateBlock> {
        // TODO Errors in template

        let lang_atom = fervid_atom!("lang");
        let html_atom = || fervid_atom!("html");

        let lang = root_element
            .attributes
            .into_iter()
            .find_map(|attr| {
                if attr.name == lang_atom {
                    Some(match attr.value {
                        Some(v) => {
                            let trimmed = v.trim();
                            if trimmed.is_empty() {
                                html_atom()
                            } else {
                                FervidAtom::from(trimmed)
                            }
                        }
                        None => html_atom(),
                    })
                } else {
                    None
                }
            })
            .unwrap_or_else(html_atom);

        // Do not parse non-html templates
        if lang != "html" {
            let (content, span) = self
                .use_rawtext_content(root_element.content.as_ref(), &root_element.children)
                .unwrap_or(("", DUMMY_SP));

            return Some(SfcTemplateBlock {
                lang,
                content: SfcTemplateContent::Raw(StaticStr {
                    value: FervidAtom::from(content),
                    span,
                }),
                content_span: span,
                span: root_element.span,
            });
        }

        // <template> technically has a `content`
        let children: Vec<Child> = root_element
            .content
            .map(|c| c.children)
            .unwrap_or_else(|| root_element.children);

        Some(SfcTemplateBlock {
            lang,
            content: SfcTemplateContent::Inline(self.process_element_children(children)),
            content_span: DUMMY_SP,
            span: root_element.span,
        })
    }

    fn process_element(&mut self, element: Element) -> Node {
        let children: Vec<Child> = element
            .content
            .map(|c| c.children)
            .unwrap_or_else(|| element.children);

        // For finer-grained `Span`s and components
        // TODO Add `tag_name_span` to `StartingTag`
        let raw_idx_start = element.span.lo.0 as usize;
        let raw_idx_end = raw_idx_start + element.tag_name.len();

        // Use raw names for custom HTML elements.
        // Otherwise SWC renames `CustomComponent` to `customcomponent`
        let tag_name = if is_html_tag(&element.tag_name) {
            element.tag_name
        } else {
            let raw_name = &self.input[raw_idx_start..raw_idx_end];
            raw_name.into()
        };

        // Save old `v-pre` (restored at the end of the function)
        let old_is_pre = self.is_pre;

        // Pre-allocate with excess, assuming all the attributes are not directives
        let mut attributes: Vec<AttributeOrBinding> = Vec::with_capacity(element.attributes.len());
        let mut directives: Option<Box<VueDirectives>> = None;

        // Process the attributes
        let has_v_pre =
            self.process_element_attributes(element.attributes, &mut attributes, &mut directives);

        self.is_pre |= has_v_pre;

        let tag_type = recognize_element_kind(&tag_name, &attributes, directives.as_deref());

        let starting_tag = StartingTag {
            tag_name,
            attributes,
            directives,
        };

        let result = Node::Element(ElementNode {
            tag_type,
            starting_tag,
            children: self.process_element_children(children),
            template_scope: 0,
            patch_hints: PatchHints::default(),
            span: element.span,
            codegen_node: None,
            // Old parser path: no namespace resolution, no located tags
            namespace: Default::default(),
            spans: None,
        });

        self.is_pre = old_is_pre;
        result
    }

    fn process_element_children(&mut self, children: Vec<Child>) -> Vec<Node> {
        let mut out = Vec::with_capacity(children.len());

        for child in children {
            match child {
                Child::DocumentType(_) => unimplemented!("Doctype is unsupported"),
                Child::Element(element) => out.push(self.process_element(element)),
                Child::Text(text) => self.process_text(text, &mut out),
                Child::Comment(comment) => out.push(Node::Comment(comment.data, comment.span)),
            }
        }

        out
    }

    /// Separates a raw text into `Node::Text`s and `Node::Interpolation`s
    fn process_text(&mut self, text: Text, out: &mut Vec<Node>) {
        // `v-pre` logic
        if self.is_pre {
            out.push(Node::Text(text.data, text.span));
            return;
        }

        let interpolation_start_pat = self.interpolation_start_pat;
        let interpolation_end_pat = self.interpolation_end_pat;
        let Text { span, data, .. } = text;
        let raw: &str = &data;
        let interpolation_start_pat_len = interpolation_start_pat.len();
        let interpolation_end_pat_len = interpolation_end_pat.len();

        // let mut curr_text = "";
        // let mut curr_text_start_idx = 0;
        // let mut curr_text_end_idx = 0;
        let mut text_start_idx = 0;

        // Find interpolation start - `{{` by default
        for (match_idx, _) in raw.match_indices(interpolation_start_pat) {
            let interpolation_start_idx = match_idx + interpolation_start_pat_len;

            // Find interpolation end - `}}` by default
            let Some(interpolation_end_idx) =
                raw[interpolation_start_idx..].find(interpolation_end_pat)
            else {
                continue;
            };

            // Offset, because we did offset while `find`ing previously
            let interpolation_end_idx = interpolation_end_idx + interpolation_start_idx;

            // Add any previous text
            if text_start_idx < match_idx {
                let offset = span.lo.0 + text_start_idx as u32;
                let text = &raw[text_start_idx..match_idx];
                let text_span = Span {
                    lo: BytePos(offset),
                    hi: BytePos(offset + text.len() as u32),
                };

                out.push(Node::Text(FervidAtom::from(text), text_span));
            }
            text_start_idx = interpolation_end_idx + interpolation_end_pat_len;

            // Get the interpolation &str
            let interpolation = &raw[interpolation_start_idx..interpolation_end_idx];

            // Span stuff
            let offset = span.lo.0 + interpolation_start_idx as u32;
            let interpolation_span = Span::new(
                BytePos(offset),
                BytePos(offset + interpolation.len() as u32),
            );

            match self.parse_expr(
                interpolation,
                Syntax::Typescript(TsSyntax::default()),
                interpolation_span,
            ) {
                Ok(parsed_interpolation) => out.push(Node::Interpolation(Interpolation {
                    value: parsed_interpolation,
                    template_scope: 0,
                    patch_flag: false,
                    span: interpolation_span,
                    spans: None,
                })),
                Err(expr_err) => self.report_error(expr_err),
            }
        }

        // Add the remaining text if any
        if text_start_idx < raw.len() {
            let text_span = Span::new(BytePos(span.lo.0 + text_start_idx as u32), span.hi);
            out.push(Node::Text(
                FervidAtom::from(&raw[text_start_idx..]),
                text_span,
            ));
        }

        // let mut remaining = raw;
        // let mut remaining_start_idx = 0;

        // // Find interpolation start - `{{` by default
        // for (match_idx, _) in raw.match_indices(interpolation_start_pat) {
        //     let interpolation_start_idx = match_idx + interpolation_start_pat_len;

        //     // Find interpolation end - `}}` by default
        //     if let Some(interpolation_end_idx) =
        //         raw[interpolation_start_idx..].find(interpolation_end_pat)
        //     {
        //         // Offset
        //         let interpolation_end_idx = interpolation_end_idx + interpolation_start_idx;
        //         let interpolation = &raw[interpolation_start_idx..interpolation_end_idx];

        //         // Include everything prior to interpolation

        //         // Span stuff
        //         let offset = span.lo.0 + interpolation_start_idx as u32;
        //         let interpolation_span = Span::new(
        //             BytePos(offset),
        //             BytePos(offset + interpolation.len() as u32),
        //             Default::default(),
        //         );

        //         match parse_expr(
        //             interpolation,
        //             Syntax::Typescript(TsConfig::default()),
        //             interpolation_span,
        //         ) {
        //             Ok(parsed_interpolation) => out.push(Node::Interpolation(Interpolation {
        //                 value: parsed_interpolation,
        //                 template_scope: 0,
        //                 patch_flag: false,
        //             })),
        //             Err(expr_err) => errors.push(expr_err.into()),
        //         }

        //         // Advance
        //         remaining_start_idx = interpolation_end_idx + interpolation_end_pat_len;
        //         remaining = &raw[remaining_start_idx..];
        //     }
        // }

        // if !remaining.is_empty() {
        //     let offset = span.lo.0 + remaining_start_idx as u32;
        //     let new_span = Span::new(
        //         BytePos(offset),
        //         BytePos(offset + remaining.len() as u32),
        //         Default::default(),
        //     );
        //     out.push(Node::Text(FervidAtom::from(remaining), new_span));
        // }
    }
}
