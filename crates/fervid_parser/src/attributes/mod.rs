use fervid_core::{AttributeOrBinding, FervidAtom};
use swc_html_ast::Attribute;

use crate::ParseErrorKind;
use crate::structs::{LocatedAttribute, ParseResult, SfcParser};

mod directives;

/// Creates `AttributeOrBinding::RegularAttribute`
#[inline]
pub fn create_regular_attribute(raw_attribute: Attribute) -> AttributeOrBinding {
    AttributeOrBinding::RegularAttribute {
        name: raw_attribute.name,
        value: raw_attribute.value,
        span: raw_attribute.span,
    }
}

impl SfcParser<'_> {
    /// Parses a regular HTML attribute as-is, without interpreting it.
    /// This is mostly useful when we know attributes cannot be directives,
    /// such as for `v-pre`, root blocks, or when we already tried directive parse.
    pub(crate) fn regular_binding(
        &self,
        attr: &LocatedAttribute,
    ) -> ParseResult<AttributeOrBinding> {
        let name = self.slice_or_error(attr.name.start, attr.name.end)?;
        let value = match &attr.value_content {
            Some(range) => {
                let decoded = self.decode_attr(range.clone()).ok_or_else(|| {
                    self.error_at(ParseErrorKind::InvalidSourceRange, range.start, range.end)
                })?;
                Some(FervidAtom::from(decoded.as_str()))
            }
            None => None,
        };
        Ok(AttributeOrBinding::RegularAttribute {
            name: FervidAtom::from(name),
            value,
            span: self.to_swc_span(attr.whole.start, attr.whole.end),
        })
    }
}
