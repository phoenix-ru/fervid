use fervid_core::{
    AttributeOrBinding, ElementSpans, FervidAtom, SfcCustomBlock, StartingTag, StaticStr,
};
use swc_core::common::DUMMY_SP;
use swc_html_ast::Element;

use crate::SwcHtmlSfcParser;

impl SwcHtmlSfcParser<'_, '_, '_> {
    pub fn parse_sfc_custom_block_element(&mut self, element: Element) -> Option<SfcCustomBlock> {
        let attributes = element
            .attributes
            .into_iter()
            .map(|attr| AttributeOrBinding::RegularAttribute {
                name: attr.name,
                value: attr.value,
                span: attr.span,
            })
            .collect();

        let (raw_content, content_span) =
            self.use_rawtext_content(element.content.as_ref(), &element.children)?;

        Some(SfcCustomBlock {
            name: element.tag_name.clone(),
            starting_tag: StartingTag {
                tag_name: element.tag_name,
                attributes,
                directives: None,
            },
            content: StaticStr {
                value: FervidAtom::from(raw_content),
                span: content_span,
            },
            spans: ElementSpans {
                open: DUMMY_SP,
                name: DUMMY_SP,
                close: None,
                close_name: None,
            },
            span: element.span,
        })
    }
}
