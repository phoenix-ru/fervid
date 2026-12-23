use fervid_core::{
    BindingTypes, ConstantTypes, FervidAtom, IntoIdent, VueImports, fervid_atom, is_valid_propname,
};
use swc_core::{
    common::DUMMY_SP,
    ecma::{
        ast::{
            ArrayPat, ArrowExpr, ArrowFunctionBody, AssignExpr, AssignOp, AssignTarget,
            AssignTargetPat, BindingIdent, BlockStmt, CallExpr, Callee, ComputedPropName, CondExpr,
            Decl, Expr, ExprOrSpread, FunctionBody, Ident, IdentName, KeyValuePatProp,
            KeyValueProp, Lit, MemberExpr, MemberProp, NewExpr, Null, ObjectLit, ObjectPat,
            ObjectPatProp, OptChainBase, ParenExpr, Pat, Prop, PropName, PropOrSpread,
            SimpleAssignTarget, Stmt, Str, TsKeywordType, TsKeywordTypeKind, TsType, TsTypeAnn,
            UnaryOp, UpdateExpr, UpdateOp,
        },
        visit::{VisitMut, VisitMutWith},
    },
};

use crate::{
    BindingsHelper, SetupBinding, script::common::extract_variables_from_pat,
    template::js_builtins::JS_BUILTINS,
};

struct TransformVisitor<'s> {
    current_scope: u32,
    bindings_helper: &'s mut BindingsHelper,
    has_js_bindings: bool,
    has_template_scope_ref: bool,
    const_type: ConstantTypes,
    root_is_wrapped_identifier: bool,
    is_inline: bool,

    // In `new Foo` - only applies to an immediate Ident,
    // tagged template, TS non-null or instantiation (Box<string>)
    in_constructor_callee: bool,

    /// In ({ x } = y)
    is_in_destructure_assign: bool,

    /// In LHS of x = y
    is_in_assign_target: bool,

    /// COMPAT: `v-on` and `v-model` look differently at how to transform `SetupMaybeRef`
    /// `v-on` simply assigns to it: `maybe.value = 1`
    /// `v-model` does a check: `isRef(maybe) ? maybe.value = 1 : null`
    is_v_model_transform: bool,

    // `SetupBinding` instead of `FervidAtom` to easier interface with `extract_variables_from_pat`
    local_vars: Vec<SetupBinding>,

    // https://github.com/vuejs/core/blob/9e8ac0c367522922b5d8442b5a3cc508666978af/packages/compiler-core/src/transforms/transformExpression.ts#L126-L135
    // For transforming `x = y` where LHS is an identifier
    update_expr_helper: Option<(UpdateOp, bool)>,
    should_consume_update_expr: bool,
}

#[derive(Debug)]
pub enum IdentTransformStrategy {
    /// Leave the identifier as-is, e.g. for global symbols or template-local variables coming from `v-for`
    LeaveUnchanged,
    /// Append the `.value`
    DotValue,
    /// Wrap in `unref()`
    Unref,
    /// Add the prefix, e.g. `$setup` or `_ctx`
    Prefix(FervidAtom),
    /// Generate `isRef(e) ? e.value++ : e++`
    IsRefCheckUpdate,
    // Replace the identifier with a member expression (used for PropsAliased)
    RewriteWithMemberExpr(MemberExpr),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BindingTransformMetadata {
    pub has_js_bindings: bool,
    pub has_template_scope_ref: bool,
    /// The lowest `ConstantTypes` encountered during transform.
    /// This starts at `CanStringify` and goes all the way down to `NotConstant`
    /// when it encounters potentially dynamic operations, like calls or member access.
    /// The algorithm is very conservative but still lets compiler optimize more
    /// cases than vuejs-core. For example, `(someConst)` will get `CanSkipPatch`
    /// compared to vuejs-core.
    pub const_type: ConstantTypes,
}

pub struct VModelExpressionTransformResult {
    pub value: Box<Expr>,
    pub update_handler: Box<Expr>,
    pub has_template_scope_ref: bool,
}

pub trait BindingsHelperTransform {
    fn transform_expr(&mut self, expr: &mut Expr, scope_to_use: u32) -> BindingTransformMetadata;
    fn transform_pat(&mut self, pat: &mut Pat, scope_to_use: u32) -> BindingTransformMetadata;
    fn transform_params(
        &mut self,
        params: &mut [Pat],
        scope_to_use: u32,
    ) -> BindingTransformMetadata;
    fn get_var_binding_type(&mut self, starting_scope: u32, variable: &FervidAtom) -> BindingTypes;
}

impl BindingsHelperTransform for BindingsHelper {
    /// Transforms the template expression
    fn transform_expr(&mut self, expr: &mut Expr, scope_to_use: u32) -> BindingTransformMetadata {
        transform_expr_with_mode(self, expr, scope_to_use, false)
    }

    fn transform_pat(&mut self, pat: &mut Pat, scope_to_use: u32) -> BindingTransformMetadata {
        self.transform_params(std::slice::from_mut(pat), scope_to_use)
    }

    fn transform_params(
        &mut self,
        params: &mut [Pat],
        scope_to_use: u32,
    ) -> BindingTransformMetadata {
        transform_params(self, params, scope_to_use)
    }

