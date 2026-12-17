mod custom_directive;
mod directive;
mod simple_directives;
mod v_bind;
mod v_for;
mod v_model;
mod v_on;
mod v_slot;

#[cfg(test)]
mod test_utils {
    use fervid_core::{AttributeOrBinding, ElementNode, Node, VueDirectives};
    use swc_core::common::Span;

    use crate::structs::{DirectiveKind, SfcParseOptions, SfcParser};
    use crate::tests::{ParseInspection, parse_sfc_recoverable};
    use crate::{ParseContext, ParseErrorKind};

    /// One template element root with its attributes; the source must
    /// otherwise parse clean unless the test inspects diagnostics.
    pub(super) fn parse(source: &str) -> ParseInspection {
        let outcome = parse_sfc_recoverable(source, &SfcParseOptions::default());
        assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
        outcome
    }

    // Scan one attribute, then parse it through the same path as a template start tag
    pub(super) fn parse_attribute(
        attribute: &str,
    ) -> (Vec<AttributeOrBinding>, Option<Box<VueDirectives>>) {
        let source = format!("{attribute}>");
        let options = SfcParseOptions::default();
        let mut parser = SfcParser::new(&source, options.source_base, &options);
        let (located, _) = parser.parse_attributes().expect("attribute should scan");
        assert_eq!(located.len(), 1, "{attribute}");

        let parsed = parser
            .parse_attrs_and_directives(&located)
            .expect("attribute should parse");
        assert!(parser.errors.is_empty(), "{:?}", parser.errors);
        parsed
    }

    pub(super) fn test_parse_into_attr_or_binding(
        name: &str,
        value: &str,
    ) -> Option<AttributeOrBinding> {
        parse_binding_attribute(&format!(r#"{name}="{value}""#))
    }

    pub(super) fn parse_binding_attribute(attribute: &str) -> Option<AttributeOrBinding> {
        let (mut bindings, directives) = parse_attribute(attribute);
        assert!(bindings.len() <= 1, "{attribute}");
        assert!(directives.is_none(), "{attribute}");
        bindings.pop()
    }

    pub(super) fn test_parse_into_vue_directive(name: &str, value: &str) -> Box<VueDirectives> {
        let (bindings, directives) = parse_attribute(&format!(r#"{name}="{value}""#));
        assert!(bindings.is_empty(), "{name}");
        directives.expect("directives should exist")
    }

    pub(super) fn element(outcome: &ParseInspection) -> &ElementNode {
        let template = outcome.descriptor.template.as_ref().expect("template");
        let [Node::Element(el)] = template
            .content
            .as_inline()
            .expect("inline template")
            .as_slice()
        else {
            panic!(
                "expected one element root, got {:?}",
                template.content.as_inline().expect("inline template")
            );
        };
        el
    }

    /// `Span` back to the exact original bytes (base is `SOURCE_BASE = 1`).
    pub(super) fn at(source: &str, span: Span) -> &str {
        &source[(span.lo.0 - 1) as usize..(span.hi.0 - 1) as usize]
    }

    pub(super) fn directive_diags(
        outcome: &ParseInspection,
    ) -> Vec<(DirectiveKind, ParseErrorKind)> {
        outcome
            .diagnostics
            .iter()
            .filter_map(|d| match &d.context {
                Some(
                    ParseContext::DirectiveArgument(directive)
                    | ParseContext::DirectiveValue(directive)
                    | ParseContext::DirectiveModifier(directive),
                ) => Some((directive.clone(), d.kind.clone())),
                _ => None,
            })
            .collect()
    }
}
