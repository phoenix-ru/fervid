use std::borrow::Cow;

use fervid_core::{
    AttributeOrBinding, BindingTypes, BuiltinType, CallExpression, ComponentBinding, ConstantTypes,
    CustomDirectiveBinding, ElementCodegenNode, ElementCodegenValue, ElementKind, ElementNode,
    ExpressionNode, ExpressionPropNameNode, FervidAtom, IntoIdent, JsChildNode, Node, PatchFlags,
    PatchHints, Property, PropsExpression, SimpleExpressionNode, SimpleExpressionPropNameNode,
    StartingTag, StrOrExpr, VCustomDirective, VNodeCall, VNodeCallTag, VNodeChildren, VueImports,
    create_array_expression, create_call_expression, create_object_expression,
    create_object_property, create_simple_expression_bool, create_simple_expression_propname,
    create_simple_expression_str, fervid_atom, str_to_propname,
};
use flagset::FlagSet;
use fxhash::FxHashMap;
use phf::phf_set;
use swc_core::{
    common::{DUMMY_SP, Span, Spanned, util::take::Take},
    ecma::ast::{
        ArrayLit, ArrowFunctionBody, Bool, CallExpr, Callee, Expr, ExprOrSpread, Ident, IdentName,
        KeyValueProp, Lit, MemberExpr, MemberProp, Number, ObjectLit, Prop, PropOrSpread, Str,
        UnaryExpr, UnaryOp,
    },
};

use crate::{
    BindingsHelper, SetupBinding, TransformSfcContext,
    error::{TemplateError, TemplateErrorKind, TransformError},
    script::utils::is_static,
    template::{
        core::v_slot::build_slots,
        directive_transforms::{BuiltinRuntimeDirective, DirectiveTransforms},
        expr_transform::BindingsHelperTransform,
        node_transforms::TransformNodeState,
        utils::{
            find_prop, is_core_component, is_static_arg_of, to_camel_case, to_pascal_case,
            to_valid_asset_id,
        },
    },
    utils::capitalize_camelize,
};

pub enum RuntimeDirective {
    Builtin(BuiltinRuntimeDirective),
    Custom(VCustomDirective),
}

pub struct BuildPropsResult {
    // CallExpression | ObjectExpression | ExpressionNode
    pub props: Option<PropsExpression>,
    pub directives: Vec<RuntimeDirective>,
    // Patch `flags`, `dynamicPropNames` and `shouldUseBlock` are all inside PatchHints
    pub patch_hints: PatchHints,
    pub needs_patch: bool,
    pub is_block_required: bool,
}

#[derive(Default)]
pub struct PatchMarkers {
    pub dynamic_prop_names: Vec<FervidAtom>,
    pub flags: FlagSet<PatchFlags>,
    pub has_class_binding: bool,
    pub has_dynamic_keys: bool,
    pub has_hydration_event_binding: bool,
    pub has_ref: bool,
    pub has_runtime_directives: bool,
    pub has_style_binding: bool,
    pub has_vnode_hook: bool,
    pub should_use_block: bool,
    pub is_block_required: bool,
}

pub fn post_transform_element_node(
    node: &mut Node,
    ctx: &mut TransformSfcContext,
    state: &mut TransformNodeState,
) {
    let Node::Element(node) = node else {
        return;
    };

    let (is_component, vnode_tag) = match node.tag_type {
        ElementKind::Template | ElementKind::Builtin(BuiltinType::Slot) => return,
        ElementKind::Component | ElementKind::Builtin(BuiltinType::Component) => {
            (true, resolve_component_type(node, ctx, false))
        }
        ElementKind::Builtin(builtin_type) => (true, VNodeCallTag::Builtin(builtin_type)),
        ElementKind::Element => (
            false,
            VNodeCallTag::Expr(Box::new(Expr::Lit(Lit::Str(Str::from(
                node.starting_tag.tag_name.to_owned(),
            ))))),
        ),
    };

    let tag = node.starting_tag.tag_name.to_owned();
    let is_dynamic_component = matches!(vnode_tag, VNodeCallTag::CallExpression(_));

    let mut should_use_block = is_dynamic_component
        || matches!(&vnode_tag, VNodeCallTag::Builtin(BuiltinType::Teleport | BuiltinType::Suspense))
        // <svg> and <foreignObject> must be forced into blocks so that block
        // updates inside get proper isSVG flag at runtime. (#639, #643)
        // This is technically web-specific, but splitting the logic out of core
        // leads to too much unnecessary complexity.
        || (!is_component && matches!(tag.as_str(), "svg" | "foreignObject" | "math"));

    let mut vnode_props: Option<PropsExpression> = None;
    let mut vnode_directives: Option<ArrayLit> = None;
    let mut vnode_children: Option<VNodeChildren> = None;
    let mut patch_hints = PatchHints::default();
    let mut needs_patch = false;
    let mut is_block_required = false;

    // v-bind/v-on live in attributes, while other directives live in VueDirectives.
    // Both can produce vnode props, patch flags, or runtime directive arrays.
    let has_props_or_directives = !node.starting_tag.attributes.is_empty()
        || node
            .starting_tag
            .directives
            .as_deref()
            .is_some_and(|directives| {
                directives.v_html.is_some()
                    || directives.v_text.is_some()
                    || directives.v_show.is_some()
                    || !directives.v_model.is_empty()
                    || directives.v_slot.is_some()
                    || !directives.custom.is_empty()
            });

    // Props
    if has_props_or_directives {
        let props_build_result = build_props(
            node,
            ctx,
            state,
            &[],
            is_component,
            is_dynamic_component,
            false,
        );

        vnode_props = props_build_result.props;
        should_use_block |= props_build_result.patch_hints.should_use_block;
        patch_hints = props_build_result.patch_hints;
        needs_patch = props_build_result.needs_patch;
        is_block_required = props_build_result.is_block_required;

        if !props_build_result.directives.is_empty() {
            // Convert runtime directives into array-of-arrays
            let directives_array_elements = props_build_result
                .directives
                .into_iter()
                .map(|dir| {
                    Some(ExprOrSpread {
                        spread: None,
                        expr: Box::new(Expr::Array(build_directive_args(dir, ctx))),
                    })
                })
                .collect();
            vnode_directives = Some(ArrayLit {
                span: DUMMY_SP,
                elems: directives_array_elements,
            });
        }
    }

    // Children
    if !node.children.is_empty() {
        if matches!(vnode_tag, VNodeCallTag::Builtin(BuiltinType::KeepAlive)) {
            // Although a built-in component, we compile KeepAlive with raw children
            // instead of slot functions so that it can be used inside Transition
            // or other Transition-wrapping HOCs.
            // To ensure correct updates with block optimizations, we need to:
            // 1. Force keep-alive into a block. This avoids its children being
            //    collected by a parent block.
            should_use_block = true;
            // 2. Force keep-alive to always be updated, since it uses raw children.
            patch_hints.flags |= PatchFlags::DynamicSlots;
            if !ctx.bindings_helper.is_prod && node.children.len() > 1 {
                let span = Span {
                    lo: node
                        .children
                        .first()
                        .map(|child| child.span_lo())
                        .unwrap_or_else(|| node.span.lo),
                    hi: node
                        .children
                        .last()
                        .map(|child| child.span_hi())
                        .unwrap_or_else(|| node.span.hi),
                };
                ctx.errors
                    .push(TransformError::TemplateError(TemplateError {
                        span,
                        kind: TemplateErrorKind::KeepAliveInvalidChildren,
                    }));
            }
        }

        let should_build_as_slots = is_component
            && !matches!(
                vnode_tag,
                VNodeCallTag::Builtin(
                    // Teleport is not a real component and has dedicated runtime handling
                    BuiltinType::Teleport
                    // explained above.
                    | BuiltinType::KeepAlive
                )
            );

        if should_build_as_slots {
            let slots = build_slots(node, ctx);
            if slots.has_dynamic_slots {
                patch_hints.flags |= PatchFlags::DynamicSlots;
            }
            vnode_children = Some(VNodeChildren::Slots(slots));
        } else if node.children.len() == 1
            && !matches!(
                vnode_tag,
                VNodeCallTag::Builtin(BuiltinType::Teleport | BuiltinType::KeepAlive)
            )
        {
            let child = &node.children[0];
            // Note: Official implementation additionally checks for COMPOUND_EXPRESSION here
            // This is done because text + interpolation nodes are joined into a single COMPOUND_EXPRESSION node
            // https://github.com/vuejs/core/blob/623bfb29a23c36bf935e7faefa64d1baa69d465c/packages/compiler-core/src/transforms/transformElement.ts#L181-L201
            // TODO: Fervid doesn't yet merge Text nodes into a compound node
            // TODO: Consider constant type instead
            let mut has_dynamic_text_child = false;
            if let Node::Interpolation(interpolation) = child {
                has_dynamic_text_child = true;
                if interpolation.patch_flag {
                    patch_hints.flags |= PatchFlags::Text;
                }
            }
            if has_dynamic_text_child || matches!(child, Node::Text(_, _)) {
                vnode_children = Some(VNodeChildren::UseFirstChildTextNode);
            } else {
                vnode_children = Some(VNodeChildren::UseElementChildren);
            }
        } else {
            vnode_children = Some(VNodeChildren::UseElementChildren);
        }
    }

    // Patch flag for HTML elements which only contain interpolation and text,
    // e.g. `<p>{{ msg }}</p>`.
    // Does not apply to components or child-less elements
    if matches!(node.tag_type, ElementKind::Element) {
        let mut is_children_text_only = true;
        let mut has_dynamic_interpolation = false;

        for child in node.children.iter() {
            match child {
                Node::Interpolation(interpolation) if interpolation.patch_flag => {
                    has_dynamic_interpolation = true
                }
                Node::Text(..) | Node::Interpolation(..) => {}
                _ => {
                    is_children_text_only = false;
                    break;
                }
            }
        }

        if is_children_text_only && has_dynamic_interpolation {
            patch_hints.flags |= PatchFlags::Text;
        }
    }

    // PatchFlag & dynamicPropNames
    // Note: stringification is not done here
    needs_patch = needs_patch
        && (patch_hints.flags.is_empty() || patch_hints.flags == PatchFlags::NeedHydration);

    node.codegen_node = Some(Box::new(ElementCodegenNode {
        value: ElementCodegenValue::VNodeCall(Box::new(VNodeCall {
            tag: vnode_tag,
            props: vnode_props,
            children: vnode_children,
            patch_hints,
            directives: vnode_directives,
            needs_patch,
            is_block_required,
            is_block: should_use_block,
            disable_tracking: false,
            is_component,
        })),
        cache: Default::default(),
    }));
}

