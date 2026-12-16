mod custom_directive;
mod directive;
mod legacy;
mod simple_directives;
mod v_for;
mod v_model;
mod v_on;
mod v_slot;

#[cfg(test)]
mod test_utils {
    use fervid_core::{ElementNode, Node};
    use swc_core::common::Span;

    use crate::structs::{DirectiveKind, SfcParseOptions};
    use crate::tests::{ParseInspection, parse_sfc_recoverable};
    use crate::{ParseContext, ParseErrorKind};

    /// One template element root with its attributes; the source must
    /// otherwise parse clean unless the test inspects diagnostics.
    pub(super) fn parse(source: &str) -> ParseInspection {
        let outcome = parse_sfc_recoverable(source, &SfcParseOptions::default());
        assert!(outcome.hard_error.is_none(), "{:?}", outcome.hard_error);
        outcome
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
