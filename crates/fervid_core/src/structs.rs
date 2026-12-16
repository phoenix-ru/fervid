use swc_core::{
    common::{DUMMY_SP, Span, Spanned},
    ecma::{
        ast::{ArrowFunctionBody, Expr, Ident, Lit, Pat, Str},
        atoms::Atom,
    },
};

use crate::{ConstantTypes, ElementCodegenNode, ForCodegenNode};

pub type FervidAtom = Atom;

/// Creates an atom from a literal using SWC's inline storage and literal cache
#[macro_export]
macro_rules! fervid_atom {
    ($lit: literal) => {
        $crate::__swc_atom!($lit)
    };
}
#[macro_export]
macro_rules! wtf8_atom {
    ($lit: literal) => {{
        let atom: $crate::__Wtf8Atom = ::core::convert::Into::into($crate::__swc_atom!($lit));
        atom
    }};
}

pub trait IntoIdent {
    fn into_ident(self) -> Ident;
    fn into_ident_spanned(self, span: Span) -> Ident;
}

impl IntoIdent for FervidAtom {
    fn into_ident(self) -> Ident {
        Ident {
            span: DUMMY_SP,
            ctxt: Default::default(),
            sym: self,
            optional: false,
        }
    }
    fn into_ident_spanned(self, span: Span) -> Ident {
        Ident {
            span,
            ctxt: Default::default(),
            sym: self,
            optional: false,
        }
    }
}

/// A Node represents a part of the Abstract Syntax Tree (AST).
#[derive(Debug, Clone)]
pub enum Node {
    /// `Element` means that the node is a basic HTML tag node.
    ///
    /// `Element` has a starting `<tag>` with attributes,
    ///   zero or more children and a closing `</tag>` unless this node is self-closed `<tag />`.
    ///   The parser does not add any meaning to the discovered tag name,
    ///   as this logic is application-specific.
    Element(ElementNode),

    /// These nodes are the basic HTML text leaf nodes
    /// which can only contain static text.
    Text(FervidAtom, Span),

    /// Interpolation is a special syntax for Vue templates.
    ///
    /// It looks like this: `{{ some + js - expression }}`,
    /// where the content inside `{{` and `}}` delimiters is arbitrary.
    Interpolation(Interpolation),

    /// `Comment` is the vanilla HTML comment, which looks like this: `<-- this is comment -->`
    Comment(FervidAtom, Span),

    /// `ForNode` is a representation of a `v-for` node.
    /// This type is for ergonomics,
    /// i.e. to handle the wrapping of single/multiple iterable children
    For(ForNode),

    /// `ConditionalSeq` is a representation of `v-if`/`v-else-if`/`v-else` node sequence.
    /// Its children are the other `Node`s, this node is just a wrapper.
    ConditionalSeq(ConditionalNodeSequence),
}

/// Element node is a classic HTML node with some added functionality:
/// 1. Its starting tag can have Vue directives as attributes;
/// 2. It may have [`Node::Interpolation`] as a child;
/// 3. It has a `template_scope` assigned, which is responsible
///    for the correct compilation of dynamic bindings and expressions.
#[derive(Debug, Clone)]
pub struct ElementNode {
    /// Marks the node as either an Element (HTML tag), Builtin (Vue) or Component
    pub tag_type: ElementKind,
    pub starting_tag: StartingTag,
    pub children: Vec<Node>,
    pub template_scope: u32,
    pub patch_hints: PatchHints,
    pub span: Span,
    pub codegen_node: Option<Box<ElementCodegenNode>>,
    /// The element namespace.
    /// Defaults to HTML and should normally be HTML for most elements.
    pub namespace: Namespace,
    /// Spans of the element. `None` for synthetic nodes.
    pub spans: Option<ElementSpans>,
}

/// Element namespace resolved during parsing (design doc section 7).
/// Determined per element from parent namespace, parent tag, finalized
/// static attributes and the child tag, not one inherited XML flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Namespace {
    #[default]
    Html,
    Svg,
    MathMl,
}

/// Spans of an element for its start and end tags
#[derive(Debug, Clone, Copy)]
pub struct ElementSpans {
    /// Goes from the start tag's `<` till its `>`
    pub open: Span,

    /// The start tag name itself
    pub name: Span,

    /// Goes from the end tag's `<` till its `>`.
    /// None for self-closing, void or when end tag is missing
    pub close: Option<Span>,

    /// Name of the close tag
    pub close_name: Option<Span>,
}