/// https://github.com/vuejs/core/blob/aac7e1898907445c8f89b22047a9bfcf0a6e91b8/packages/compiler-core/src/transforms/transformElement.ts#L227-L320
fn resolve_component_type(
    node: &mut ElementNode,
    ctx: &mut TransformSfcContext,
    ssr: bool,
) -> VNodeCallTag {
    let mut tag = Cow::Borrowed(&node.starting_tag.tag_name);

    // 1. Dynamic `<component>` builtin
    let is_explicit_dynamic = is_component_tag(&node.starting_tag);

    // Find the `is` or `:is` attribute of the `<component>`
    let is_prop = find_prop(node, "is", false, true);

    if let Some(is_prop) = is_prop {
        if is_explicit_dynamic {
            // Expression to put as the first argument to `resolveDynamicComponent()`
            let mut exp: Option<ExpressionNode> = None;
            if let AttributeOrBinding::RegularAttribute { value, span, .. } = is_prop {
                exp = value.as_ref().map(|value| {
                    ExpressionNode::SimpleExpression(create_simple_expression_str(
                        value.clone(),
                        true,
                        *span,
                    ))
                });
            } else if let AttributeOrBinding::VBind(v_bind_directive) = is_prop {
                // Note: we assume this is a simple expression while we don't have this information
                exp = Some(ExpressionNode::SimpleExpression(SimpleExpressionNode {
                    ast: v_bind_directive.value.clone(),
                    is_static: false,
                    const_type: ConstantTypes::NotConstant,
                    is_handler_key: false,
                }));
                // Note: the official transform handles `:is` shorthand expansion (`:is` -> `:is="is"`)
                // and transformation, but Fervid already expands the shorthands during parsing
            }

            // resolveDynamicComponent(is_attribute)
            if let Some(exp) = exp {
                return VNodeCallTag::CallExpression(create_call_expression(
                    ctx.bindings_helper
                        .helper(VueImports::ResolveDynamicComponent),
                    vec![JsChildNode::ExpressionNode(Box::new(exp))],
                    DUMMY_SP,
                ));
            }
        } else if let AttributeOrBinding::RegularAttribute {
            value: Some(value), ..
        } = is_prop
            && let Some(value_without_prefix) = value.strip_prefix("vue:")
        {
            // <button is="vue:xxx">
            // if not <component>, only is value that starts with "vue:" will be
            // treated as component by the parse phase and reach here, unless it's
            // compat mode where all is values are considered components
            tag = Cow::Owned(FervidAtom::from(value_without_prefix));
        }
    }

    // 2. Built-in component (Teleport, Transition, KeepAlive, Suspense...)
    if let Some(built_in) = is_core_component(&tag) {
        // built-ins are simply fallthroughs / have special handling during ssr
        // so we don't need to import their runtime equivalents
        if !ssr {
            ctx.bindings_helper.helper(built_in.into());
        }
        return VNodeCallTag::Builtin(built_in);
    }

    // 3. User component (from setup bindings)
    // Note: `resolve_component_setup_reference` already handles `.` inside component name
    if let Some(resolved_from_setup) = resolve_component_setup_reference(ctx, &tag) {
        return VNodeCallTag::Expr(resolved_from_setup);
    }

    // 4 & 5 common
    // _component_ prefix plus tag name
    let tag_ident = FervidAtom::from(to_valid_asset_id(&tag, "component")).into_ident();
    ctx.bindings_helper.helper(VueImports::ResolveComponent);

    // 4. Self referencing component (inferred from filename)
    if let Some(self_name) = ctx.get_self_name() {
        // vuejs-core compares `capitalize(camelize(tag)) === selfName`
        // `to_pascal_case` wrongly folds hyphens that `/-\w/g` preserves (e.g. `my--comp`)
        let mut pascal_name = String::with_capacity(tag.len());
        capitalize_camelize(&tag, &mut pascal_name);
        if pascal_name == self_name {
            ctx.bindings_helper.components.insert(
                tag.into_owned(),
                ComponentBinding::RuntimeResolved(
                    Box::new(tag_ident.to_owned()),
                    /* is_self_reference = */ true,
                ),
            );

            return VNodeCallTag::Expr(Box::new(Expr::Ident(tag_ident)));
        }
    }

    // 5. User component (resolve)
    ctx.bindings_helper.components.insert(
        tag.into_owned(),
        ComponentBinding::RuntimeResolved(Box::new(tag_ident.to_owned()), false),
    );
    VNodeCallTag::Expr(Box::new(Expr::Ident(tag_ident)))
}