    fn get_var_binding_type(&mut self, starting_scope: u32, variable: &FervidAtom) -> BindingTypes {
        // TODO Shadowing js globals is not supported (warn when user has declared one?)
        if JS_BUILTINS.contains(variable) {
            return BindingTypes::JsGlobal;
        }

        if matches!(
            self.find_in_template_scopes(starting_scope, variable),
            BindingTypes::TemplateLocal
        ) {
            return BindingTypes::TemplateLocal;
        }

        // Check hash-map for convenience (we may have found the reference previously)
        let variable_atom = variable.to_owned();
        if let Some(binding_type) = self.used_bindings.get(&variable_atom) {
            return binding_type.to_owned();
        }

        // Check setup bindings (both `<script setup>` and `setup()`).
        // Reverse iterators so that later bindings can shadow earlier ones
        let setup_bindings = self.setup_bindings.iter().rev().chain(
            self.options_api_bindings
                .as_ref()
                .map_or_else(|| [].iter().rev(), |v| v.setup.iter().rev()),
        );
        for binding in setup_bindings {
            if binding.sym == variable_atom {
                self.used_bindings
                    .insert(variable_atom, binding.binding_type);
                return binding.binding_type;
            }
        }

        // Macro to check if the variable is in the slice/Vec and conditionally return
        macro_rules! check_scope {
            ($vars: expr, $ret_descriptor: expr) => {
                if $vars.iter().any(|it| *it == variable_atom) {
                    self.used_bindings.insert(variable_atom, $ret_descriptor);
                    return $ret_descriptor;
                }
            };
        }

        // Check all the options API variables
        if let Some(options_api_vars) = &self.options_api_bindings {
            check_scope!(options_api_vars.data, BindingTypes::Data);
            check_scope!(options_api_vars.props, BindingTypes::Props);
            check_scope!(options_api_vars.computed, BindingTypes::Options);
            check_scope!(options_api_vars.methods, BindingTypes::Options);
            check_scope!(options_api_vars.inject, BindingTypes::Options);

            // Check options API imports.
            // Currently it ignores the SyntaxContext (same as in js implementation)
            for binding in options_api_vars.imports.iter() {
                if binding.sym == variable_atom {
                    self.used_bindings
                        .insert(variable_atom, BindingTypes::SetupMaybeRef);
                    return BindingTypes::SetupMaybeRef;
                }
            }
        }

        BindingTypes::Unresolved
    }
}

fn transform_expr_with_mode(
    bindings_helper: &mut BindingsHelper,
    expr: &mut Expr,
    scope_to_use: u32,
    is_v_model_transform: bool,
) -> BindingTransformMetadata {
    let is_inline = bindings_helper.template_generation_mode.is_inline();

    let mut visitor = TransformVisitor {
        current_scope: scope_to_use,
        bindings_helper,
        has_js_bindings: false,
        has_template_scope_ref: false,
        const_type: ConstantTypes::CanStringify,
        root_is_wrapped_identifier: is_wrapped_identifier(expr),
        is_inline,
        in_constructor_callee: false,
        is_in_assign_target: false,
        is_in_destructure_assign: false,
        is_v_model_transform,
        local_vars: Vec::new(),
        update_expr_helper: None,
        should_consume_update_expr: false,
    };
    expr.visit_mut_with(&mut visitor);

    BindingTransformMetadata {
        has_js_bindings: visitor.has_js_bindings,
        has_template_scope_ref: visitor.has_template_scope_ref,
        const_type: visitor.const_type,
    }
}

fn transform_params(
    bindings_helper: &mut BindingsHelper,
    params: &mut [Pat],
    scope_to_use: u32,
) -> BindingTransformMetadata {
    let is_inline = bindings_helper.template_generation_mode.is_inline();

    let mut visitor = TransformVisitor {
        current_scope: scope_to_use,
        bindings_helper,
        has_js_bindings: false,
        has_template_scope_ref: false,
        const_type: ConstantTypes::CanStringify,
        root_is_wrapped_identifier: false,
        is_inline,
        in_constructor_callee: false,
        is_in_assign_target: false,
        is_in_destructure_assign: false,
        is_v_model_transform: false,
        local_vars: Vec::new(),
        update_expr_helper: None,
        should_consume_update_expr: false,
    };

    visitor.visit_parameter_patterns(params);

    BindingTransformMetadata {
        has_js_bindings: visitor.has_js_bindings,
        has_template_scope_ref: visitor.has_template_scope_ref,
        const_type: visitor.const_type,
    }
}

pub fn transform_v_model_expression(
    bindings_helper: &mut BindingsHelper,
    value: &Expr,
    scope_to_use: u32,
) -> Option<VModelExpressionTransformResult> {
    // 0. Ensure that `v-model` value is a valid AssignTarget
    let assign_target = convert_expr_to_assign_target(value.to_owned())?;

    // 1. Create handler. Wrap in `$event => value = $event`
    let event_expr = Box::new(Expr::Ident(fervid_atom!("$event").into_ident()));
    let mut update_handler = wrap_in_model_event_arrow(
        wrap_in_assignment(assign_target, event_expr, AssignOp::Assign),
        bindings_helper.is_ts,
    );

    transform_expr_with_mode(bindings_helper, &mut update_handler, scope_to_use, true);

    let mut transformed_value = value.to_owned();
    let metadata =
        transform_expr_with_mode(bindings_helper, &mut transformed_value, scope_to_use, false);

    Some(VModelExpressionTransformResult {
        value: Box::new(transformed_value),
        update_handler,
        has_template_scope_ref: metadata.has_template_scope_ref,
    })
}

impl BindingsHelper {
    pub fn find_in_template_scopes(&self, starting_scope: u32, atom: &FervidAtom) -> BindingTypes {
        let mut current_scope_index = starting_scope;

        // Check template scope
        while let Some(current_scope) = self.template_scopes.get(current_scope_index as usize) {
            // Check variable existence in the current scope
            let found = current_scope.variables.iter().find(|it| *it == atom);

            if found.is_some() {
                return BindingTypes::TemplateLocal;
            }

            // Check if we reached the root scope, it will have itself as a parent
            if current_scope.parent == current_scope_index {
                break;
            }

            // Go to parent
            current_scope_index = current_scope.parent;
        }

        BindingTypes::Unresolved
    }
}

/// The callee is known to be a built-in, so its name needs no identifier rewrite.
/// Only allow calls whose return value stays the same for constant arguments.
/// This uses a whitelist of deterministic global functions and `Math` calls, mostly from
/// https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects
fn is_pure_global_call(call: &CallExpr, helper: &mut BindingsHelper, scope: u32) -> bool {
    let Callee::Expr(callee) = &call.callee else {
        return false;
    };

    let global = match callee.as_ref() {
        Expr::Ident(ident)
            if matches!(
                ident.sym.as_ref(),
                "Number"
                    | "String"
                    | "Boolean"
                    | "parseInt"
                    | "parseFloat"
                    | "isFinite"
                    | "isNaN"
                    | "encodeURI"
                    | "encodeURIComponent"
                    | "decodeURI"
                    | "decodeURIComponent"
            ) =>
        {
            &ident.sym
        }
        Expr::Member(member) if matches!(&member.prop, MemberProp::Ident(method) if matches!(method.sym.as_ref(), "abs" | "ceil" | "floor" | "max" | "min" | "trunc" | "round" | "sign" | "sqrt" | "pow" | "hypot")) =>
        {
            let Expr::Ident(object) = member.obj.as_ref() else {
                return false;
            };
            if object.sym != "Math" {
                return false;
            }
            &object.sym
        }
        _ => return false,
    };

    matches!(
        helper.get_var_binding_type(scope, global),
        BindingTypes::JsGlobal
    )
}

/// Checks whether Expr is really just a wrapper around Ident,
/// e.g. `justIdent`, `ident as SomeType`, `(ident)`.
fn is_wrapped_identifier(expr: &Expr) -> bool {
    let mut inner = expr;
    loop {
        inner = match inner {
            Expr::Ident(_) => return true,
            Expr::Paren(wrapper) => &wrapper.expr,
            Expr::TsAs(wrapper) => &wrapper.expr,
            Expr::TsSatisfies(wrapper) => &wrapper.expr,
            Expr::TsNonNull(wrapper) => &wrapper.expr,
            Expr::TsTypeAssertion(wrapper) => &wrapper.expr,
            Expr::TsConstAssertion(wrapper) => &wrapper.expr,
            Expr::TsInstantiation(wrapper) => &wrapper.expr,
            _ => return false,
        };
    }
}

impl<'s> VisitMut for TransformVisitor<'s> {
    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        let is_constructor_callee = std::mem::take(&mut self.in_constructor_callee);

        // Inspect original nodes before rewriting identifiers into members or unref calls
        let pure_call = self.const_type != ConstantTypes::NotConstant
            && matches!(expr, Expr::Call(call)
                if is_pure_global_call(call, self.bindings_helper, self.current_scope));

        // Detect const_type by downgrading if a potentially dynamic operation was detected
        if self.const_type != ConstantTypes::NotConstant {
            match expr {
                Expr::Lit(_) => {}
                Expr::Ident(ident) => {
                    let binding = self
                        .bindings_helper
                        .get_var_binding_type(self.current_scope, &ident.sym);
                    if self.root_is_wrapped_identifier
                        && matches!(
                            binding,
                            BindingTypes::SetupConst | BindingTypes::LiteralConst
                        )
                    {
                        self.const_type = ConstantTypes::CanSkipPatch;
                    } else {
                        self.const_type = ConstantTypes::NotConstant;
                    }
                }
                Expr::Call(_) if pure_call => {
                    self.const_type = self.const_type.min(ConstantTypes::CanSkipPatch);
                }
                Expr::Unary(unary) if unary.op == UnaryOp::Delete => {
                    self.const_type = ConstantTypes::NotConstant;
                }
                Expr::Array(_)
                | Expr::Object(_)
                | Expr::Unary(_)
                | Expr::Bin(_)
                | Expr::Cond(_)
                | Expr::Seq(_)
                | Expr::Tpl(_)
                | Expr::Paren(_)
                | Expr::TsAs(_)
                | Expr::TsSatisfies(_)
                | Expr::TsNonNull(_)
                | Expr::TsTypeAssertion(_)
                | Expr::TsConstAssertion(_)
                | Expr::TsInstantiation(_) => {}
                Expr::Call(_)
                | Expr::Member(_)
                | Expr::OptChain(_)
                | Expr::Assign(_)
                | Expr::Update(_)
                | Expr::New(_)
                | Expr::Await(_)
                | Expr::Yield(_)
                | Expr::TaggedTpl(_) => self.const_type = ConstantTypes::NotConstant,
                _ => self.const_type = ConstantTypes::NotConstant,
            }
        }

