use enum_as_inner::EnumAsInner;
use swc_core::{common::Span, ecma::ast::Module};

use crate::{ElementSpans, FervidAtom, Node, StartingTag, StaticStr};

#[derive(Debug, Default, Clone)]
pub struct SfcDescriptor {
    pub template: Option<SfcTemplateBlock>,
    pub script_options: Option<SfcScriptBlock>,
    pub script_setup: Option<SfcScriptBlock>,
    pub styles: Vec<SfcStyleBlock>,
    pub custom_blocks: Vec<SfcCustomBlock>,

    /// Whether there is a :slotted or ::v-slotted style
    pub slotted: bool,
}

#[derive(Clone, Debug)]
pub struct SfcTemplateBlock {
    pub lang: FervidAtom,
    pub content: SfcTemplateContent,
    /// The body of the block, excluding its tags
    pub content_span: Span,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct SfcScriptBlock {
    pub lang: SfcScriptLang,
    pub content: SfcScriptContent,
    pub is_setup: bool,
    /// The body of the block, excluding its tags
    pub content_span: Span,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct SfcStyleBlock {
    pub lang: FervidAtom,
    pub content: SfcStyleContent,
    pub is_scoped: bool,
    pub is_module: bool,
    /// The body of the block, excluding its tags
    pub content_span: Span,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct SfcCustomBlock {
    pub name: FervidAtom,
    pub starting_tag: StartingTag,
    pub content: StaticStr,
    pub spans: ElementSpans,
    /// Whole span
    pub span: Span,
}

#[derive(Clone, Debug, EnumAsInner)]
pub enum SfcScriptContent {
    /// When the content is inside the SFC and was parsed
    Inline(Box<Module>),

    /// When the content is linked via `src`, stores the value of `src`
    External(StaticStr),
}

#[derive(Clone, Debug, EnumAsInner)]
pub enum SfcTemplateContent {
    /// When the content is inside the SFC and was parsed
    Inline(Vec<Node>),

    /// When the content is inside the SFC and was skipped (e.g. <template lang="pug">)
    Raw(StaticStr),

    /// When the content is linked via `src`, stores the value of `src`
    External(StaticStr),
}

#[derive(Clone, Debug, EnumAsInner)]
pub enum SfcStyleContent {
    /// When the content is inside the SFC
    Inline(StaticStr),

    /// When the content is linked via `src`, stores the value of `src`
    External(StaticStr),
}

#[derive(Clone, Debug)]
pub enum SfcScriptLang {
    Es,
    Typescript,
}

#[derive(Clone, Debug)]
pub struct SfcAttribute {
    pub name: FervidAtom,
    pub value: Option<FervidAtom>,
    pub span: Span,
}