// TODO: This duplicates `TemplateVisitor::maybe_resolve_component`, clean up the other implementation
/// This is a custom implementation of `resolveSetupReference`
/// which is tailored for components and caches the result in `ctx.bindings_helper.components`
/// for compatibility with the existing codegen.
/// It also utilizes `transform_expr` instead of a fixed transformation
/// for closer integration with the existing transform logic.
fn resolve_component_setup_reference(
    ctx: &mut TransformSfcContext,
    tag_name: &FervidAtom,
) -> Option<Box<Expr>> {
    // Check the existing (cached) resolutions.
    // Do nothing if found, regardless if it was previously resolved or not,
    // because the caller should handle the runtime resolution.
    match ctx.bindings_helper.components.get(tag_name) {
        Some(ComponentBinding::Resolved(resolved)) => return Some(resolved.to_owned()),
        Some(ComponentBinding::RuntimeResolved(resolved, _)) => {
            return Some(Box::new(Expr::Ident(resolved.as_ref().to_owned())));
        }
        Some(ComponentBinding::Unresolved) => return None,
        Some(ComponentBinding::Builtin(_)) => return None,
        None => {}
    }

    // If the tag name contains a dot, it won't be found in the bindings - look directly for a namespaced component
    // Example: `<Foo.Bar>`
    let namespace_dot_idx = tag_name.find('.');
    let found = match namespace_dot_idx {
        Some(dot_idx) => find_binding(&mut ctx.bindings_helper, &tag_name[..dot_idx]),
        None => find_binding(&mut ctx.bindings_helper, tag_name),
    };

    if let Some(found) = found {
        let mut resolved_to = Expr::Ident(found.sym.to_owned().into_ident());

        // For `Component` binding types, do not transform.
        // TODO I am not sure about `Imported` though,
        // the official compiler sees them as if `SetupMaybeRef` and transforms.
        let is_props_binding = matches!(found.binding_type, BindingTypes::Props);
        if matches!(found.binding_type, BindingTypes::Component) {
            let name = found.sym.to_owned();
            ctx.bindings_helper
                .used_bindings
                .insert(name, BindingTypes::Component);
        } else {
            // Use root scope, because static components are resolved using setup bindings
            ctx.bindings_helper.transform_expr(&mut resolved_to, 0);
        }

        // Vue's `resolveSetupReference` always unwraps props bindings for components,
        // both direct (`<Foo>` -> `_unref(__props["Foo"])`) and namespaced
        // (`<Foo.Example>` -> `_unref(__props["Foo"]).Example`).
        if is_props_binding {
            resolved_to = Expr::Call(CallExpr {
                span: DUMMY_SP,
                ctxt: Default::default(),
                callee: Callee::Expr(Box::new(Expr::Ident(
                    ctx.bindings_helper
                        .helper(VueImports::Unref)
                        .as_atom()
                        .into_ident(),
                ))),
                args: vec![ExprOrSpread {
                    spread: None,
                    expr: Box::new(resolved_to),
                }],
                type_args: None,
            });
        }

        // For namespaced components, add the second part (`Bar` in `<Foo.Bar>`)
        if let Some(dot_idx) = namespace_dot_idx {
            resolved_to = Expr::Member(MemberExpr {
                span: DUMMY_SP,
                obj: Box::new(resolved_to),
                prop: MemberProp::Ident(IdentName {
                    span: DUMMY_SP,
                    sym: FervidAtom::from(&tag_name[(dot_idx + 1)..]),
                }),
            })
        }

        // Was resolved
        ctx.bindings_helper.components.insert(
            tag_name.to_owned(),
            ComponentBinding::Resolved(Box::new(resolved_to.to_owned())),
        );

        Some(Box::new(resolved_to))
    } else {
        // Was not resolved
        ctx.bindings_helper
            .components
            .insert(tag_name.to_owned(), ComponentBinding::Unresolved);

        None
    }
}

fn find_binding<'a>(
    bindings_helper: &'a mut BindingsHelper,
    tag_name: &str,
) -> Option<&'a SetupBinding> {
    // `component-name`s like that should be transformed to `ComponentName`s
    let mut searched_pascal = String::with_capacity(tag_name.len());
    to_pascal_case(tag_name, &mut searched_pascal);

    // and to `componentName`
    let mut searched_camel = String::with_capacity(tag_name.len());
    to_camel_case(tag_name, &mut searched_camel);

    bindings_helper
        .setup_bindings
        .iter()
        .find(|binding| binding.sym == searched_pascal || binding.sym == searched_camel)

    // TODO Auto-importing the components can happen here
}