        let ident: &mut Ident = match expr {
            // Special treatment for assignment expression
            Expr::Assign(assign_expr) => {
                // Visit RHS first
                assign_expr.right.visit_mut_with(self);

                // Check for special case: LHS is an ident of type `SetupLet`
                // Also special case: LHS is `SetupMaybeRef` inside v-model
                // This is only valid for Inline mode
                let setup_let_ident = if self.is_inline {
                    let ident = match assign_expr.left {
                        AssignTarget::Simple(SimpleAssignTarget::Ident(ref id)) => Some(&id.id),
                        _ => None,
                    };

                    ident.and_then(|ident| {
                        let binding_type = self
                            .bindings_helper
                            .get_var_binding_type(self.current_scope, &ident.sym);

                        if matches!(binding_type, BindingTypes::SetupLet)
                            || self.is_v_model_transform
                                && matches!(
                                    binding_type,
                                    BindingTypes::SetupMaybeRef | BindingTypes::Imported
                                )
                        {
                            Some((ident, binding_type))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };

                // Special case for `SetupLet` or `SetupMaybeRef`: generate `isRef` check
                if let Some((ident, binding_type)) = setup_let_ident {
                    // SetupMaybeRef is constant, reassignment is not possible
                    let is_reassignable = matches!(binding_type, BindingTypes::SetupLet);

                    *expr = *generate_is_ref_check_assignment(
                        ident,
                        &assign_expr.right,
                        assign_expr.op,
                        self.bindings_helper,
                        is_reassignable,
                    );
                } else {
                    // Process as usual
                    assign_expr.left.visit_mut_with(self);
                }

                return;
            }

            // Arrow functions need params collection
            Expr::Arrow(arrow_expr) => {
                let old_len = self.local_vars.len();

                self.visit_parameter_patterns(&mut arrow_expr.params);

                // Transform the arrow body
                arrow_expr.body.visit_mut_with(self);

                // Clear the temporary variables
                self.local_vars.truncate(old_len);

                return;
            }

            // Regular functions need params collection as well
            Expr::Fn(fn_expr) => {
                let old_len = self.local_vars.len();

                // For a named function remember its name as well.
                // This allows for recursion
                if let Some(ref name) = fn_expr.ident {
                    self.local_vars.push(SetupBinding::new_spanned(
                        name.sym.to_owned(),
                        BindingTypes::TemplateLocal,
                        name.span,
                    ));
                }

                let func = &mut fn_expr.function;

                // Add the temporary variables
                self.local_vars.reserve(func.params.len());
                for param in func.params.iter() {
                    extract_variables_from_pat(&param.pat, &mut self.local_vars, true);
                }

                // Visit the function params
                for param in &mut func.params {
                    self.visit_parameter_pattern(&mut param.pat);
                }

                // Transform the function body
                func.body.visit_mut_with(self);

                // Clear the temporary variables
                self.local_vars.truncate(old_len);

                return;
            }

            // Update expression, `SetupLet` is a special case here
            Expr::Update(update_expr) => {
                if let Expr::Ident(_) = *update_expr.arg {
                    self.update_expr_helper = Some((update_expr.op, update_expr.prefix));
                    update_expr.arg.visit_mut_with(self);
                    self.update_expr_helper = None;

                    // AGREEMENT: If `should_consume_update_expr` is set,
                    // assign transformed expr instead (this handles `lett++` case)
                    if self.should_consume_update_expr {
                        self.should_consume_update_expr = false;
                        *expr = *update_expr.arg.to_owned();
                    }
                } else {
                    expr.visit_mut_children_with(self);
                }
                return;
            }

            // Call expression, type arguments should not be taken into account
            Expr::Call(call_expr) => {
                if !pure_call {
                    call_expr.callee.visit_mut_with(self);
                }
                for arg in call_expr.args.iter_mut() {
                    arg.visit_mut_with(self);
                }
                return;
            }

            // These visit the receiver or tag first, before keys or substitutions
            Expr::Member(_)
            | Expr::TaggedTpl(_)
            | Expr::TsNonNull(_)
            | Expr::TsInstantiation(_)
                if is_constructor_callee =>
            {
                self.in_constructor_callee = true;
                expr.visit_mut_children_with(self);
                return;
            }

            // Identifier is what we need for the rest of the function
            Expr::Ident(ident_expr) => ident_expr,

            _ => {
                expr.visit_mut_children_with(self);
                return;
            }
        };

        // The rest concerns transforming an ident
        let span = ident.span;
        let strategy = self.determine_ident_transform_strategy(ident);

        match strategy {
            IdentTransformStrategy::LeaveUnchanged => (),

            IdentTransformStrategy::DotValue => {
                *expr = Expr::Member(MemberExpr {
                    span,
                    obj: Box::new(expr.to_owned()),
                    prop: MemberProp::Ident(fervid_atom!("value").into_ident().into()),
                });
            }

            IdentTransformStrategy::Unref => {
                self.bindings_helper.vue_imports |= VueImports::Unref;

                let unref = Expr::Call(CallExpr {
                    span,
                    ctxt: Default::default(),
                    callee: Callee::Expr(Box::new(Expr::Ident(
                        VueImports::Unref.as_atom().into_ident_spanned(span),
                    ))),
                    args: vec![ExprOrSpread {
                        spread: None,
                        expr: Box::new(expr.to_owned()),
                    }],
                    type_args: None,
                });
                // new (_unref(Foo)).Bar()
                *expr = if is_constructor_callee {
                    Expr::Paren(ParenExpr {
                        span,
                        expr: Box::new(unref),
                    })
                } else {
                    unref
                };
            }

            IdentTransformStrategy::Prefix(prefix) => {
                *expr = Expr::Member(MemberExpr {
                    span,
                    obj: Box::new(Expr::Ident(prefix.into_ident_spanned(span))),
                    prop: MemberProp::Ident(ident.to_owned().into()),
                });
            }

            IdentTransformStrategy::IsRefCheckUpdate => {
                let Some((update_op, update_prefix)) = self.update_expr_helper.take() else {
                    // TODO This should be unreachable, signify error
                    return;
                };

                // Signify that this is a rewrite
                self.should_consume_update_expr = true;
                *expr = generate_is_ref_check_update(
                    ident,
                    update_op,
                    update_prefix,
                    self.bindings_helper,
                );
            }

            IdentTransformStrategy::RewriteWithMemberExpr(member_expr) => {
                *expr = Expr::Member(member_expr);
            }
        }
    }

    fn visit_mut_new_expr(&mut self, expr: &mut NewExpr) {
        self.in_constructor_callee = true;
        expr.callee.visit_mut_with(self);
        expr.args.visit_mut_with(self);
        expr.type_args.visit_mut_with(self);
    }

    fn visit_mut_member_expr(&mut self, n: &mut MemberExpr) {
        if n.obj.is_ident() {
            n.obj.visit_mut_with(self);

            if let MemberProp::Computed(ref mut computed) = n.prop {
                computed.expr.visit_mut_with(self);
            }
        } else {
            n.visit_mut_children_with(self);
        }
    }

    fn visit_mut_object_lit(&mut self, n: &mut ObjectLit) {
        for prop in n.props.iter_mut() {
            match prop {
                PropOrSpread::Prop(prop) => {
                    match prop.as_mut() {
                        // For shorthand, expand it and visit the value part
                        Prop::Shorthand(shorthand) => {
                            let prop_name = PropName::Ident(IdentName {
                                span: shorthand.span,
                                sym: shorthand.sym.to_owned(),
                            });

                            let mut value_expr = Expr::Ident(shorthand.to_owned());
                            value_expr.visit_mut_with(self);

                            *prop = Prop::KeyValue(KeyValueProp {
                                key: prop_name,
                                value: Box::new(value_expr),
                            })
                            .into();
                            self.has_js_bindings = true;
                        }
                        Prop::KeyValue(key_value) => {
                            if matches!(key_value.key, PropName::Computed(_)) {
                                self.const_type = ConstantTypes::NotConstant;
                            }
                            key_value.value.visit_mut_with(self);
                        }

                        // SWC says that Prop::Assign is invalid for ObjectLit,
                        // which is true normally, but not when we are working with params
                        // to directives like v-for
                        // TODO: Move that transform to Pat and not Expr
                        Prop::Assign(assign_prop) => {
                            assign_prop.value.visit_mut_with(self);
                        }

                        _ => {
                            self.const_type = ConstantTypes::NotConstant;
                        }
                    }
                }

                PropOrSpread::Spread(spread) => {
                    self.const_type = ConstantTypes::NotConstant;
                    spread.visit_mut_with(self);
                }
            }
        }
    }

    fn visit_mut_expr_or_spread(&mut self, n: &mut ExprOrSpread) {
        if n.spread.is_some() {
            self.const_type = ConstantTypes::NotConstant;
        }
        n.expr.visit_mut_with(self);
    }

    fn visit_mut_function_body(&mut self, function_body: &mut FunctionBody) {
        // All variables will be treated as block scope
        let old_len = self.local_vars.len();

        for stmt in function_body.stmts.iter_mut() {
            self.visit_function_statement(stmt);
        }

        // Clear the temporary variables
        self.local_vars.truncate(old_len);
    }

    /// Visit the block as with respect to the variables
    fn visit_mut_block_stmt(&mut self, block_stmt: &mut BlockStmt) {
        // All variables will be treated as block scope
        let old_len = self.local_vars.len();

        for stmt in block_stmt.stmts.iter_mut() {
            self.visit_function_statement(stmt);
        }

        // Clear the temporary variables
        self.local_vars.truncate(old_len);
    }

    // This is a copy of `visit_mut_expr` because AssignTarget is more refined compared to Expr
    fn visit_mut_assign_target(&mut self, n: &mut AssignTarget) {
        let old_is_in_assign_target = self.is_in_assign_target;
        self.is_in_assign_target = true;

        match n {
            AssignTarget::Simple(simple) => match simple {
                SimpleAssignTarget::Ident(ident) => {
                    let strategy = self.determine_ident_transform_strategy(&ident.id);
                    let span = ident.span;

                    match strategy {
                        IdentTransformStrategy::LeaveUnchanged => return,

                        IdentTransformStrategy::DotValue => {
                            *n = AssignTarget::Simple(SimpleAssignTarget::Member(MemberExpr {
                                span,
                                obj: Box::new(Expr::Ident(ident.id.to_owned())),
                                prop: MemberProp::Ident(IdentName {
                                    span: DUMMY_SP,
                                    sym: fervid_atom!("value"),
                                }),
                            }));
                            return;
                        }

                        IdentTransformStrategy::Prefix(prefix) => {
                            *n = AssignTarget::Simple(SimpleAssignTarget::Member(MemberExpr {
                                span,
                                obj: Box::new(Expr::Ident(prefix.into_ident())),
                                prop: MemberProp::Ident(ident.id.to_owned().into()),
                            }));
                            return;
                        }

                        IdentTransformStrategy::RewriteWithMemberExpr(member_expr) => {
                            *n = AssignTarget::Simple(SimpleAssignTarget::Member(member_expr));
                            return;
                        }

                        IdentTransformStrategy::Unref
                        | IdentTransformStrategy::IsRefCheckUpdate => {
                            // TODO Error: this is not a valid transform strategy
                            // Error hint: this is a bug in `fervid`, please report it
                        }
                    }
                }

                SimpleAssignTarget::Member(member) => member.visit_mut_with(self),
                SimpleAssignTarget::SuperProp(sup) => sup.visit_mut_with(self),
                SimpleAssignTarget::Paren(paren) => paren.visit_mut_with(self),
                SimpleAssignTarget::OptChain(opt_chain) => opt_chain.visit_mut_with(self),
                SimpleAssignTarget::TsAs(ts_as) => ts_as.visit_mut_with(self),
                SimpleAssignTarget::TsSatisfies(sat) => sat.visit_mut_with(self),
                SimpleAssignTarget::TsNonNull(non_null) => non_null.visit_mut_with(self),
                SimpleAssignTarget::TsTypeAssertion(type_assert) => {
                    type_assert.visit_mut_with(self)
                }
                SimpleAssignTarget::TsInstantiation(inst) => inst.visit_mut_with(self),
                SimpleAssignTarget::Invalid(_) => {}
            },

            AssignTarget::Pat(assign_target_pat) => {
                let old_is_in_destructure = self.is_in_destructure_assign;
                self.is_in_destructure_assign = true;

                match assign_target_pat {
                    AssignTargetPat::Array(arr_pat) => arr_pat.visit_mut_with(self),
                    AssignTargetPat::Object(obj_pat) => obj_pat.visit_mut_with(self),
                    AssignTargetPat::Invalid(_) => {}
                };

                self.is_in_destructure_assign = old_is_in_destructure;
            }
        }

        self.is_in_assign_target = old_is_in_assign_target;
    }

    fn visit_mut_pat(&mut self, n: &mut Pat) {
        if !self.is_in_destructure_assign {
            n.visit_mut_children_with(self);
            return;
        };

        match n {
            Pat::Ident(ident) => {
                let strategy = self.determine_ident_transform_strategy(&ident.id);
                let span = ident.span;

                match strategy {
                    IdentTransformStrategy::LeaveUnchanged => (),

                    IdentTransformStrategy::DotValue => {
                        *n = Pat::Expr(Box::new(Expr::Member(MemberExpr {
                            span,
                            obj: Box::new(Expr::Ident(ident.id.to_owned())),
                            prop: MemberProp::Ident(IdentName {
                                span: DUMMY_SP,
                                sym: fervid_atom!("value"),
                            }),
                        })));
                    }

                    IdentTransformStrategy::Prefix(prefix) => {
                        *n = Pat::Expr(Box::new(Expr::Member(MemberExpr {
                            span: DUMMY_SP,
                            obj: Box::new(Expr::Ident(prefix.into_ident())),
                            prop: MemberProp::Ident(ident.id.to_owned().into()),
                        })));
                    }

                    IdentTransformStrategy::RewriteWithMemberExpr(member_expr) => {
                        *n = Pat::Expr(Box::new(Expr::Member(member_expr)));
                    }

                    IdentTransformStrategy::Unref | IdentTransformStrategy::IsRefCheckUpdate => {
                        // TODO Error: this is not a valid transform strategy
                        // (technically this is a syntax error, so should be impossible)
                    }
                }
            }

            Pat::Array(arr_pat) => arr_pat.visit_mut_with(self),
            Pat::Rest(rest_pat) => rest_pat.arg.visit_mut_with(self),
            Pat::Object(obj_pat) => obj_pat.visit_mut_with(self),
            Pat::Assign(assign_pat) => assign_pat.visit_mut_with(self),
            Pat::Expr(expr) => expr.visit_mut_with(self),
            Pat::Invalid(_) => {}
        }
    }

    fn visit_mut_array_pat(&mut self, arr_pat: &mut ArrayPat) {
        for maybe_pat in arr_pat.elems.iter_mut() {
            let Some(pat) = maybe_pat else {
                continue;
            };

            pat.visit_mut_with(self)
        }
    }

    fn visit_mut_object_pat(&mut self, obj_pat: &mut ObjectPat) {
        for elem in obj_pat.props.iter_mut() {
            match elem {
                // `{ x: y }`
                ObjectPatProp::KeyValue(key_value) => {
                    key_value.value.visit_mut_with(self);

                    match key_value.key {
                        PropName::Computed(ref mut computed_prop_name) => {
                            computed_prop_name.expr.visit_mut_with(self);
                        }

                        PropName::Ident(_)
                        | PropName::Str(_)
                        | PropName::Num(_)
                        | PropName::BigInt(_) => {}
                    }
                }

                ObjectPatProp::Assign(assign) => {
                    match assign.value {
                        // `{ x = y }`
                        Some(ref mut v) => v.visit_mut_with(self),

                        // If shorthand `{ x }`, expand when not a local variable
                        None => {
                            let symbol = &assign.key.sym;

                            let is_local = self
                                .local_vars
                                .iter()
                                .rfind(|it| &it.sym == symbol)
                                .is_some()
                                || matches!(
                                    self.bindings_helper
                                        .get_var_binding_type(self.current_scope, symbol),
                                    BindingTypes::TemplateLocal
                                );

                            if !is_local {
                                let mut value = Box::new(Pat::Ident(assign.key.to_owned()));
                                value.visit_mut_with(self);
                                *elem = ObjectPatProp::KeyValue(KeyValuePatProp {
                                    key: PropName::Ident(assign.key.id.to_owned().into()),
                                    value,
                                })
                            }
                        }
                    }
                }

                // The official compiler seems to ignore this one
                ObjectPatProp::Rest(_) => {}
            }
        }
    }
}

impl TransformVisitor<'_> {
    /// Determines the strategy with which an Ident needs to be transformed.
    /// This function is needed because SWC's AST is strongly-typed and we cannot simply
    /// transform the Ident as the official compiler does.
    pub fn determine_ident_transform_strategy(&mut self, ident: &Ident) -> IdentTransformStrategy {
        let symbol = &ident.sym;

        // Try to find variable in the local vars (e.g. arrow function params)
        if self
            .local_vars
            .iter()
            .rfind(|it| &it.sym == symbol)
            .is_some()
        {
            self.has_js_bindings = true;
            return IdentTransformStrategy::LeaveUnchanged;
        }

        let binding_type = self
            .bindings_helper
            .get_var_binding_type(self.current_scope, symbol);

        // Template local binding doesn't need any processing
        if let BindingTypes::TemplateLocal = binding_type {
            self.has_js_bindings = true;
            self.has_template_scope_ref = true;
            return IdentTransformStrategy::LeaveUnchanged;
        }

        // Props aliased have their own logic
        if let BindingTypes::PropsAliased = binding_type {
            self.has_js_bindings = true;

            let member_obj_atom = if self.is_inline {
                fervid_atom!("__props")
            } else {
                fervid_atom!("$props")
            };

            let Some(original_prop_name) = self.bindings_helper.props_aliases.get(symbol) else {
                // TODO this is technically an error - alias for a `PropsAliased` binding was not found
                return IdentTransformStrategy::LeaveUnchanged;
            };

            let member_prop = if is_valid_propname(original_prop_name) {
                MemberProp::Ident(IdentName {
                    span: ident.span,
                    sym: original_prop_name.to_owned(),
                })
            } else {
                MemberProp::Computed(ComputedPropName {
                    span: DUMMY_SP,
                    expr: Box::new(Expr::Lit(Lit::Str(Str {
                        span: DUMMY_SP,
                        value: original_prop_name.to_owned().into(),
                        raw: None,
                    }))),
                })
            };

            return IdentTransformStrategy::RewriteWithMemberExpr(MemberExpr {
                span: DUMMY_SP,
                obj: Box::new(Expr::Ident(Ident {
                    span: DUMMY_SP,
                    ctxt: Default::default(),
                    sym: member_obj_atom,
                    optional: false,
                })),
                prop: member_prop,
            });
        }

        // Get the prefix which fits the scope (e.g. `_ctx.` for unknown scopes, `$setup.` for setup scope)
        if let Some(prefix) = get_prefix(&binding_type, self.is_inline) {
            self.has_js_bindings = true;
            return IdentTransformStrategy::Prefix(prefix);
        }

        // Non-inline logic ends here
        if !self.is_inline {
            return IdentTransformStrategy::LeaveUnchanged;
        }

        // Add a flag that binding is dynamic
        if matches!(
            binding_type,
            BindingTypes::SetupLet
                | BindingTypes::SetupReactiveConst
                | BindingTypes::SetupMaybeRef
                | BindingTypes::SetupRef
                | BindingTypes::Imported
        ) {
            self.has_js_bindings = true;
        }

        match binding_type {
            // Update expression with MaybeRef: `maybe++` -> `maybe.value++`
            BindingTypes::SetupMaybeRef
                if self.is_in_destructure_assign
                    || (self.is_in_assign_target && !self.is_v_model_transform)
                    || self.update_expr_helper.is_some() =>
            {
                IdentTransformStrategy::DotValue
            }

            // Update expression with SetupLet: `lett++` -> `isRef(lett) ? lett.value++ : lett++`
            BindingTypes::SetupLet if self.update_expr_helper.is_some() => {
                IdentTransformStrategy::IsRefCheckUpdate
            }

            BindingTypes::SetupMaybeRef | BindingTypes::SetupLet | BindingTypes::Imported => {
                IdentTransformStrategy::Unref
            }
            BindingTypes::SetupRef => IdentTransformStrategy::DotValue,
            BindingTypes::SetupConst
            | BindingTypes::SetupReactiveConst
            | BindingTypes::LiteralConst => IdentTransformStrategy::LeaveUnchanged,
            _ => IdentTransformStrategy::LeaveUnchanged,
        }
    }

    fn visit_function_statement(&mut self, stmt: &mut Stmt) {
        // Add the temporary variables
        if let Stmt::Decl(decl) = stmt {
            match decl {
                Decl::Class(cls) => self.local_vars.push(SetupBinding::new_spanned(
                    cls.ident.sym.to_owned(),
                    BindingTypes::TemplateLocal,
                    cls.ident.span,
                )),
                Decl::Fn(fn_decl) => self.local_vars.push(SetupBinding::new_spanned(
                    fn_decl.ident.sym.to_owned(),
                    BindingTypes::TemplateLocal,
                    fn_decl.ident.span,
                )),
                Decl::Var(var_decl) => {
                    for var_decl_it in var_decl.decls.iter() {
                        extract_variables_from_pat(&var_decl_it.name, &mut self.local_vars, true);
                    }
                }
                _ => {}
            }
        }

        stmt.visit_mut_with(self);
    }

    /// Equivalent of `asParams` transform inside vuejs-core,
    /// but adapted to work with the existing visitor.
    ///
    /// This should normally happen after param pattern variables were collected.
    /// The reason for that is that JS first reads param names, and only then
    /// processes their initialization. For example, this snippet:
    /// ```typescript
    /// const v = "outer";
    /// function f(x = v, v = "inner") { return x; }
    /// f()
    /// ```
    /// Actually produces `ReferenceError: Cannot access 'v' before initialization`,
    /// but works when you provide the value:
    /// ```typescript
    /// f("value")
    /// ```
    /// That in turn means that we should also first collect parameter names,
    /// and only then do our transformation (i.e. call this function after collection).
    fn visit_parameter_patterns(&mut self, params: &mut [Pat]) {
        // Defaults may reference bindings from other parameters
        self.local_vars.reserve(params.len());
        for param in params.iter() {
            extract_variables_from_pat(param, &mut self.local_vars, true);
        }
        for param in params {
            self.visit_parameter_pattern(param);
        }
    }

    fn visit_parameter_pattern(&mut self, pat: &mut Pat) {
        match pat {
            Pat::Ident(_) | Pat::Invalid(_) => {}

            Pat::Array(array) => {
                for element in array.elems.iter_mut().flatten() {
                    self.visit_parameter_pattern(element);
                }
            }

            Pat::Rest(rest) => {
                self.visit_parameter_pattern(&mut rest.arg);
            }

            Pat::Assign(assign) => {
                self.visit_parameter_pattern(&mut assign.left);
                assign.right.visit_mut_with(self);
            }

            Pat::Object(object) => {
                for property in &mut object.props {
                    match property {
                        // For key-value pat (`{ x: y }`), transform the value
                        // and the key if it is computed (`{ [x]: y }`)
                        ObjectPatProp::KeyValue(property) => {
                            if let PropName::Computed(key) = &mut property.key {
                                key.expr.visit_mut_with(self);
                            }
                            self.visit_parameter_pattern(&mut property.value);
                        }

                        // For assign object pat (`{ x = y }`), only transform the value
                        ObjectPatProp::Assign(property) => {
                            if let Some(value) = &mut property.value {
                                value.visit_mut_with(self);
                            }
                        }

                        ObjectPatProp::Rest(rest) => {
                            self.visit_parameter_pattern(&mut rest.arg);
                        }
                    }
                }
            }

            Pat::Expr(expr) => {
                expr.visit_mut_with(self);
            }
        }
    }
}

/// Gets the variable prefix depending on if we are compiling the template in inline mode.
/// This is used for transformations.
/// ## Example
/// `data()` variable `foo` in non-inline compilation becomes `$data.foo`.\
/// `setup()` ref variable `bar` in non-inline compilation becomes `$setup.bar`,
/// but in the inline compilation it remains the same.
pub fn get_prefix(binding_type: &BindingTypes, is_inline: bool) -> Option<FervidAtom> {
    // For inline mode, options API variables become prefixed
    if is_inline {
        return match binding_type {
            BindingTypes::Data | BindingTypes::Options | BindingTypes::Unresolved => {
                Some(fervid_atom!("_ctx"))
            }
            BindingTypes::Props => Some(fervid_atom!("__props")),
            // TODO This is not correct. The transform implementation must handle `unref`
            _ => None,
        };
    }

    match binding_type {
        BindingTypes::Data => Some(fervid_atom!("$data")),
        BindingTypes::Props => Some(fervid_atom!("$props")),
        BindingTypes::Options => Some(fervid_atom!("$options")),
        BindingTypes::TemplateLocal
        | BindingTypes::JsGlobal
        | BindingTypes::Component => None,
        BindingTypes::SetupConst
        | BindingTypes::SetupLet
        | BindingTypes::SetupMaybeRef
        | BindingTypes::SetupReactiveConst
        | BindingTypes::SetupRef
        // TODO: LiteralConst should be moved to the module top,
        // check if it should still be referenced as `$setup` then
        | BindingTypes::LiteralConst
        | BindingTypes::Imported => Some(fervid_atom!("$setup")),
        BindingTypes::Unresolved => Some(fervid_atom!("_ctx")),
        BindingTypes::PropsAliased => unimplemented!(),
    }
}

/// Generates `_isRef(ident) ? (ident).value = rhs_expr : ident = rhs_expr`
fn generate_is_ref_check_assignment(
    lhs_ident: &Ident,
    rhs_expr: &Expr,
    op: AssignOp,
    bindings_helper: &mut BindingsHelper,
    is_reassignable: bool,
) -> Box<Expr> {
    // Get `isRef` helper
    let is_ref_ident = VueImports::IsRef.as_atom();
    bindings_helper.vue_imports |= VueImports::IsRef;

    // `ident` expression
    let ident_expr = Box::new(Expr::Ident(lhs_ident.to_owned()));
    let ident_assign_target = AssignTarget::Simple(SimpleAssignTarget::Ident(BindingIdent {
        id: lhs_ident.to_owned(),
        type_ann: None,
    }));

    // `isRef(ident)`
    let condition = Box::new(Expr::Call(CallExpr {
        span: DUMMY_SP,
        ctxt: Default::default(),
        callee: Callee::Expr(Box::new(Expr::Ident(is_ref_ident.into_ident()))),
        args: vec![ExprOrSpread {
            spread: None,
            expr: ident_expr.to_owned(),
        }],
        type_args: None,
    }));

    // `ident.value`
    let ident_dot_value = AssignTarget::Simple(SimpleAssignTarget::Member(MemberExpr {
        span: DUMMY_SP,
        obj: ident_expr.to_owned(),
        prop: MemberProp::Ident(IdentName {
            span: DUMMY_SP,
            sym: fervid_atom!("value"),
        }),
    }));

    // `ident.value = rhs_expr`
    let positive_assign = wrap_in_assignment(ident_dot_value, Box::new(rhs_expr.to_owned()), op);

    // `ident = rhs_expr` or `null`
    let negative_assign = if is_reassignable {
        wrap_in_assignment(ident_assign_target, Box::new(rhs_expr.to_owned()), op)
    } else {
        Box::new(Expr::Lit(Lit::Null(Null { span: DUMMY_SP })))
    };

    Box::new(Expr::Cond(CondExpr {
        span: DUMMY_SP,
        test: condition,
        cons: positive_assign,
        alt: negative_assign,
    }))
}

/// Generates `_isRef(ident) ? ident.value++ : ident++`
fn generate_is_ref_check_update(
    ident: &Ident,
    op: UpdateOp,
    prefix: bool,
    bindings_helper: &mut BindingsHelper,
) -> Expr {
    // Get `isRef` helper
    let is_ref_ident = VueImports::IsRef.as_atom();
    bindings_helper.vue_imports |= VueImports::IsRef;

    // `ident` expression
    let ident_expr = Box::new(Expr::Ident(ident.to_owned()));

    // `isRef(ident)`
    let condition = Box::new(Expr::Call(CallExpr {
        span: DUMMY_SP,
        ctxt: Default::default(),
        callee: Callee::Expr(Box::new(Expr::Ident(is_ref_ident.into_ident()))),
        args: vec![ExprOrSpread {
            spread: None,
            expr: ident_expr.to_owned(),
        }],
        type_args: None,
    }));

    // `ident.value`
    let ident_dot_value = Box::new(Expr::Member(MemberExpr {
        span: DUMMY_SP,
        obj: ident_expr.to_owned(),
        prop: MemberProp::Ident(IdentName {
            span: DUMMY_SP,
            sym: fervid_atom!("value"),
        }),
    }));

    // `ident.value++`
    let positive_update = Box::new(Expr::Update(UpdateExpr {
        span: DUMMY_SP,
        op,
        prefix,
        arg: ident_dot_value,
    }));

    // `ident++`
    let negative_update = Box::new(Expr::Update(UpdateExpr {
        span: DUMMY_SP,
        op,
        prefix,
        arg: ident_expr,
    }));

    Expr::Cond(CondExpr {
        span: DUMMY_SP,
        test: condition,
        cons: positive_update,
        alt: negative_update,
    })
}

/// Wraps `expr` to `expr = $event`
#[inline]
fn wrap_in_assignment(lhs: AssignTarget, rhs_expr: Box<Expr>, op: AssignOp) -> Box<Expr> {
    Box::new(Expr::Assign(AssignExpr {
        span: DUMMY_SP,
        op,
        left: lhs,
        right: rhs_expr,
    }))
}

fn wrap_in_model_event_arrow(expr: Box<Expr>, is_ts: bool) -> Box<Expr> {
    let type_ann = is_ts.then(|| {
        Box::new(TsTypeAnn {
            span: DUMMY_SP,
            type_ann: Box::new(TsType::TsKeywordType(TsKeywordType {
                span: DUMMY_SP,
                kind: TsKeywordTypeKind::TsAnyKeyword,
            })),
        })
    });

    // $event or $event: any
    let event = Pat::Ident(BindingIdent {
        id: fervid_atom!("$event").into_ident(),
        type_ann,
    });

    Box::new(Expr::Arrow(ArrowExpr {
        span: DUMMY_SP,
        ctxt: Default::default(),
        params: vec![event],
        body: Box::new(ArrowFunctionBody::Expr(expr)),
        is_async: false,
        is_generator: false,
        type_params: None,
        return_type: None,
    }))
}

pub fn is_model_member_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(ident) => ident.sym != "undefined",
        Expr::Member(_) => true,
        Expr::OptChain(chain) => {
            // Member check is to match vuejs-core
            // https://github.com/vuejs/core/blob/a2b40db9a83b36ed9da3a16403cf8f040262d73f/packages/compiler-core/src/utils.ts#L179
            matches!(chain.base.as_ref(), OptChainBase::Member(_))
        }
        Expr::Paren(paren) => is_model_member_expression(&paren.expr),
        Expr::TsNonNull(non_null) => is_model_member_expression(&non_null.expr),
        Expr::TsAs(ts_as) => is_model_member_expression(&ts_as.expr),
        Expr::TsInstantiation(instantiation) => is_model_member_expression(&instantiation.expr),
        Expr::TsSatisfies(satisfies) => is_model_member_expression(&satisfies.expr),
        Expr::TsTypeAssertion(assertion) => is_model_member_expression(&assertion.expr),
        _ => false,
    }
}