#[derive(Debug, Clone, Copy, Default)]
pub enum ElementKind {
    Builtin(BuiltinType),
    #[default]
    Element,
    Component,
    Template,
}

impl ElementNode {
    /// Helper function for creating a minimal version of ElementNode. The type is `Element`
    pub fn new(starting_tag: StartingTag) -> Self {
        Self::new_with_children_and_type(starting_tag, vec![], ElementKind::Element)
    }
    /// Helper function for creating a minimal version of ElementNode with children. The type is `Element`
    pub fn new_with_children(starting_tag: StartingTag, children: Vec<Node>) -> Self {
        Self::new_with_children_and_type(starting_tag, children, ElementKind::Element)
    }
    /// Helper function for creating an ElementNode with children and tag type
    pub fn new_with_children_and_type(
        starting_tag: StartingTag,
        children: Vec<Node>,
        tag_type: ElementKind,
    ) -> Self {
        ElementNode {
            tag_type,
            starting_tag,
            children,
            template_scope: 0,
            patch_hints: Default::default(),
            span: DUMMY_SP,
            codegen_node: None,
            namespace: Namespace::default(),
            spans: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum BuiltinType {
    BaseTransition,
    Component,
    KeepAlive,
    Slot,
    Suspense,
    Teleport,
    Transition,
    TransitionGroup,
}

#[derive(Debug, Clone)]
pub struct ForNode {
    /// Vue stores source/value/key/index both directly and in parseResult, referring to
    /// the same expression objects. Rust keeps one owned representation instead
    pub parse_result: Box<ForParseResult>,
    /// Original element for normal v-for, original template children for template v-for
    pub children: Vec<Node>,
    /// Template scope containing value/key/index aliases
    pub template_scope: u32,
    /// Outer Fragment VNodeCall containing renderList
    pub codegen_node: Option<Box<ForCodegenNode>>,
    pub span: Span,
}

/// This is a synthetic node type only available after AST optimizations.
/// Its purpose is to make conditional code generation trivial
///
/// The `ConditionalNodeSequence` consists of:
/// - exactly one `v-if` `Node`;
/// - 0 or more `v-else-if` `Node`s;
/// - 0 or 1 `v-else` `Node`
#[derive(Debug, Clone)]
pub struct ConditionalNodeSequence {
    pub if_node: Box<Conditional>,
    pub else_if_nodes: Vec<Conditional>,
    pub else_node: Option<Box<Node>>,
    pub span: Span,
    pub key_base: usize,
}

/// A wrapper around a `Node` with a condition attached to it.
/// This is used in `v-if` and `v-else-if` nodes
#[derive(Debug, Clone)]
pub struct Conditional {
    pub condition: Expr,
    pub node: Node,
}

/// A special Vue `{{ expression }}`,
/// which would be rendered as a stringified value of executing said expression.
#[derive(Debug, Clone)]
pub struct Interpolation {
    pub value: Box<Expr>,
    pub template_scope: u32,
    pub patch_flag: bool,
    /// Raw inner content between the delimiters.
    /// TODO: Retire in favor of spans
    pub span: Span,
    /// Optional located syntax: outer delimiters, raw inner and trimmed
    /// expression ranges.
    /// Use `None` for synthetic interpolations.
    pub spans: Option<InterpolationSpans>,
}

/// Spans of the interpolation
#[derive(Debug, Clone, Copy)]
pub struct InterpolationSpans {
    /// Delimiters included: `{{ ... }}`
    pub outer: Span,
    /// Exact content between the delimiters
    pub raw: Span,
    /// `raw` trimmed of JS whitespace
    pub trimmed: Span,
}

/// Starting tag represents [`ElementNode`]'s tag name and attributes
#[derive(Debug, Clone)]
pub struct StartingTag {
    pub tag_name: FervidAtom,
    pub attributes: Vec<AttributeOrBinding>,
    pub directives: Option<Box<VueDirectives>>,
}

/// Denotes the basic attributes or bindings of a DOM element
/// As of directives, this only covers `v-bind` and `v-on`,
/// because they bind something to DOM.
/// `v-model` is not covered here because its code generation is not as trivial.
#[derive(Debug, Clone)]
pub enum AttributeOrBinding {
    /// `RegularAttribute` is a plain HTML attribute without any associated logic
    RegularAttribute {
        name: FervidAtom,
        value: Option<FervidAtom>,
        span: Span,
    },
    /// `v-bind` directive
    VBind(VBindDirective),
    /// `v-on` directive
    VOn(VOnDirective),
}

impl Spanned for AttributeOrBinding {
    fn span(&self) -> Span {
        match self {
            AttributeOrBinding::RegularAttribute { span, .. } => *span,
            AttributeOrBinding::VBind(v_bind) => v_bind.span,
            AttributeOrBinding::VOn(v_on) => v_on.span,
        }
    }
}

/// Describes a type which can be either a static &str or a js Expr.
/// This is mostly usable for dynamic binding scenarios.
/// ## Example
/// - `:foo="bar"` yields `StrOrExpr::Str(StaticStr { value: "foo".into(), .. })`;
/// - `:[baz]="qux"` yields `StrOrExpr::Expr` containing the identifier `baz`
#[derive(Debug, Clone)]
pub enum StrOrExpr {
    Str(StaticStr),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone)]
pub struct StaticStr {
    pub span: Span,
    pub value: FervidAtom,
}

impl From<FervidAtom> for StaticStr {
    fn from(value: FervidAtom) -> Self {
        Self {
            span: DUMMY_SP,
            value,
        }
    }
}

impl From<&str> for StaticStr {
    fn from(value: &str) -> Self {
        FervidAtom::from(value).into()
    }
}

impl From<StaticStr> for Str {
    fn from(value: StaticStr) -> Self {
        Self {
            span: value.span,
            value: value.value.into(),
            raw: None,
        }
    }
}

impl<'s> From<&'s str> for StrOrExpr {
    fn from(value: &'s str) -> StrOrExpr {
        StrOrExpr::Str(StaticStr {
            value: value.into(),
            span: DUMMY_SP,
        })
    }
}

impl From<FervidAtom> for StrOrExpr {
    fn from(value: FervidAtom) -> StrOrExpr {
        StrOrExpr::Str(StaticStr {
            value,
            span: DUMMY_SP,
        })
    }
}

impl From<StrOrExpr> for Expr {
    fn from(value: StrOrExpr) -> Self {
        match value {
            StrOrExpr::Str(s) => Expr::Lit(Lit::Str(s.into())),
            StrOrExpr::Expr(expr) => *expr,
        }
    }
}

impl Spanned for StrOrExpr {
    fn span(&self) -> Span {
        match self {
            StrOrExpr::Str(s) => s.span,
            StrOrExpr::Expr(expr) => expr.span(),
        }
    }
}

/// A helper structure attached to `ElementNode`s to handle Patch Flags
/// and contain the list of dynamic props.
#[derive(Debug, Default, Clone)]
pub struct PatchHints {
    /// Patch flags
    pub flags: PatchFlagsSet,
    /// Dynamic props
    pub props: Vec<FervidAtom>,
    /// Whether the node codegen needs to be surrounded by `(openBlock(),`
    pub should_use_block: bool,
}

flagset::flags! {
    /// From https://github.com/vuejs/core/blob/b8fc18c0b23be9a77b05dc41ed452a87a0becf82/packages/shared/src/patchFlags.ts
    #[derive(Default)]
    pub enum PatchFlags: i32 {
        /**
         * Indicates an element with dynamic textContent (children fast path)
         */
        Text = 1,

        /**
         * Indicates an element with dynamic class binding.
         */
        Class = 1 << 1,

        /**
         * Indicates an element with dynamic style
         * The compiler pre-compiles static string styles into static objects
         * + detects and hoists inline static objects
         * e.g. `style="color: red"` and `:style="{ color: 'red' }"` both get hoisted
         * as:
         * ```js
         * const style = { color: 'red' }
         * render() { return e('div', { style }) }
         * ```
         */
        Style = 1 << 2,

        /**
         * Indicates an element that has non-class/style dynamic props.
         * Can also be on a component that has any dynamic props (includes
         * class/style). when this flag is present, the vnode also has a dynamicProps
         * array that contains the keys of the props that may change so the runtime
         * can diff them faster (without having to worry about removed props)
         */
        Props = 1 << 3,

        /**
         * Indicates an element with props with dynamic keys. When keys change, a full
         * diff is always needed to remove the old key. This flag is mutually
         * exclusive with CLASS, STYLE and PROPS.
         */
        FullProps = 1 << 4,

        /**
         * Indicates an element that requires props hydration
         * (but not necessarily patching)
         * e.g. event listeners & v-bind with prop modifier
         */
        NeedHydration = 1 << 5,

        /**
         * Indicates a fragment whose children order doesn't change.
         */
        StableFragment = 1 << 6,

        /**
         * Indicates a fragment with keyed or partially keyed children
         */
        KeyedFragment = 1 << 7,

        /**
         * Indicates a fragment with unkeyed children.
         */
        UnkeyedFragment = 1 << 8,

        /**
         * Indicates an element that only needs non-props patching, e.g. ref or
         * directives (onVnodeXXX hooks). since every patched vnode checks for refs
         * and onVnodeXXX hooks, it simply marks the vnode so that a parent block
         * will track it.
         */
        #[default]
        NeedPatch = 1 << 9,

        /**
         * Indicates a component with dynamic slots (e.g. slot that references a v-for
         * iterated value, or dynamic slot names).
         * Components with this flag are always force updated.
         */
        DynamicSlots = 1 << 10,

        /**
         * Indicates a fragment that was created only because the user has placed
         * comments at the root level of a template. This is a dev-only flag since
         * comments are stripped in production.
         */
        DevRootFragment = 1 << 11,

        /**
         * SPECIAL FLAGS -------------------------------------------------------------
         * Special flags are negative integers. They are never matched against using
         * bitwise operators (bitwise matching should only happen in branches where
         * patchFlag > 0), and are mutually exclusive. When checking for a special
         * flag, simply check patchFlag === FLAG.
         */

        /**
         * Indicates a hoisted static vnode. This is a hint for hydration to skip
         * the entire sub tree since static content never needs to be updated.
         */
        Hoisted = -1,
        /**
         * A special flag that indicates that the diffing algorithm should bail out
         * of optimized mode. For example, on block fragments created by renderSlot()
         * when encountering non-compiler generated slots (i.e. manually written
         * render functions, which should always be fully diffed)
         * OR manually cloneVNodes
         */
        Bail = -2,
    }
}

pub type PatchFlagsSet = flagset::FlagSet<PatchFlags>;

/// A structure which stores all the Vue directives of an `ElementNode`.
#[derive(Clone, Debug, Default)]
pub struct VueDirectives {
    pub custom: Vec<VCustomDirective>,
    pub v_cloak: Option<NameOnlyDirective>,
    pub v_else: Option<NameOnlyDirective>,
    pub v_else_if: Option<SimpleDirective>,
    pub v_for: Option<VForDirective>,
    pub v_html: Option<SimpleDirective>,
    pub v_if: Option<SimpleDirective>,
    pub v_memo: Option<SimpleDirective>,
    pub v_model: Vec<VModelDirective>,
    pub v_once: Option<NameOnlyDirective>,
    pub v_pre: Option<NameOnlyDirective>,
    pub v_show: Option<SimpleDirective>,
    pub v_slot: Option<VSlotDirective>,
    pub v_text: Option<SimpleDirective>,
}

/// A directive that requires one expression, such as `v-html` or `v-if`
#[derive(Clone, Debug)]
pub struct SimpleDirective {
    pub value: Box<Expr>,
    pub spans: Option<Box<SimpleDirectiveSpans>>,
}

/// A directive that is name-only, such as `v-else`, `v-cloak`, `v-once`, `v-pre`.
/// This can also be called "marker" directive.
#[derive(Clone, Debug)]
pub struct NameOnlyDirective {
    /// Full directive name (e.g. `v-else`)
    pub name_span: Span,
}

/// `v-for`
#[derive(Clone, Debug)]
pub struct VForDirective {
    pub parse_result: Box<ForParseResult>,
    pub patch_flags: PatchFlagsSet,
    pub span: Span,
    pub spans: Option<Box<SimpleDirectiveSpans>>,
}

#[derive(Clone, Debug)]
pub struct ForParseResult {
    /// Iteration source: `bar` in `v-for="foo in bar"`
    pub source: Box<Expr>,
    /// Value alias: `foo` in `v-for="foo in bar"`
    pub value: Box<Pat>,
    /// Key alias: `bar` in `v-for="(foo, bar) in baz"`. This is not the vnode `key` prop
    pub key: Option<Box<Pat>>,
    /// Object index alias: `baz` in `v-for="(foo, bar, baz) in qux"`
    pub index: Option<Box<Pat>>,
    /// Whether expression transformation has already happened
    pub finalized: bool,
    /// Whether the finalized result was dynamic (i.e. used scope variables)
    pub finalized_is_dynamic: bool,
    /// Constant classification of the source before identifier rewriting
    pub source_const_type: ConstantTypes,
}

/// `v-on` and its shorthand `@`
#[derive(Clone, Debug)]
pub struct VOnDirective {
    /// What event to listen to. If None, it is equivalent to `v-on="..."`.
    pub event: Option<StrOrExpr>,
    /// What is the handler to use. If None, `modifiers` must not be empty.
    /// The parser enforces `Expr` for argumentless `v-on`.
    pub handler: Option<ArrowFunctionBody>,
    /// A list of modifiers after the dot, e.g. `stop` and `prevent` in `@click.stop.prevent="handleClick"`
    pub modifiers: Vec<FervidAtom>,
    /// Byte location in source
    pub span: Span,
    /// Spans of the directive
    pub spans: Option<Box<DirectiveSpans>>,
}

/// `v-bind` and its shorthand `:`
#[derive(Clone, Debug)]
pub struct VBindDirective {
    /// Attribute name to bind. If None, it is equivalent to `v-bind="..."`.
    pub argument: Option<StrOrExpr>,
    /// Attribute value, e.g. `smth` in `:attr="smth"`
    pub value: Box<Expr>,
    /// .camel modifier
    pub is_camel: bool,
    /// .prop modifier
    pub is_prop: bool,
    /// .attr modifier
    pub is_attr: bool,
    /// Byte location in source
    pub span: Span,
    /// Value constant type
    pub const_type: ConstantTypes,
    /// Spans of the directive
    pub spans: Option<Box<DirectiveSpans>>,
}

/// Full locations of a parsed directive.
/// This primarily applies to directives which support arguments, modifiers,
/// shorthands. For other directives (like v-for) use [SimpleDirectiveSpans]
#[derive(Clone, Debug, PartialEq)]
pub struct DirectiveSpans {
    /// Whole attribute: from the first name byte through the end of the value
    pub whole: Span,
    /// Full directive name (e.g. `@click.stop`, `v-bind:foo`)
    pub name: Span,
    /// Directive prefix syntax (e.g. `@`, `:`, `.`, `v-on`, `v-bind`)
    pub prefix: Span,
    /// Argument syntax/contents. `None` means no argument
    pub argument: Option<DirectiveArgumentSpans>,
    /// Modifier name ranges without their leading dots, in source order (e.g. `foo`, `bar`)
    pub modifiers: Vec<Span>,
    /// Value syntax/contents/trimmed. `None` means no value
    pub value: Option<DirectiveValueSpans>,
    /// Same-name shorthand (`:foo` without a value).
    /// The value expression is camelized from the static argument.
    pub shorthand_synthetic: bool,
}

/// Simplified locations of a parsed directive.
/// This is a smaller version of [DirectiveSpans] tailored to directives
/// which do not have argument, modifiers or shorthands (e.g. v-for, v-html, and others).
#[derive(Clone, Debug, PartialEq)]
pub struct SimpleDirectiveSpans {
    /// Whole attribute: from the first name byte through the end of the value
    pub whole: Span,
    /// Full directive name (e.g. `v-for`)
    pub name: Span,
    /// Value syntax/contents/trimmed. `None` means no value
    pub value: Option<DirectiveValueSpans>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DirectiveArgumentSpans {
    /// `[expr]` with brackets for dynamic arguments; equals `content`
    /// for static arguments
    pub outer: Span,
    /// Argument text between the brackets, or the full static argument
    pub content: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DirectiveValueSpans {
    /// Value syntax. Quoted values include both quotes, unquoted values
    /// equal the content range
    pub syntax: Span,
    /// Raw inner content. Entities and spaces preserved
    pub content: Span,
    /// `content` trimmed of JS whitespace, incl. decoded whitespace.
    /// Empty when content is blank
    pub trimmed: Span,
}

/// `v-model`
#[derive(Clone, Debug)]
pub struct VModelDirective {
    /// What to apply v-model to, e.g. `first-name` in `v-model:first-name="first"`
    pub argument: Option<StrOrExpr>,
    /// The binding of a `v-model`, e.g. `userInput` in `v-model="userInput"`
    pub value: Box<Expr>,
    /// The handler to generate for the directive, e.g. `$event => (msg.value = $event)`
    pub update_handler: Option<Box<Expr>>,
    /// `lazy` and `trim` in `v-model.lazy.trim`
    pub modifiers: Vec<FervidAtom>,
    pub span: Span,
    /// Byte locations of directive syntax, when available
    pub spans: Option<Box<DirectiveSpans>>,
}

/// `v-slot`
#[derive(Clone, Debug)]
pub struct VSlotDirective {
    pub slot_name: Option<StrOrExpr>,
    /// What bindings are provided to slot children, e.g. `value` in `v-slot="{ value }"`
    pub value: Vec<Pat>,
    /// Byte locations of directive syntax, when available
    pub spans: Option<Box<DirectiveSpans>>,
}

/// A custom directive defined by a user.
#[derive(Debug, Default, Clone)]
pub struct VCustomDirective {
    /// `foo` in `v-foo`
    pub name: FervidAtom,
    /// `bar` in `v-foo:bar`
    pub argument: Option<StrOrExpr>,
    /// `baz` and `qux` in `v-foo:bar.baz.qux`
    pub modifiers: Vec<FervidAtom>,
    /// `loremIpsum` in `v-foo="loremIpsum"`
    pub value: Option<Box<Expr>>,
    /// Span of the whole directive
    pub span: Span,
    /// Byte locations of directive syntax, when available
    pub spans: Option<Box<DirectiveSpans>>,
}

/// The type of a binding (or identifier) which is used to show where this binding came from,
/// e.g. `Data` is for Options API `data()`, `SetupRef` if for `ref`s and `computed`s in Composition API.
///
/// <https://github.com/vuejs/core/blob/020851e57d9a9f727c6ea07e9c1575430af02b73/packages/compiler-core/src/options.ts#L76>
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BindingTypes {
    /// returned from data()
    Data,
    /// declared as a prop
    Props,
    /// a local alias of a `<script setup>` destructured prop.
    /// the original is stored in __propsAliases of the bindingMetadata object.
    PropsAliased,
    /// a let binding (may or may not be a ref)
    SetupLet,
    /// a const binding that can never be a ref.
    /// these bindings don't need `unref()` calls when processed in inlined
    /// template expressions.
    SetupConst,
    /// a const binding that does not need `unref()`, but may be mutated.
    SetupReactiveConst,
    /// a const binding that may be a ref
    SetupMaybeRef,
    /// bindings that are guaranteed to be refs
    SetupRef,
    /// declared by other options, e.g. computed, inject
    Options,
    /// a literal constant, e.g. 'foo', 1, true
    LiteralConst,

    // Introduced by fervid:
    /// a `.vue` import or `defineComponent` call
    Component,
    /// an import which is not a `.vue` or `from 'vue'`
    Imported,
    /// a variable from the template
    TemplateLocal,
    /// a variable in the global Javascript context, e.g. `Array` or `undefined`
    JsGlobal,
    /// a non-resolved variable, presumably from the global Vue context
    Unresolved,
}

/// Mode with which the template is attached to the exported SFC object.
#[derive(Debug, Default)]
pub enum TemplateGenerationMode {
    /// Applies the transformation as if the template is rendered inline
    /// and variables are directly accessible in the function scope.
    /// For example, if there is `const foo = ref(0)`, then `foo` will be transformed to `foo.value`.
    /// Non-ref bindings and literal constants will remain untouched.
    Inline,

    /// Applies the transformation as if the template is inside a
    /// `function render(_ctx, _cache, $props, $setup, $data, $options)`.\
    /// Variable access will be translated to object property access,
    /// e.g. `const foo = ref(0)` and `foo.bar` -> `$setup.foo.bar`.
    #[default]
    RenderFn,
}

impl VBindDirective {
    pub fn new(argument: Option<StrOrExpr>, value: Box<Expr>) -> Self {
        VBindDirective {
            argument,
            value,
            is_camel: false,
            is_prop: false,
            is_attr: false,
            span: DUMMY_SP,
            const_type: ConstantTypes::NotConstant,
            spans: None,
        }
    }
}

impl TemplateGenerationMode {
    pub fn is_inline(&self) -> bool {
        matches!(self, TemplateGenerationMode::Inline)
    }
}

impl From<DirectiveSpans> for SimpleDirectiveSpans {
    fn from(value: DirectiveSpans) -> SimpleDirectiveSpans {
        SimpleDirectiveSpans {
            whole: value.whole,
            name: value.name,
            value: value.value,
        }
    }
}

impl Spanned for Node {
    fn span(&self) -> Span {
        match self {
            Node::Element(element_node) => element_node.span,
            Node::Text(_atom, span) => *span,
            Node::Interpolation(interpolation) => interpolation.span,
            Node::Comment(_atom, span) => *span,
            Node::For(for_node) => for_node.span,
            Node::ConditionalSeq(conditional_node_sequence) => conditional_node_sequence.span,
        }
    }
}