pub fn build_props(
    node: &mut ElementNode,
    ctx: &mut TransformSfcContext,
    state: &mut TransformNodeState,
    skip_attribute_indices: &[usize],
    is_component: bool,
    is_dynamic_component: bool,
    ssr: bool,
) -> BuildPropsResult {
    let mut properties: Vec<Property> = vec![];
    let mut merge_args: Vec<PropsExpression> = vec![];
    let mut runtime_directives: Vec<RuntimeDirective> = vec![];
    let element_span = node.span;
    let scope_to_use = state.current_scope;

    // Patch hints
    // https://github.com/vuejs/core/blob/75220c7995a13a483ae9599a739075be1c8e17f8/packages/compiler-core/src/transforms/transformElement.ts#L395
    let has_children = !node.children.is_empty();
    let mut patch_markers = PatchMarkers::default();

    macro_rules! push_merge_arg {
        ($arg: expr) => {
            push_merge_arg!();
            merge_args.push($arg);
        };
        () => {
            if !properties.is_empty() {
                merge_args.push(PropsExpression::ObjectExpression(Box::new(
                    create_object_expression(dedupe_properties(properties.take()), element_span),
                )));
                // Note: .take() clears properties already
            }
        };
    }

    macro_rules! push_ref_v_for_marker {
        () => {
            if ctx.directive_scopes.v_for > 0 {
                properties.push(create_object_property(
                    create_simple_expression_propname(fervid_atom!("ref_for"), true, DUMMY_SP)
                        .into(),
                    create_simple_expression_bool(true).into(),
                ));
            }
        };
    }

    // Cloning transforms is fine here due to the structure being optimized for it
    let transforms = ctx.directive_transforms.clone();

    macro_rules! transform_directive {
        ($transform_name: ident, $value: expr) => {
            if let Some(directive_transform_result) =
                transforms.$transform_name(ctx, state, $value, node)
            {
                if !ssr {
                    for prop in directive_transform_result.props.iter() {
                        analyze_patch_flag(
                            &prop,
                            &mut patch_markers,
                            is_component,
                            is_dynamic_component,
                        );
                    }
                }

                properties.extend(directive_transform_result.props);

                if let Some(runtime_directive) = directive_transform_result.runtime_directive {
                    runtime_directives.push(RuntimeDirective::Builtin(runtime_directive));
                }

                if directive_transform_result.remove_children {
                    node.children.clear();
                }
            }
        };
    }

    // Static attributes, `v-bind` and `v-on`
    for (attr_index, prop) in node.starting_tag.attributes.iter().enumerate() {
        // Skip the attribute if the option was provided.
        // This normally applies to `name` attribute for slots which is generated
        // not as a regular attribute.
        if skip_attribute_indices.contains(&attr_index) {
            continue;
        }

        match prop {
            AttributeOrBinding::RegularAttribute { name, value, span } => {
                let mut is_static = true;

                if name == "ref" {
                    patch_markers.has_ref = true;
                    push_ref_v_for_marker!();

                    // TODO: Use `binding_metadata` instead
                    // Get the binding type regardless of template generation mode to mark the ref as "used".
                    // This is the importUsageCheck behavior of the official compiler
                    let binding_type = if let Some(value) = value
                        && !value.is_empty()
                    {
                        ctx.bindings_helper
                            .get_var_binding_type(scope_to_use, value)
                    } else {
                        BindingTypes::Unresolved
                    };

                    // https://github.com/vuejs/core/blob/ee4cd78a06e6aa92b12564e527d131d1064c2cd0/packages/compiler-core/src/transforms/transformElement.ts#L506
                    // In inline mode there is no setupState object, so we can't use string
                    // keys to set the ref. Instead, we need to transform it to pass the
                    // actual ref.
                    if let Some(value) = value
                        && !value.is_empty()
                        && ctx.bindings_helper.template_generation_mode.is_inline()
                        && matches!(
                            binding_type,
                            BindingTypes::SetupLet
                                | BindingTypes::SetupRef
                                | BindingTypes::SetupMaybeRef
                                | BindingTypes::Imported
                        )
                    {
                        // TODO: Use value span instead of attr span
                        let value_span = span.to_owned();

                        is_static = false;
                        properties.push(create_object_property(
                            create_simple_expression_propname(
                                fervid_atom!("ref_key"),
                                true,
                                DUMMY_SP,
                            )
                            .into(),
                            create_simple_expression_str(value.to_owned(), true, value_span).into(),
                        ));
                    }
                }

                // skip is on <component>, or is="vue:xxx"
                if name == "is"
                    && (is_component_tag(&node.starting_tag)
                        || value.as_ref().is_some_and(|v| v.starts_with("vue:")))
                {
                    continue;
                }

                // TODO: Use name and value spans instead of the attribute span
                let name_span = span.to_owned();
                let value_span = span.to_owned();

                // `is_static = false` here means that we should produce Ident and not Str
                let value = if is_static {
                    create_simple_expression_str(
                        value.to_owned().unwrap_or_default(),
                        is_static,
                        value_span,
                    )
                    .into()
                } else {
                    SimpleExpressionNode {
                        ast: Box::new(Expr::Ident(
                            value.to_owned().unwrap_or_default().into_ident(),
                        )),
                        is_static,
                        const_type: ConstantTypes::NotConstant,
                        is_handler_key: false,
                    }
                    .into()
                };

                properties.push(create_object_property(
                    create_simple_expression_propname(name.to_owned(), true, name_span).into(),
                    value,
                ));
            }

            AttributeOrBinding::VBind(v_bind_directive) => {
                let arg = v_bind_directive.argument.as_ref();

                // Skip `:is` on <component>
                if is_static_arg_of(arg, "is") && is_component_tag(&node.starting_tag) {
                    continue;
                }

                // https://github.com/vuejs/core/issues/938: elements with dynamic keys should be forced into blocks
                if is_static_arg_of(arg, "key") {
                    patch_markers.should_use_block = true;
                }

                if is_static_arg_of(arg, "ref") {
                    push_ref_v_for_marker!();
                }

                // Special case for v-bind with no argument
                if arg.is_none() {
                    patch_markers.has_dynamic_keys = true;

                    // Expression is guaranteed to be present by the parser

                    // https://github.com/vuejs/core/issues/10696 in case a v-bind object contains ref
                    push_ref_v_for_marker!();

                    push_merge_arg!(PropsExpression::ExpressionNode(Box::new(
                        ExpressionNode::SimpleExpression(SimpleExpressionNode {
                            ast: v_bind_directive.value.to_owned(),
                            is_static: false,
                            const_type: ConstantTypes::NotConstant,
                            is_handler_key: false
                        })
                    )));
                    continue;
                }

                // Force hydration for v-bind with .prop modifier
                // https://github.com/vuejs/core/blob/8b479a89445868d474f17e2d837765e7c9ece5e4/packages/compiler-core/src/transforms/transformElement.ts#L694
                if v_bind_directive.is_prop {
                    patch_markers.flags |= PatchFlags::NeedHydration;
                }

                // TODO call the v-bind dispatcher for the directive transform
                // It should decide which function to call for the given context (csr/ssr)
                // For now only add csr and use todo! for ssr
                // Directory structure:
                // - core
                //   - v_bind.rs (needed?)
                // - dom
                //   - v_bind.rs
                // - ssr
                // dynamic_ctx.rs
                //   - fn v_bind_transform(prop, node, context)

                // Optimization: v-bind does not need runtime
                transform_directive!(transform_v_bind, v_bind_directive);
            }

            AttributeOrBinding::VOn(v_on_directive) => {
                // Skip v-on in SSR compilation
                if ssr {
                    continue;
                }

                // Inline before-update hooks need to force block so that it is invoked
                // before children
                // https://github.com/vuejs/core/blob/8b479a89445868d474f17e2d837765e7c9ece5e4/packages/compiler-core/src/transforms/transformElement.ts#L601-L612
                if has_children
                    && (is_static_arg_of(v_on_directive.event.as_ref(), "vue:before-update")
                        || is_static_arg_of(v_on_directive.event.as_ref(), "vue:beforeUpdate"))
                {
                    patch_markers.should_use_block = true;
                    patch_markers.is_block_required = true;
                }

                // Special case for v-on with no argument
                if v_on_directive.event.is_none() {
                    patch_markers.has_dynamic_keys = true;

                    // Parser should already enforce that v-on without an argument only accepts Expr
                    let Some(ArrowFunctionBody::Expr(ref expr)) = v_on_directive.handler else {
                        ctx.errors
                            .push(TransformError::TemplateError(TemplateError {
                                kind: TemplateErrorKind::VOnNoExpression,
                                span: v_on_directive.span,
                            }));
                        continue;
                    };

                    // Args
                    let mut to_handlers_args = Vec::with_capacity(2);
                    to_handlers_args.push(JsChildNode::ExpressionNode(Box::new(
                        ExpressionNode::SimpleExpression(SimpleExpressionNode {
                            ast: expr.to_owned(),
                            is_static: false,
                            const_type: ConstantTypes::NotConstant,
                            is_handler_key: false,
                        }),
                    )));

                    if !is_component {
                        to_handlers_args.push(JsChildNode::ExpressionNode(Box::new(
                            ExpressionNode::SimpleExpression(create_simple_expression_bool(true)),
                        )));
                    }

                    // v-on="obj" -> toHandlers(obj)
                    let to_handlers_expr =
                        PropsExpression::CallExpression(Box::new(CallExpression {
                            span: v_on_directive.span,
                            callee: ctx.bindings_helper.helper(VueImports::ToHandlers),
                            arguments: to_handlers_args,
                        }));

                    push_merge_arg!(to_handlers_expr);
                    continue;
                }

                let Some(directive_transform_result) =
                    transforms.transform_v_on(ctx, state, v_on_directive, node)
                else {
                    continue;
                };

                if !ssr {
                    for prop in directive_transform_result.props.iter() {
                        analyze_patch_flag(
                            prop,
                            &mut patch_markers,
                            is_component,
                            is_dynamic_component,
                        );
                    }
                }

                if let Some(true) = v_on_directive.event.as_ref().map(is_static_exp_str_or_expr) {
                    // Is static
                    properties.extend(directive_transform_result.props);
                } else {
                    push_merge_arg!(PropsExpression::ObjectExpression(Box::new(
                        create_object_expression(directive_transform_result.props, node.span)
                    )));
                };

                // Optimization: v-on does not need runtime
            }
        }
    }

    // Directives
    if let Some(directives) = node.starting_tag.directives.as_ref() {
        // Skip v-once/v-memo - they are handled by dedicated transforms.
        // Skip v-is

        if let Some(ref v_html) = directives.v_html {
            transform_directive!(transform_v_html, &v_html.value);
        }

        if let Some(ref v_text) = directives.v_text {
            transform_directive!(transform_v_text, &v_text.value);
        }

        if let Some(ref v_show) = directives.v_show {
            transform_directive!(transform_v_show, &v_show.value);
        }

        for v_model in directives.v_model.iter() {
            transform_directive!(transform_v_model, v_model);
        }

        // Skip v-slot - it is handled by its dedicated transform.
        if let Some(ref v_slot) = directives.v_slot
            && !is_component
        {
            let span = v_slot
                .spans
                .as_deref()
                .map_or(node.span, |spans| spans.whole);

            ctx.errors
                .push(TransformError::TemplateError(TemplateError {
                    span,
                    kind: TemplateErrorKind::VSlotMisplaced,
                }));
        }

        // User directives
        runtime_directives.reserve(directives.custom.len());
        for user_directive in directives.custom.iter() {
            runtime_directives.push(RuntimeDirective::Custom(user_directive.to_owned()));
            // Custom dirs may use beforeUpdate so they need to force blocks
            // to ensure before-update gets called before children update
            // https://github.com/vuejs/core/blob/8b479a89445868d474f17e2d837765e7c9ece5e4/packages/compiler-core/src/transforms/transformElement.ts#L718-L723
            if has_children {
                patch_markers.should_use_block = true;
                patch_markers.is_block_required = true;
            }
        }
    }

    let mut props_expression: Option<PropsExpression> = None;

    // Has v-bind="object" or v-on="object", wrap with mergeProps
    if !merge_args.is_empty() {
        // Close up any not-yet-merged props
        push_merge_arg!();

        if merge_args.len() > 1 {
            let merge_args = merge_args.into_iter().map(Into::into).collect();

            props_expression = Some(PropsExpression::CallExpression(Box::new(
                create_call_expression(
                    ctx.bindings_helper.helper(VueImports::MergeProps),
                    merge_args,
                    node.span,
                ),
            )));
        } else {
            // Single v-bind with nothing else - no need for a mergeProps call
            props_expression = merge_args.pop();
        }
    } else if !properties.is_empty() {
        props_expression = Some(PropsExpression::ObjectExpression(Box::new(
            create_object_expression(dedupe_properties(properties), node.span),
        )));
    }

    // PatchFlags analysis
    // https://github.com/vuejs/core/blob/8b479a89445868d474f17e2d837765e7c9ece5e4/packages/compiler-core/src/transforms/transformElement.ts#L751-L773
    if patch_markers.has_dynamic_keys {
        patch_markers.flags |= PatchFlags::FullProps;
    } else {
        if patch_markers.has_class_binding && !is_component {
            patch_markers.flags |= PatchFlags::Class;
        }
        if patch_markers.has_style_binding && !is_component {
            patch_markers.flags |= PatchFlags::Style;
        }
        if !patch_markers.dynamic_prop_names.is_empty() {
            patch_markers.flags |= PatchFlags::Props;
        }
        if patch_markers.has_hydration_event_binding {
            patch_markers.flags |= PatchFlags::NeedHydration;
        }
    }
    let needs_patch = (patch_markers.flags.is_empty()
        || patch_markers.flags == PatchFlags::NeedHydration)
        && (patch_markers.has_ref
            || patch_markers.has_vnode_hook
            || !runtime_directives.is_empty());
    if !patch_markers.should_use_block && needs_patch {
        patch_markers.flags |= PatchFlags::NeedPatch;
    }

    if let Some(props_expression_inner) = props_expression.take_if(|_| !ctx.in_ssr) {
        match props_expression_inner {
            // mergeProps call, do nothing
            PropsExpression::CallExpression(_) => {
                // Because we took the value, put it back
                props_expression = Some(props_expression_inner);
            }

            PropsExpression::ObjectExpression(mut object_lit) => {
                let mut class_prop = None;
                let mut style_prop = None;
                let mut has_dynamic_key = false;

                for prop in object_lit.properties.iter_mut() {
                    let key = &prop.key;

                    if let Some(static_exp) = get_static_exp(key) {
                        if static_exp.ast.sym == "class" {
                            class_prop = Some(prop);
                        } else if static_exp.ast.sym == "style" {
                            style_prop = Some(prop);
                        }
                    } else if !key.is_handler_key() {
                        has_dynamic_key = true;
                    }
                }

                if has_dynamic_key {
                    // Dynamic key binding, wrap with `normalizeProps`
                    let args = vec![JsChildNode::ObjectExpression(object_lit)];

                    props_expression = Some(PropsExpression::CallExpression(Box::new(
                        create_call_expression(
                            ctx.bindings_helper.helper(VueImports::NormalizeProps),
                            args,
                            DUMMY_SP,
                        ),
                    )));
                } else {
                    // No dynamic key
                    if let Some(class_prop) = class_prop
                        && !is_static_exp(&class_prop.value)
                    {
                        let class_prop_value = std::mem::replace(
                            &mut class_prop.value,
                            create_call_expression(
                                ctx.bindings_helper.helper(VueImports::NormalizeClass),
                                Vec::with_capacity(1),
                                DUMMY_SP,
                            )
                            .into(),
                        );

                        if let JsChildNode::CallExpression(ref mut call_expr) = class_prop.value {
                            call_expr.arguments.push(class_prop_value);
                        }
                    }

                    if let Some(style_prop) = style_prop {
                        // TODO This does an additional "is array" check, but `has_style_binding` already means `:style` was present.
                        // Here's what `compiler-core` says:
                        // v-bind:style and style both exist,
                        // v-bind:style with static literal object
                        if patch_markers.has_style_binding {
                            let style_prop_value = std::mem::replace(
                                &mut style_prop.value,
                                create_call_expression(
                                    ctx.bindings_helper.helper(VueImports::NormalizeStyle),
                                    Vec::with_capacity(1),
                                    DUMMY_SP,
                                )
                                .into(),
                            );

                            if let JsChildNode::CallExpression(ref mut call_expr) = style_prop.value
                            {
                                call_expr.arguments.push(style_prop_value);
                            }
                        }
                    }

                    // Because we took the value, put it back
                    props_expression = Some(PropsExpression::ObjectExpression(object_lit));
                }
            }

            // Single v-bind
            PropsExpression::ExpressionNode(expr) => {
                let args = vec![JsChildNode::CallExpression(Box::new(
                    create_call_expression(
                        ctx.bindings_helper.helper(VueImports::GuardReactiveProps),
                        vec![JsChildNode::ExpressionNode(expr)],
                        DUMMY_SP,
                    ),
                ))];

                props_expression = Some(PropsExpression::CallExpression(Box::new(
                    create_call_expression(
                        ctx.bindings_helper.helper(VueImports::NormalizeProps),
                        args,
                        DUMMY_SP,
                    ),
                )));
            }
        }
    }

    // TODO Finish the function but keep in mind that `buildProps` is called on node exit,
    // i.e. after all the children have been transformed.
    // I likely have to re-think the scoping mechanism and identifiers injection to accommodate for the change

    // The current design of `v-for` is quite convoluted, but the actual function which is executed is `processFor`
    // which manages the scope and identifiers and processes the code generation on exit,
    // the code generation itself is passed to `processFor` (TODO find a good compromise for supporting CSR + SSR),
    // and the implementation is doing the actual transform on children.

    // For some reason the implementation is surrounded in `createStructuralDirectiveTransform`
    // which basically filters the directive execution to elements only (probably does not apply to Fervid which has visit_element_node)
    // and ignores `vSlot` (why??) plus for some reason the transform is recursive?.. (probably not applying to Fervid which does not allow mutating the tree at random)

    BuildPropsResult {
        patch_hints: PatchHints {
            flags: patch_markers.flags,
            should_use_block: patch_markers.should_use_block,
            props: patch_markers.dynamic_prop_names,
        },
        props: props_expression,
        directives: runtime_directives,
        needs_patch,
        is_block_required: patch_markers.is_block_required,
    }
}