fn convert_expr_to_assign_target(expr: Expr) -> Option<AssignTarget> {
    if !is_model_member_expression(&expr) {
        return None;
    }

    // Because AssignTarget is strongly typed, we have to map from `Expr` to `AssignTarget`
    match expr {
        Expr::Ident(ident) => Some(AssignTarget::Simple(SimpleAssignTarget::Ident(
            BindingIdent {
                id: ident,
                type_ann: None, // required by SWC
            },
        ))),

        Expr::Member(member) => Some(AssignTarget::Simple(SimpleAssignTarget::Member(member))),
        Expr::Paren(paren) => Some(AssignTarget::Simple(SimpleAssignTarget::Paren(paren))),
        Expr::SuperProp(super_prop) => Some(AssignTarget::Simple(SimpleAssignTarget::SuperProp(
            super_prop,
        ))),
        Expr::OptChain(opt_chain) => Some(AssignTarget::Simple(SimpleAssignTarget::OptChain(
            opt_chain,
        ))),
        Expr::TsNonNull(non_null) => Some(AssignTarget::Simple(SimpleAssignTarget::TsNonNull(
            non_null,
        ))),
        Expr::TsAs(ts_as) => Some(AssignTarget::Simple(SimpleAssignTarget::TsAs(ts_as))),
        Expr::TsInstantiation(inst) => Some(AssignTarget::Simple(
            SimpleAssignTarget::TsInstantiation(inst),
        )),
        Expr::TsSatisfies(sat) => Some(AssignTarget::Simple(SimpleAssignTarget::TsSatisfies(sat))),
        Expr::TsTypeAssertion(type_assert) => Some(AssignTarget::Simple(
            SimpleAssignTarget::TsTypeAssertion(type_assert),
        )),

        // Maybe some other expressions can be a valid assignment target, but I trust SWC here
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        BindingsHelper, SetupBinding, TemplateScope,
        template::{expr_transform::BindingsHelperTransform, js_builtins::JS_BUILTINS},
        test_utils::{js, pat, to_str, ts},
    };
    use fervid_core::{
        BindingTypes, ConstantTypes, FervidAtom, TemplateGenerationMode, fervid_atom,
    };
    use smallvec::SmallVec;

    #[test]
    fn it_acknowledges_builtins() {
        let mut helper = BindingsHelper::default();

        for builtin in JS_BUILTINS.iter() {
            assert_eq!(
                BindingTypes::JsGlobal,
                helper.get_var_binding_type(0, &FervidAtom::from(*builtin))
            );
        }

        // Check inline mode as well
        helper.template_generation_mode = TemplateGenerationMode::Inline;
        for builtin in JS_BUILTINS.iter() {
            assert_eq!(
                BindingTypes::JsGlobal,
                helper.get_var_binding_type(0, &FervidAtom::from(*builtin))
            );
        }
    }

    #[test]
    fn it_keeps_newer_standard_globals_unprefixed() {
        let mut helper = BindingsHelper::default();

        for name in [
            "Float16Array",
            "SuppressedError",
            "DisposableStack",
            "AsyncDisposableStack",
        ] {
            assert_eq!(
                helper.get_var_binding_type(0, &FervidAtom::from(name)),
                BindingTypes::JsGlobal,
                "{name}"
            );
            let mut expression = js(name);
            helper.transform_expr(&mut expression, 0);
            assert_eq!(to_str(&expression), name);
        }
    }

    #[test]
    fn it_classifies_constant_sources_and_dynamic_controls() {
        let mut helper = BindingsHelper {
            template_generation_mode: TemplateGenerationMode::Inline,
            ..Default::default()
        };
        helper.setup_bindings.extend([
            SetupBinding::new(fervid_atom!("list"), BindingTypes::SetupConst),
            SetupBinding::new(fervid_atom!("label"), BindingTypes::LiteralConst),
            SetupBinding::new(fervid_atom!("items"), BindingTypes::SetupRef),
            SetupBinding::new(
                fervid_atom!("reactiveList"),
                BindingTypes::SetupReactiveConst,
            ),
        ]);

        for (source, expected_type, has_js_bindings) in [
            ("3", ConstantTypes::CanStringify, false),
            ("[1, 2, 3]", ConstantTypes::CanStringify, false),
            ("{ a: 1 }", ConstantTypes::CanStringify, false),
            ("1 + 2", ConstantTypes::CanStringify, false),
            ("`constant`", ConstantTypes::CanStringify, false),
            ("list", ConstantTypes::CanSkipPatch, false),
            ("label", ConstantTypes::CanSkipPatch, false),
            ("Number('1')", ConstantTypes::CanSkipPatch, false),
            ("Math.max(1, 2)", ConstantTypes::CanSkipPatch, false),
            ("Math.round(2.7)", ConstantTypes::CanSkipPatch, false),
            ("parseInt('2', 10)", ConstantTypes::CanSkipPatch, false),
            ("encodeURI('a b')", ConstantTypes::CanSkipPatch, false),
            ("items", ConstantTypes::NotConstant, true),
            ("reactiveList", ConstantTypes::NotConstant, true),
            ("Math.random()", ConstantTypes::NotConstant, false),
            ("parseInt(items)", ConstantTypes::NotConstant, true),
            ("Math.round(items)", ConstantTypes::NotConstant, true),
            ("Date.now()", ConstantTypes::NotConstant, false),
            ("list.slice()", ConstantTypes::NotConstant, false),
            ("list.length", ConstantTypes::NotConstant, false),
            ("list || []", ConstantTypes::NotConstant, false),
            ("[list]", ConstantTypes::NotConstant, false),
            ("[...list]", ConstantTypes::NotConstant, false),
            ("[...[1, 2]]", ConstantTypes::NotConstant, false),
            ("{ ...list }", ConstantTypes::NotConstant, false),
            ("{ [list]: 1 }", ConstantTypes::NotConstant, false),
            ("Number(items)", ConstantTypes::NotConstant, true),
            ("getList()", ConstantTypes::NotConstant, true),
            ("(list)", ConstantTypes::CanSkipPatch, false),
            ("((list))", ConstantTypes::CanSkipPatch, false),
            ("(list || [])", ConstantTypes::NotConstant, false),
        ] {
            let mut expression = js(source);
            let metadata = helper.transform_expr(&mut expression, 0);
            assert_eq!(metadata.const_type, expected_type, "{source}");
            assert_eq!(metadata.has_js_bindings, has_js_bindings, "{source}");
        }

        helper.template_scopes.push(TemplateScope {
            variables: SmallVec::from_vec(vec![fervid_atom!("list")]),
            parent: 0,
        });
        let mut shadowed = js("list");
        let metadata = helper.transform_expr(&mut shadowed, 0);
        assert_eq!(metadata.const_type, ConstantTypes::NotConstant);
        assert!(metadata.has_template_scope_ref);
    }

    #[test]
    fn it_classifies_setup_constants_before_render_function_prefixing() {
        let mut helper = BindingsHelper::default();
        helper.setup_bindings.push(SetupBinding::new(
            fervid_atom!("list"),
            BindingTypes::SetupConst,
        ));
        let mut expression = js("list");

        let metadata = helper.transform_expr(&mut expression, 0);

        assert_eq!(metadata.const_type, ConstantTypes::CanSkipPatch);
        assert!(metadata.has_js_bindings);
        assert_eq!(to_str(&expression), "$setup.list");
    }

    #[test]
    fn it_classifies_transparent_typescript_wrappers() {
        let mut helper = BindingsHelper {
            template_generation_mode: TemplateGenerationMode::Inline,
            ..Default::default()
        };
        helper.setup_bindings.extend([
            SetupBinding::new(fervid_atom!("list"), BindingTypes::SetupConst),
            SetupBinding::new(fervid_atom!("items"), BindingTypes::SetupRef),
        ]);

        for source in ["list as number[]", "list!", "(list as number[])!"] {
            let mut expression = ts(source);
            let metadata = helper.transform_expr(&mut expression, 0);
            assert_eq!(metadata.const_type, ConstantTypes::CanSkipPatch, "{source}");
        }

        let mut dynamic = ts("items as number[]");
        let metadata = helper.transform_expr(&mut dynamic, 0);
        assert_eq!(metadata.const_type, ConstantTypes::NotConstant);
    }

    #[test]
    fn it_acknowledges_local_vars() {
        let mut helper = BindingsHelper::default();

        macro_rules! test {
            ($expr: literal, $expected: literal) => {
                let mut expr = js($expr);
                helper.transform_expr(&mut expr, 0);

                assert_eq!(to_str(&expr), $expected);
            };
        }

        test!(
            "$event => console.log($event)",
            "$event=>console.log($event)"
        );
        test!(
            "$event => console.log($event, foo)",
            "$event=>console.log($event,_ctx.foo)"
        );
        test!("x => y => doSmth(x, y, z)", "x=>y=>_ctx.doSmth(x,y,_ctx.z)");
        test!(
            "(x => doSmth(x), y => doSmth(x))",
            "(x=>_ctx.doSmth(x),y=>_ctx.doSmth(_ctx.x))"
        );
        test!(
            "(x => doSmth(x), () => doSmth(x))",
            "(x=>_ctx.doSmth(x),()=>_ctx.doSmth(_ctx.x))"
        );
    }

    // Additional parameter-scope tests checked against vuejs compiler-sfc 3.5.45
    // https://github.com/vuejs/core/blob/8b479a89445868d474f17e2d837765e7c9ece5e4/packages/compiler-core/src/babelUtils.ts#L197-L325
    #[test]
    fn it_transforms_nested_function_parameter_defaults() {
        assert_expression_transform(
            "function (x = name, y = x, z = function(v) { return y + bar - v }, v = foo) {}",
            "function(x=_ctx.name,y=x,z=function(v){return y+_ctx.bar-v;},v=_ctx.foo){}",
        );
    }

    #[test]
    fn it_collects_all_arrow_parameters_before_defaults() {
        // A direct read preserves the local binding's temporal dead zone
        assert_expression_transform("(x = v, v = foo) => x + v", "(x=v,v=_ctx.foo)=>x+v");
        // A closure reads the same binding after parameter initialization
        assert_expression_transform("(x = () => v, v = foo) => x()", "(x=()=>v,v=_ctx.foo)=>x()");
    }

    #[test]
    fn it_restores_parameter_and_function_name_scopes() {
        assert_expression_transform(
            "(function recur(x = recur) { return recur(x) }, recur)",
            "(function recur(x=recur){return recur(x);},_ctx.recur)",
        );
        assert_expression_transform("((x = outer) => x, x)", "((x=_ctx.outer)=>x,_ctx.x)");
    }

    #[test]
    fn it_keeps_function_body_bindings_out_of_parameter_defaults() {
        assert_expression_transform(
            "function (x = foo) { const foo = 1; return x + foo }",
            "function(x=_ctx.foo){const foo=1;return x+foo;}",
        );
    }

    #[test]
    fn it_transforms_parameter_computed_keys_and_nested_defaults() {
        assert_expression_transform(
            "({ [key]: value = fallback, nested: [item = value], ...rest }) => value + item + rest + key",
            "({[_ctx.key]:value=_ctx.fallback,nested:[item=value],...rest})=>value+item+rest+_ctx.key",
        );
    }

    #[test]
    fn it_tracks_nested_array_rest_arrow_parameters() {
        assert_expression_transform("(...[foo = outer]) => foo", "(...[foo=_ctx.outer])=>foo");
    }

    #[test]
    fn it_tracks_nested_array_rest_function_parameters() {
        assert_expression_transform(
            "function ([...[foo]]) { return foo + outer }",
            "function([...[foo]]){return foo+_ctx.outer;}",
        );
    }

    #[test]
    fn it_tracks_object_pattern_inside_array_rest_parameters() {
        assert_expression_transform(
            "([...{ length }]) => length + outer",
            "([...{length}])=>length+_ctx.outer",
        );
    }

    #[test]
    fn it_tracks_nested_rest_bindings_in_function_body() {
        assert_expression_transform(
            "() => { const [...[foo]] = items; return foo + outer }",
            "()=>{const[...[foo]]=_ctx.items;return foo+_ctx.outer;}",
        );
    }

    #[test]
    fn it_tracks_nested_rest_bindings_in_root_parameter_pattern() {
        let mut helper = BindingsHelper::default();

        let mut pattern = pat("[...[foo = outer, bar = foo]]");
        helper.transform_pat(&mut pattern, 0);
        assert_eq!(to_str(&pattern), "[...[foo=_ctx.outer,bar=foo]]");

        // Root parameter locals must not leak into a subsequent expression transform
        let mut outside = js("foo");
        helper.transform_expr(&mut outside, 0);
        assert_eq!(to_str(&outside), "_ctx.foo");
    }

    #[test]
    fn it_transforms_computed_member_keys() {
        let mut helper = BindingsHelper::default();

        for (input, expected) in [
            ("foo[bar]", "_ctx.foo[_ctx.bar]"),
            ("foo[bar][baz]", "_ctx.foo[_ctx.bar][_ctx.baz]"),
            ("foo.bar", "_ctx.foo.bar"),
        ] {
            let mut expr = js(input);
            helper.transform_expr(&mut expr, 0);

            assert_eq!(to_str(&expr), expected);
        }
    }

    #[test]
    fn it_works_with_template_scope_hierarchy() {
        let v_root = fervid_atom!("root");
        let root_scope = TemplateScope {
            parent: 0,
            variables: SmallVec::from(vec![v_root.to_owned()]),
        };

        let v_child1 = fervid_atom!("child1");
        let v_child2 = fervid_atom!("child2");
        let child_scope = TemplateScope {
            parent: 0,
            variables: SmallVec::from_vec(vec![v_child1.to_owned(), v_child2.to_owned()]),
        };

        let v_grand1_1 = fervid_atom!("grand1_1");
        let v_grand1_2 = fervid_atom!("grand1_2");
        let grandchild1_scope = TemplateScope {
            parent: 1,
            variables: SmallVec::from_vec(vec![v_grand1_1.to_owned(), v_grand1_2.to_owned()]),
        };

        let v_grand2_1 = fervid_atom!("grand2_1");
        let v_grand2_2 = fervid_atom!("grand2_2");
        let grandchild2_scope = TemplateScope {
            parent: 1,
            variables: SmallVec::from_vec(vec![v_grand2_1.to_owned(), v_grand2_2.to_owned()]),
        };

        let mut scope_helper = BindingsHelper::default();
        scope_helper.template_scopes.extend(vec![
            root_scope,
            child_scope,
            grandchild1_scope,
            grandchild2_scope,
        ]);

        // Measure time to get an idea on performance
        // TODO move this to Criterion
        let st0 = std::time::Instant::now();

        // All scopes have a root variable
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_root),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_root),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_root),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_root),
            BindingTypes::TemplateLocal
        );
        println!("Elapsed root: {:?}", st0.elapsed());

        // Only `child1` and its children have `child1` and `child2` vars
        let st1 = std::time::Instant::now();
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_child1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_child1),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_child1),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_child1),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_child2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_child2),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_child2),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_child2),
            BindingTypes::TemplateLocal
        );
        println!("Elapsed child1: {:?}", st1.elapsed());

        // Only `grandchild1` has `grand1_1` and `grand1_2` vars
        let st2 = std::time::Instant::now();
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_grand1_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_grand1_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_grand1_1),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_grand1_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_grand1_2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_grand1_2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_grand1_2),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_grand1_2),
            BindingTypes::Unresolved
        );
        println!("Elapsed grand1: {:?}", st2.elapsed());

        // Only `grandchild2` has `grand2_1` and `grand2_2` vars
        let st3 = std::time::Instant::now();
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_grand2_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_grand2_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_grand2_1),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_grand2_1),
            BindingTypes::TemplateLocal
        );
        assert_eq!(
            scope_helper.get_var_binding_type(0, &v_grand2_2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(1, &v_grand2_2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(2, &v_grand2_2),
            BindingTypes::Unresolved
        );
        assert_eq!(
            scope_helper.get_var_binding_type(3, &v_grand2_2),
            BindingTypes::TemplateLocal
        );
        println!("Elapsed grand2: {:?}", st3.elapsed());

        println!("Elapsed total: {:?}", st0.elapsed())
    }

    #[test]
    fn it_works_with_imported() {
        let mut helper = BindingsHelper {
            template_generation_mode: TemplateGenerationMode::Inline,
            ..Default::default()
        };

        // import imported from './somewhere'
        helper.setup_bindings.push(SetupBinding::new(
            fervid_atom!("imported"),
            BindingTypes::Imported,
        ));

        macro_rules! test {
            ($expr: literal, $expected: literal) => {
                let mut expr = js($expr);
                helper.transform_expr(&mut expr, 0);

                assert_eq!(to_str(&expr), $expected);
            };
        }

        test!("imported", "_unref(imported)");
        test!("imported.value", "_unref(imported).value");

        helper.template_generation_mode = TemplateGenerationMode::RenderFn;

        test!("imported", "$setup.imported");
        test!("imported.value", "$setup.imported.value");
    }

    fn assert_expression_transform(input: &str, expected: &str) {
        let mut helper = BindingsHelper::default();
        let mut expression = js(input);
        helper.transform_expr(&mut expression, 0);
        assert_eq!(to_str(&expression), expected, "{input}");
    }
}