fn analyze_patch_flag(
    prop: &Property,
    patch_markers: &mut PatchMarkers,
    is_component: bool,
    is_dynamic_component: bool,
) {
    let Some(key) = get_static_exp(&prop.key) else {
        patch_markers.has_dynamic_keys = true;
        return;
    };

    let name = &key.ast.sym;

    let is_event_handler = is_on(name);
    let is_reserved = is_reserved_prop(name);

    if is_event_handler
        && (!is_component || is_dynamic_component)
        // omit the flag for click handlers because hydration gives click
        // dedicated fast path.
        && !name.eq_ignore_ascii_case("onclick")
        // omit v-model handlers
        && name != "onUpdate:modelValue"
        // omit onVnodeXXX hooks
        && !is_reserved
    {
        patch_markers.has_hydration_event_binding = true;
    }

    if is_event_handler && is_reserved {
        patch_markers.has_vnode_hook = true;
    }

    if name == "ref" {
        patch_markers.has_ref = true;
    }

    let mut value = Some(&prop.value);

    if is_event_handler && let JsChildNode::CallExpression(ref call_expr) = prop.value {
        // Handler wrapped with internal helper e.g. withModifiers(fn)
        // extract the actual expression
        value = call_expr.arguments.first();
    }

    // Skip if the prop is a cached handler or has constant value
    let can_return = match value {
        Some(JsChildNode::CacheExpression(_)) => true,
        // TODO: Move this to get_constant_type and use get_constant_type(...) > 0
        Some(JsChildNode::ExpressionNode(expr_node)) => match expr_node.as_ref() {
            ExpressionNode::SimpleExpression(simple) => {
                simple.const_type > ConstantTypes::NotConstant
            }
            ExpressionNode::CompoundExpression(compound) => is_static(&compound.ast),
        },
        Some(_) => false,
        None => true,
    };

    if can_return {
        return;
    }
    match name.as_str() {
        "ref" => {}
        "class" => patch_markers.has_class_binding = true,
        "style" => patch_markers.has_style_binding = true,
        x if x != "key" && !patch_markers.dynamic_prop_names.contains(name) => {
            patch_markers.dynamic_prop_names.push(name.to_owned());
        }
        _ => {}
    }

    if is_component
        && (name == "class" || name == "style")
        && !patch_markers.dynamic_prop_names.contains(name)
    {
        patch_markers.dynamic_prop_names.push(name.to_owned());
    }
}

/// Dedupe props in an object literal.
/// Literal duplicated attributes would have been warned during the parse phase,
/// however, it's possible to encounter duplicated `onXXX` handlers with different
/// modifiers. We also need to merge static and dynamic class / style attributes.
/// - onXXX handlers / style: merge into array
/// - class: merge into single expression with concatenation
fn dedupe_properties(properties: Vec<Property>) -> Vec<Property> {
    let mut known_props = FxHashMap::<FervidAtom, usize>::default();
    let mut deduped = Vec::<Property>::new();

    for prop in properties {
        let ExpressionPropNameNode::SimpleExpression(ref prop_key) = prop.key else {
            deduped.push(prop);
            continue;
        };

        if !prop_key.is_static {
            deduped.push(prop);
            continue;
        }

        let name = &prop_key.ast.sym;

        if let Some(existing) = known_props.get_mut(name).and_then(|v| deduped.get_mut(*v)) {
            if matches!(name.as_str(), "style" | "class") || is_on(name) {
                merge_as_array(existing, prop);
            }
        } else {
            let name = name.clone();
            let idx = deduped.len();
            deduped.push(prop);
            known_props.insert(name, idx);
        }
    }

    deduped
}

fn merge_as_array(existing: &mut Property, incoming: Property) {
    if let JsChildNode::ArrayExpression(ref mut array) = existing.value {
        array.elements.push(incoming.value);
    } else {
        let existing_value = std::mem::replace(
            &mut existing.value,
            JsChildNode::ArrayExpression(Box::new(create_array_expression(
                Vec::with_capacity(2),
                existing.span,
            ))),
        );
        if let JsChildNode::ArrayExpression(ref mut v) = existing.value {
            v.elements.push(existing_value);
            v.elements.push(incoming.value);
        };
    }
}

fn build_directive_args(dir: RuntimeDirective, ctx: &mut TransformSfcContext) -> ArrayLit {
    match dir {
        RuntimeDirective::Builtin(builtin_runtime_dir) => generate_directive_from_parts(
            ctx.bindings_helper
                .helper(builtin_runtime_dir.import)
                .as_atom()
                .into_ident()
                .into(),
            builtin_runtime_dir.value,
            builtin_runtime_dir.arg,
            builtin_runtime_dir.modifiers,
            DUMMY_SP,
        ),
        RuntimeDirective::Custom(custom_directive) => generate_directive_from_parts(
            get_custom_directive_ident(ctx, &custom_directive.name, DUMMY_SP),
            custom_directive.value,
            custom_directive.argument,
            custom_directive.modifiers,
            DUMMY_SP,
        ),
    }
}

/// Generates a generalized directive in form
/// `[
///   directive_ident,
///   directive_expression?,
///   directive_arg?,
///   { modifier1: true, modifier2: true }?
/// ]`.
///
/// This typically applies to custom directives, `v-show` and element `v-model`
fn generate_directive_from_parts(
    identifier: Expr,
    value: Option<Box<Expr>>,
    argument: Option<StrOrExpr>,
    modifiers: Vec<FervidAtom>,
    span: Span,
) -> ArrayLit {
    let has_argument = argument.is_some();
    let has_modifiers = !modifiers.is_empty();

    // Array and size hint
    let directive_arr_len_hint = if has_modifiers {
        4
    } else if has_argument {
        3
    } else if value.is_some() {
        2
    } else {
        1
    };
    let mut directive_arr = ArrayLit {
        span,
        elems: Vec::with_capacity(directive_arr_len_hint),
    };

    // Directive name
    // let directive_ident = self.get_custom_directive_ident(custom_directive.name, DUMMY_SP);
    directive_arr.elems.push(Some(ExprOrSpread {
        spread: None,
        expr: Box::new(identifier),
    }));

    // Tries to early exit if we reached the desired array length
    macro_rules! early_exit {
        ($desired: expr) => {
            if directive_arr_len_hint == $desired {
                return directive_arr;
            }
        };
    }

    early_exit!(1);

    // Write the value or `void 0`
    directive_arr.elems.push(Some(ExprOrSpread {
        spread: None,
        expr: if let Some(directive_value) = value {
            directive_value
        } else {
            Box::new(void0())
        },
    }));

    early_exit!(2);

    // Write the argument or `void 0`
    let directive_arg_expr = match argument {
        Some(StrOrExpr::Str(s)) => Box::new(Expr::Lit(Lit::Str(s.into()))),
        Some(StrOrExpr::Expr(expr)) => expr.to_owned(),
        None => Box::new(void0()),
    };
    directive_arr.elems.push(Some(ExprOrSpread {
        spread: None,
        expr: directive_arg_expr,
    }));

    early_exit!(3);

    // Write the modifiers object in form `{ mod1: true, mod2: true }`
    let mut modifiers_obj = ObjectLit {
        span: DUMMY_SP,
        props: Vec::with_capacity(modifiers.len()),
    };
    for modifier in modifiers.iter() {
        modifiers_obj
            .props
            .push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
                key: str_to_propname(modifier, DUMMY_SP),
                value: Box::new(Expr::Lit(Lit::Bool(Bool {
                    span: DUMMY_SP,
                    value: true,
                }))),
            }))))
    }
    directive_arr.elems.push(Some(ExprOrSpread {
        spread: None,
        expr: Box::new(Expr::Object(modifiers_obj)),
    }));

    directive_arr
}

fn get_custom_directive_ident(
    ctx: &mut TransformSfcContext,
    directive_name: &FervidAtom,
    span: Span,
) -> Expr {
    // Check directive existence and early exit
    let existing_directive_binding = ctx.bindings_helper.custom_directives.get(directive_name);
    match existing_directive_binding {
        Some(CustomDirectiveBinding::Resolved(directive_binding)) => {
            return (**directive_binding).to_owned();
        }
        Some(CustomDirectiveBinding::RuntimeResolved(directive_ident)) => {
            return Expr::Ident((**directive_ident).to_owned());
        }
        _ => {}
    }

    // _directive_ prefix plus directive name
    let directive_ident_raw = to_valid_asset_id(directive_name, "directive");
    let directive_ident_atom = FervidAtom::from(directive_ident_raw);

    // Directive will be resolved during runtime, this provides a variable name,
    // e.g. `const _directive_custom = resolveDirective('custom')`
    // and later `withDirectives(/*component*/, [[_directive_custom]])`
    let resolve_identifier = Ident {
        span,
        ctxt: Default::default(),
        sym: directive_ident_atom,
        optional: false,
    };

    // Add as a runtime resolution
    ctx.bindings_helper.custom_directives.insert(
        directive_name.to_owned(),
        CustomDirectiveBinding::RuntimeResolved(Box::new(resolve_identifier.to_owned())),
    );

    Expr::Ident(resolve_identifier)
}

fn is_component_tag(tag: &StartingTag) -> bool {
    matches!(tag.tag_name.as_str(), "component" | "Component")
}

// TODO: Move to transform core/utils.rs
fn is_static_exp(arg: &JsChildNode) -> bool {
    matches!(arg, JsChildNode::ExpressionNode(expression_node) if matches!(expression_node.as_ref(), ExpressionNode::SimpleExpression(simple_expression_node) if simple_expression_node.is_static))
}
fn is_static_exp_str_or_expr(arg: &StrOrExpr) -> bool {
    match arg {
        StrOrExpr::Str(_) => true,
        StrOrExpr::Expr(expr) => expr.is_lit(),
    }
}
fn get_static_exp(arg: &ExpressionPropNameNode) -> Option<&SimpleExpressionPropNameNode> {
    match arg {
        ExpressionPropNameNode::SimpleExpression(s) if s.is_static => Some(s),
        _ => None,
    }
}

// TODO Move to ??/general.rs
fn is_on(name: &str) -> bool {
    let mut chars = name.chars();
    matches!((chars.next(), chars.next(), chars.next()), (Some('o'), Some('n'), Some(x)) if x.is_ascii_uppercase())
}

static RESERVED_PROPS: phf::Set<&'static str> = phf_set! {
  "key",
  "ref",
  "ref_for",
  "ref_key",
  "onVnodeBeforeMount",
  "onVnodeMounted",
  "onVnodeBeforeUpdate",
  "onVnodeUpdated",
  "onVnodeBeforeUnmount",
  "onVnodeUnmounted"
};
fn is_reserved_prop(key: &str) -> bool {
    RESERVED_PROPS.contains(key)
}

/// Generates `void 0` expression
fn void0() -> Expr {
    Expr::Unary(UnaryExpr {
        span: DUMMY_SP,
        op: UnaryOp::Void,
        arg: Box::new(Expr::Lit(Lit::Num(Number {
            raw: None,
            span: DUMMY_SP,
            value: 0.0,
        }))),
    })
}

#[cfg(test)]
mod tests {
    use fervid_core::{
        AttributeOrBinding, BindingTypes, ComponentBinding, ElementCodegenValue, ElementKind,
        ElementNode, FervidAtom, ForParseResult, JsChildNode, Node, PropsExpression,
        TemplateGenerationMode, VBindDirective, VForDirective, VNodeCall, VNodeCallTag,
        VueDirectives, VueImports,
    };
    use swc_core::common::DUMMY_SP;

    use crate::{
        SetupBinding, TransformSfcContext,
        template::{
            core::v_for::{post_transform_for, pre_transform_for},
            node_transforms::{BaseNodeTransform, NodeTransforms, TransformNodeState},
        },
        test_utils::{element_from_tag, js, js_child_node_to_str, pat, to_str},
    };

    use super::{build_props, post_transform_element_node};

    #[test]
    fn it_normalizes_argumentless_v_bind_props() {
        // <div v-bind="obj" />
        let mut element = element_from_tag("div");
        element.starting_tag.attributes = vec![AttributeOrBinding::VBind(VBindDirective::new(
            None,
            js("obj"),
        ))];
        let mut ctx = TransformSfcContext::anonymous();
        let mut state = TransformNodeState::default();

        let result = build_props(&mut element, &mut ctx, &mut state, &[], false, false, false);

        let Some(PropsExpression::CallExpression(call)) = result.props else {
            panic!("Expected normalized props call")
        };
        assert_eq!(
            "_normalizeProps(_guardReactiveProps(obj))",
            js_child_node_to_str(&JsChildNode::CallExpression(call))
        );
    }

    // Named subset adapted from Vue's intrinsic AST assertions:
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/transforms/transformElement.spec.ts
    // Adaptation: explicit element IR replaces parsing; setup bindings and inline mode
    // forward upstream metadata/options. Assert Fervid IR and native expression spelling
    #[test]
    fn import_and_resolve_component() {
        // <Foo/>
        let mut ctx = TransformSfcContext::anonymous();
        let vnode = transform_element(component("Foo"), &mut ctx);
        assert!(
            ctx.bindings_helper
                .vue_imports
                .contains(VueImports::ResolveComponent)
        );
        assert!(matches!(
            ctx.bindings_helper.components.get(&FervidAtom::from("Foo")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));
        assert_eq!(tag(&vnode), "_component_Foo");
    }

    #[test]
    fn resolve_implicitly_self_referencing_component() {
        // <Example/>; preserve filename option, without supplying inferred self metadata
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/Example.vue?vue&type=template".into();
        transform_element(component("Example"), &mut ctx);
        assert!(
            ctx.bindings_helper
                .vue_imports
                .contains(VueImports::ResolveComponent)
        );
        // Adaptation: Vue's Example__self registration is RuntimeResolved(_, true)
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("Example")),
            Some(ComponentBinding::RuntimeResolved(_, true))
        ));
    }

    // Cache reuse, missing names, and explicitly supplied names
    #[test]
    fn self_name_reuses_cached_string() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/my-comp.vue?vue&type=template".into();
        let name = ctx.get_self_name().expect("filename must infer a name");
        assert_eq!(name, "MyComp");
        let pointer = name.as_ptr();
        assert_eq!(ctx.get_self_name().map(str::as_ptr), Some(pointer));
        assert_eq!(ctx.self_name.as_deref().map(str::as_ptr), Some(pointer));
    }

    #[test]
    fn self_name_remains_absent_without_valid_filename() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/invalid.".into();
        assert_eq!(ctx.get_self_name(), None);
        assert_eq!(ctx.get_self_name(), None);
        assert!(ctx.self_name.is_none());
    }

    #[test]
    fn self_name_preserves_explicitly_supplied_name() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/First.vue".into();
        ctx.self_name = Some("Override".into());
        assert_eq!(ctx.get_self_name(), Some("Override"));
        assert_eq!(ctx.self_name.as_deref(), Some("Override"));
        ctx.self_name = None;
        assert_eq!(ctx.get_self_name(), Some("First"));
        ctx.self_name = Some("NewOverride".into());
        assert_eq!(ctx.get_self_name(), Some("NewOverride"));
        ctx.self_name = None;
        assert_eq!(ctx.get_self_name(), Some("First"));
    }

    // Kebab-case filename stems match PascalCase tags
    #[test]
    fn resolve_implicitly_self_referencing_component_from_kebab_filename() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/my-comp.vue?vue&type=template".into();
        transform_element(component("MyComp"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("MyComp")),
            Some(ComponentBinding::RuntimeResolved(_, true))
        ));
    }

    // Vue's `camelize` (`/-\w/g`) keeps a hyphen that is not
    // followed by an ASCII word char, so `my--comp.vue` must not self-flag `<MyComp/>`
    #[test]
    fn no_self_reference_with_double_hyphen_filename() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/my--comp.vue".into();
        transform_element(component("MyComp"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("MyComp")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));
    }

    // A trailing hyphen survives `camelize`, so `foo-.vue`
    // (`Foo-`) must not self-flag `<Foo/>`
    #[test]
    fn no_self_reference_with_trailing_hyphen_filename() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/foo-.vue".into();
        transform_element(component("Foo"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper.components.get(&FervidAtom::from("Foo")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));
    }

    // Combined `capitalize(camelize())` boundary — `_` is an ASCII
    // word char so the hyphen before it is consumed but only the matched char is
    // uppercased (`my-_comp` -> `My_comp`, not `My_Comp`), while a non-ASCII char after
    // `-` keeps the hyphen (`my-é` -> `My-é`); tag side uses the same pair
    #[test]
    fn self_reference_hyphen_word_char_boundary() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/my-_comp.vue".into();
        transform_element(component("My_comp"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("My_comp")),
            Some(ComponentBinding::RuntimeResolved(_, true))
        ));
        transform_element(component("My_Comp"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("My_Comp")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));

        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/my-é.vue".into();
        transform_element(component("My-é"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("My-é")),
            Some(ComponentBinding::RuntimeResolved(_, true))
        ));
        transform_element(component("Myé"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper.components.get(&FervidAtom::from("Myé")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));
    }

    // JS `capitalize` uppercases only the first UTF-16 code unit,
    // so an astral initial keeps its code point: `𐐨.vue` must NOT self-flag `<𐐀/>`
    // (Rust whole-codepoint folding would falsely match), while an unchanged astral
    // initial on both sides still matches
    #[test]
    fn self_reference_astral_initial_uses_js_capitalize() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/\u{10428}.vue".into();
        transform_element(component("\u{10400}"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("\u{10400}")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));

        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/\u{10400}.vue".into();
        transform_element(component("\u{10400}"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("\u{10400}")),
            Some(ComponentBinding::RuntimeResolved(_, true))
        ));
    }

    // Empty extension does not match Vue's `\.\w+$`, so no self name
    #[test]
    fn no_self_reference_with_empty_filename_extension() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/Example.".into();
        transform_element(component("Example"), &mut ctx);
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("Example")),
            Some(ComponentBinding::RuntimeResolved(_, false))
        ));
    }

    // Setup bindings keep precedence over the filename self name
    #[test]
    fn resolve_self_reference_prefers_setup_binding() {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.filename = "/foo/bar/Example.vue".into();
        ctx.bindings_helper.setup_bindings.push(SetupBinding::new(
            "Example".into(),
            BindingTypes::SetupMaybeRef,
        ));
        let vnode = transform_element(component("Example"), &mut ctx);
        assert!(
            !ctx.bindings_helper
                .vue_imports
                .contains(VueImports::ResolveComponent)
        );
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from("Example")),
            Some(ComponentBinding::Resolved(_))
        ));
        assert_eq!(tag(&vnode), "$setup.Example");
    }

    #[test]
    fn resolve_component_from_setup_bindings() {
        assert_setup_component(
            "Example",
            "Example",
            BindingTypes::SetupMaybeRef,
            false,
            "$setup.Example",
        );
    }

    #[test]
    fn resolve_component_from_setup_bindings_inline() {
        assert_setup_component(
            "Example",
            "Example",
            BindingTypes::SetupMaybeRef,
            true,
            "_unref(Example)",
        );
    }

    #[test]
    fn resolve_component_from_setup_bindings_inline_const() {
        assert_setup_component(
            "Example",
            "Example",
            BindingTypes::SetupConst,
            true,
            "Example",
        );
    }

    #[test]
    fn resolve_namespaced_component_from_setup_bindings() {
        assert_setup_component(
            "Foo.Example",
            "Foo",
            BindingTypes::SetupMaybeRef,
            false,
            "$setup.Foo.Example",
        );
    }

    #[test]
    fn resolve_namespaced_component_from_setup_bindings_inline() {
        assert_setup_component(
            "Foo.Example",
            "Foo",
            BindingTypes::SetupMaybeRef,
            true,
            "_unref(Foo).Example",
        );
    }

    #[test]
    fn resolve_namespaced_component_from_setup_bindings_inline_const() {
        assert_setup_component(
            "Foo.Example",
            "Foo",
            BindingTypes::SetupConst,
            true,
            "Foo.Example",
        );
    }

    #[test]
    fn resolve_namespaced_component_from_props_bindings_inline() {
        assert_setup_component(
            "Foo.Example",
            "Foo",
            BindingTypes::Props,
            true,
            "_unref(__props.Foo).Example",
        );
    }

    #[test]
    fn resolve_namespaced_component_from_props_bindings_non_inline() {
        assert_setup_component(
            "Foo.Example",
            "Foo",
            BindingTypes::Props,
            false,
            "_unref($props.Foo).Example",
        );
    }

    // Derived from Vue's `resolveSetupReference` props branch,
    // which unrefs PROPS bindings for direct tags too
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/src/transforms/transformElement.ts#L374-L379
    #[test]
    fn resolve_component_from_props_bindings_inline() {
        assert_setup_component(
            "Foo",
            "Foo",
            BindingTypes::Props,
            true,
            "_unref(__props.Foo)",
        );
    }

    #[test]
    fn resolve_component_from_props_bindings_non_inline() {
        assert_setup_component(
            "Foo",
            "Foo",
            BindingTypes::Props,
            false,
            "_unref($props.Foo)",
        );
    }

    #[test]
    fn script_setup_inline_mode_template_ref_binding_exists() {
        // <input ref="input"/>
        let mut ctx = inline_context();
        ctx.bindings_helper
            .setup_bindings
            .push(SetupBinding::new("input".into(), BindingTypes::SetupRef));
        let vnode = transform_element(static_ref("input", "input"), &mut ctx);
        assert_eq!(props(&vnode), "{ref_key:\"input\",ref:input}");
    }

    #[test]
    fn script_setup_inline_mode_template_ref_binding_does_not_exist() {
        // <input ref="input"/>
        let vnode = transform_element(static_ref("input", "input"), &mut inline_context());
        assert_eq!(props(&vnode), "{ref:\"input\"}");
    }

    #[test]
    fn script_setup_inline_mode_template_ref_binding_does_not_exist_but_props_with_same_name_exist()
    {
        // <input ref="msg"/>
        let mut ctx = inline_context();
        ctx.bindings_helper.setup_bindings = vec![
            SetupBinding::new("msg".into(), BindingTypes::Props),
            SetupBinding::new("ref".into(), BindingTypes::SetupConst),
        ];
        let vnode = transform_element(static_ref("input", "msg"), &mut ctx);
        assert_eq!(props(&vnode), "{ref:\"msg\"}");
    }

    #[test]
    fn should_process_node_when_node_has_been_replaced() {
        // a NodeTransform that swaps out <div id="foo" /> with <span id="foo" />
        // Adaptation: no custom-transform registration API; replace between real
        // pre/post hooks and verify the replacement receives element codegen
        let mut element = element_from_tag("div");
        element.starting_tag.attributes.push(attribute("id", "foo"));
        let mut node = Node::Element(element);
        let mut ctx = TransformSfcContext::anonymous();
        let mut state = BaseNodeTransform.pre_transform_node(&mut ctx, &mut node, 0);
        let Node::Element(original) = &node else {
            panic!("Expected original element")
        };
        assert!(original.codegen_node.is_none());
        let mut replacement = original.clone();
        replacement.starting_tag.tag_name = "span".into();
        node = Node::Element(replacement);
        BaseNodeTransform.post_transform_node(&mut ctx, &mut node, &mut state);
        let Node::Element(replacement) = node else {
            panic!("Expected replacement element")
        };
        let vnode = vnode(replacement);
        assert_eq!(tag(&vnode), "\"span\"");
        assert!(!vnode.is_block);
        assert_eq!(props(&vnode), "{id:\"foo\"}");
        assert!(ctx.errors.is_empty(), "{:?}", ctx.errors);
    }

    #[test]
    fn ref_for_marker_on_static_ref() {
        // <div v-for="i in l" ref="x"/>
        let vnode = transform_loop_ref(attribute("ref", "x"));
        assert_eq!(props(&vnode), "{ref_for:true,ref:\"x\"}");
    }

    #[test]
    fn ref_for_marker_on_dynamic_ref() {
        // <div v-for="i in l" :ref="x"/>
        let vnode = transform_loop_ref(AttributeOrBinding::VBind(VBindDirective::new(
            Some(FervidAtom::from("ref").into()),
            js("x"),
        )));
        assert_eq!(props(&vnode), "{ref_for:true,ref:x}");
    }

    #[test]
    fn ref_for_marker_on_v_bind() {
        // <div v-for="i in l" v-bind="x" />
        let vnode = transform_loop_ref(AttributeOrBinding::VBind(VBindDirective::new(
            None,
            js("x"),
        )));
        assert_eq!(props(&vnode), "_mergeProps({ref_for:true},x)");
    }

    fn component(name: &str) -> ElementNode {
        let mut element = element_from_tag(name);
        element.tag_type = ElementKind::Component;
        element
    }

    fn inline_context() -> TransformSfcContext {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.bindings_helper.template_generation_mode = TemplateGenerationMode::Inline;
        ctx
    }

    fn attribute(name: &str, value: &str) -> AttributeOrBinding {
        AttributeOrBinding::RegularAttribute {
            name: name.into(),
            value: Some(value.into()),
            span: DUMMY_SP,
        }
    }

    fn static_ref(tag: &str, name: &str) -> ElementNode {
        let mut element = element_from_tag(tag);
        element.starting_tag.attributes.push(attribute("ref", name));
        element
    }

    fn transform_element(element: ElementNode, ctx: &mut TransformSfcContext) -> VNodeCall {
        let mut node = Node::Element(element);
        post_transform_element_node(&mut node, ctx, &mut TransformNodeState::default());
        assert!(ctx.errors.is_empty(), "{:?}", ctx.errors);
        let Node::Element(element) = node else {
            panic!("Expected element")
        };
        vnode(element)
    }

    fn vnode(element: ElementNode) -> VNodeCall {
        let codegen = element.codegen_node.expect("Expected element codegen");
        let ElementCodegenValue::VNodeCall(vnode) = codegen.value else {
            panic!("Expected VNodeCall")
        };
        *vnode
    }

    fn tag(vnode: &VNodeCall) -> String {
        let VNodeCallTag::Expr(expression) = &vnode.tag else {
            panic!("Expected expression tag")
        };
        to_str(expression.as_ref())
    }

    fn props(vnode: &VNodeCall) -> String {
        js_child_node_to_str(&vnode.props.clone().expect("Expected props").into())
    }

    fn assert_setup_component(
        tag_name: &str,
        binding: &str,
        binding_type: BindingTypes,
        inline: bool,
        expected: &str,
    ) {
        let mut ctx = TransformSfcContext::anonymous();
        ctx.bindings_helper.template_generation_mode = if inline {
            TemplateGenerationMode::Inline
        } else {
            TemplateGenerationMode::RenderFn
        };
        ctx.bindings_helper
            .setup_bindings
            .push(SetupBinding::new(binding.into(), binding_type));
        let vnode = transform_element(component(tag_name), &mut ctx);
        assert!(
            !ctx.bindings_helper
                .vue_imports
                .contains(VueImports::ResolveComponent)
        );
        assert!(matches!(
            ctx.bindings_helper
                .components
                .get(&FervidAtom::from(tag_name)),
            Some(ComponentBinding::Resolved(_))
        ));
        assert_eq!(tag(&vnode), expected);
    }

    fn transform_loop_ref(attribute: AttributeOrBinding) -> VNodeCall {
        // Adaptation: explicit parsed directive IR; real v-for entry/exit hooks
        // establish loop scope rather than injecting ref_for or scope metadata
        let mut element = element_from_tag("div");
        element.starting_tag.attributes.push(attribute);
        element.starting_tag.directives = Some(Box::new(VueDirectives {
            v_for: Some(VForDirective {
                spans: None,
                parse_result: Box::new(ForParseResult {
                    source: js("l"),
                    value: pat("i"),
                    key: None,
                    index: None,
                    finalized: false,
                    finalized_is_dynamic: false,
                    source_const_type: Default::default(),
                }),
                patch_flags: Default::default(),
                span: DUMMY_SP,
            }),
            ..Default::default()
        }));
        let mut node = Node::Element(element);
        let mut ctx = TransformSfcContext::anonymous();
        let mut state = TransformNodeState::default();
        pre_transform_for(&mut ctx, &mut state, &mut node);
        let Node::For(for_node) = &mut node else {
            panic!("Expected v-for replacement")
        };
        let [child] = for_node.children.as_mut_slice() else {
            panic!("Expected sole loop child")
        };
        post_transform_element_node(child, &mut ctx, &mut state);
        post_transform_for(&mut ctx, &mut state, &mut node);
        assert!(ctx.errors.is_empty(), "{:?}", ctx.errors);
        assert_eq!(ctx.directive_scopes.v_for, 0);
        let Node::For(for_node) = node else {
            panic!("Expected transformed loop")
        };
        let mut children = for_node.children.into_iter();
        let Some(Node::Element(child)) = children.next() else {
            panic!("Expected loop element")
        };
        vnode(child)
    }
}
