use fervid_core::{
    BindingTypes, FervidAtom, IntoIdent, SfcTemplateBlock, TemplateGenerationMode, VueImports,
    fervid_atom,
};
use fxhash::FxHashMap;
use swc_core::{
    atoms::Atom,
    common::{BytePos, DUMMY_SP, FileName, SourceMap, source_map::SourceMapGenConfig, sync::Lrc},
    ecma::{
        ast::{
            ArrowExpr, ArrowFunctionBody, AssignExpr, BindingIdent, CallExpr, Callee, Decl,
            ExportDefaultExpr, Expr, ExprOrSpread, ExprStmt, Function, FunctionBody, GetterProp,
            Ident, IdentName, ImportDecl, MethodProp, Module, ModuleDecl, ModuleItem, ObjectLit,
            Param, Pat, Prop, PropName, PropOrSpread, ReturnStmt, SetterProp, Stmt, Str, VarDecl,
            VarDeclKind, VarDeclarator,
        },
        visit::{Visit, VisitWith, noop_visit_type},
    },
};
use swc_ecma_codegen::{Emitter, Node, text_writer::JsWriter};

use crate::context::CodegenContext;

impl CodegenContext {
    // TODO Generation mode? Is it relevant?
    // TODO Generating module? Or instead taking a module? Or generating an expression and merging?
    pub fn generate_sfc_template(&mut self, sfc_template: &SfcTemplateBlock) -> Option<Expr> {
        // #11: Optimization: multiple template roots
        // and all are text nodes (must be ensured by Transformer),
        // generate node sequence
        let roots = sfc_template.content.as_inline()?;
        match roots.as_slice() {
            [] => None,
            [first_child] => {
                // Generate the only child
                Some(self.generate_node(first_child, true))
            }
            _ => {
                let mut out = Vec::new();
                self.generate_node_sequence(&mut roots.iter(), &mut out, roots.len(), true);

                out.pop()
            }
        }
    }

    pub fn generate_module(
        &mut self,
        template_expr: Option<Expr>,
        mut script: Module,
        mut sfc_export_obj: ObjectLit,
        mut synthetic_setup_fn: Option<Box<Function>>,
        gen_default_as: Option<&str>,
    ) -> Module {
        let template_generation_mode = &self.bindings_helper.template_generation_mode;

        if let Some(template_expr) = template_expr {
            match template_generation_mode {
                // Generates the render expression and appends it to the end of the `setup` function.
                TemplateGenerationMode::Inline => {
                    let render_arrow = self.generate_render_arrow(template_expr);

                    let setup_function = synthetic_setup_fn.get_or_insert_with(|| {
                        Box::new(Function {
                            this_param: None,
                            params: vec![],
                            decorators: vec![],
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            body: None,
                            is_generator: false,
                            is_async: false,
                            type_params: None,
                            return_type: None,
                        })
                    });

                    let setup_body = setup_function.body.get_or_insert_with(|| FunctionBody {
                        span: DUMMY_SP,
                        stmts: Vec::with_capacity(1),
                    });

                    setup_body.stmts.push(Stmt::Return(ReturnStmt {
                        span: DUMMY_SP,
                        arg: Some(Box::new(Expr::Arrow(render_arrow))),
                    }));
                }

                // Generates the render Function to be used as a property in exported object.
                // `render(_ctx, _cache, $props, $setup, $data, $options) { /*...*/ }`
                TemplateGenerationMode::RenderFn => {
                    let render_fn = self.generate_render_fn(template_expr);

                    // When a synthetic setup function is present,
                    // we need to return bindings as its last statement
                    'return_bindings: {
                        let Some(ref mut setup_fn) = synthetic_setup_fn else {
                            break 'return_bindings;
                        };

                        let Some(ref mut setup_body) = setup_fn.body else {
                            break 'return_bindings;
                        };

                        let return_bindings = self.generate_return_bindings();
                        if !return_bindings.props.is_empty() {
                            setup_body.stmts.push(Stmt::Return(ReturnStmt {
                                span: DUMMY_SP,
                                arg: Some(Box::new(Expr::Object(return_bindings))),
                            }));
                        }
                    }

                    sfc_export_obj
                        .props
                        .push(PropOrSpread::Prop(Box::new(Prop::Method(MethodProp {
                            key: PropName::Ident(IdentName {
                                span: DUMMY_SP,
                                sym: fervid_atom!("render"),
                            }),
                            function: Box::new(render_fn),
                        }))));
                }
            }
        } else if matches!(template_generation_mode, TemplateGenerationMode::RenderFn) {
            // No template but dev mode: still generate return bindings for setup
            if let Some(ref mut setup_fn) = synthetic_setup_fn
                && let Some(ref mut setup_body) = setup_fn.body
            {
                let return_bindings = self.generate_return_bindings();
                if !return_bindings.props.is_empty() {
                    setup_body.stmts.push(Stmt::Return(ReturnStmt {
                        span: DUMMY_SP,
                        arg: Some(Box::new(Expr::Object(return_bindings))),
                    }));
                }
            }
        }

        // Add the `setup` function to the exported object
        if let Some(setup_fn) = synthetic_setup_fn {
            match setup_fn.body {
                // Append only when function has a body and it is not empty
                Some(ref b) if !b.stmts.is_empty() => {
                    sfc_export_obj
                        .props
                        .push(PropOrSpread::Prop(Box::new(Prop::Method(MethodProp {
                            key: PropName::Ident(IdentName {
                                span: DUMMY_SP,
                                sym: fervid_atom!("setup"),
                            }),
                            function: setup_fn,
                        }))));
                }

                _ => {}
            }
        }

        // Either use export object as-is or inside `defineComponent`
        let sfc_exported = if self.bindings_helper.is_ts {
            // Add /*#__PURE__*/ comment
            let obj_span = sfc_export_obj.span;
            if !obj_span.is_dummy() {
                // TODO also try to make sure that span is not dummy
            }

            Box::new(Expr::Call(CallExpr {
                span: obj_span,
                ctxt: Default::default(),
                callee: Callee::Expr(Box::new(Expr::Ident(Ident {
                    span: DUMMY_SP,
                    ctxt: Default::default(),
                    sym: self.get_and_add_import_ident(VueImports::DefineComponent),
                    optional: false,
                }))),
                args: vec![ExprOrSpread {
                    spread: None,
                    expr: Box::new(Expr::Object(sfc_export_obj)),
                }],
                type_args: None,
            }))
        } else {
            Box::new(Expr::Object(sfc_export_obj))
        };

        // Do `export default` or `const _smth = ` where variable name is passed
        let gen_default_as = if let Some(options_gen_default_as) = gen_default_as {
            ModuleItem::Stmt(Stmt::Decl(Decl::Var(Box::new(VarDecl {
                span: DUMMY_SP,
                ctxt: Default::default(),
                kind: VarDeclKind::Const,
                declare: false,
                decls: vec![VarDeclarator {
                    span: DUMMY_SP,
                    name: Pat::Ident(BindingIdent {
                        id: Ident {
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            sym: FervidAtom::from(options_gen_default_as),
                            optional: false,
                        },
                        type_ann: None,
                    }),
                    init: Some(sfc_exported),
                    definite: false,
                }],
            }))))
        } else {
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(ExportDefaultExpr {
                span: DUMMY_SP,
                expr: sfc_exported,
            }))
        };

        // Append the Vue imports
        // TODO Smart merging with user imports?
        let used_imports = self.generate_imports();
        if !used_imports.is_empty() {
            script
                .body
                .push(ModuleItem::ModuleDecl(ModuleDecl::Import(ImportDecl {
                    span: DUMMY_SP,
                    specifiers: used_imports,
                    src: Box::new(Str {
                        span: DUMMY_SP,
                        value: fervid_atom!("vue").into(),
                        raw: None,
                    }),
                    type_only: false,
                    with: None,
                    phase: Default::default(),
                })));
        }

        // Append the default export/const
        script.body.push(gen_default_as);

        script
    }

    /// Wraps the render function in an arrow expression
    ///
    /// `(_ctx, _cache) => { /*...*/ }` or `(_ctx, _cache) => /*...*/`
    pub fn generate_render_arrow(&mut self, template_expr: Expr) -> ArrowExpr {
        // Compute component and directive resolves
        let mut component_resolves = self.generate_component_resolves();
        let directive_resolves = self.generate_directive_resolves();

        let body = if directive_resolves.is_empty() && component_resolves.is_empty() {
            // We can directly return an expression from an arrow function
            Box::new(ArrowFunctionBody::Expr(Box::new(template_expr)))
        } else {
            //  We need to return a block for an arrow function
            let mut stmts: Vec<Stmt> = Vec::with_capacity(2);
            component_resolves.extend(directive_resolves);

            // Add resolves
            stmts.push(Stmt::Decl(Decl::Var(Box::new(VarDecl {
                span: DUMMY_SP,
                ctxt: Default::default(),
                kind: VarDeclKind::Const,
                declare: false,
                decls: component_resolves,
            }))));

            // Add template expression return
            stmts.push(Stmt::Return(ReturnStmt {
                arg: Some(Box::new(template_expr)),
                span: DUMMY_SP,
            }));

            Box::new(ArrowFunctionBody::FunctionBody(FunctionBody {
                span: DUMMY_SP,
                stmts,
            }))
        };

        macro_rules! param {
            ($ident: expr) => {
                Pat::Ident(BindingIdent {
                    id: Ident {
                        span: DUMMY_SP,
                        ctxt: Default::default(),
                        sym: FervidAtom::from($ident),
                        optional: false,
                    },
                    type_ann: None,
                })
            };
        }

        ArrowExpr {
            span: DUMMY_SP,
            ctxt: Default::default(),
            params: vec![param!("_ctx"), param!("_cache")],
            body,
            is_async: false,
            is_generator: false,
            type_params: None,
            return_type: None,
        }
    }

    /// Wraps the render function in a `Function`.
    ///
    /// It always includes the provided `template_expr` as the last return statement.
    /// When components and/or directives are present, their corresponding `resolve`s are generated here.
    pub fn generate_render_fn(&mut self, template_expr: Expr) -> Function {
        let mut fn_body_stmts: Vec<Stmt> = Vec::with_capacity(3);

        // Compute component and directive resolves
        let mut component_resolves = self.generate_component_resolves();
        let directive_resolves = self.generate_directive_resolves();

        // Add them
        if !directive_resolves.is_empty() || !component_resolves.is_empty() {
            component_resolves.extend(directive_resolves);

            fn_body_stmts.push(Stmt::Decl(Decl::Var(Box::new(VarDecl {
                span: DUMMY_SP,
                ctxt: Default::default(),
                kind: VarDeclKind::Const,
                declare: false,
                decls: component_resolves,
            }))));
        }

        // Add template expression return
        fn_body_stmts.push(Stmt::Return(ReturnStmt {
            arg: Some(Box::new(template_expr)),
            span: DUMMY_SP,
        }));

        macro_rules! param {
            ($ident: expr) => {
                Param {
                    span: DUMMY_SP,
                    decorators: vec![],
                    pat: Pat::Ident(BindingIdent {
                        id: Ident {
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            sym: FervidAtom::from($ident),
                            optional: false,
                        },
                        type_ann: None,
                    }),
                }
            };
        }

        Function {
            this_param: None,
            // Render function params
            params: vec![
                param!("_ctx"),
                param!("_cache"),
                param!("$props"),
                param!("$setup"),
                param!("$data"),
                param!("$options"),
            ],
            decorators: vec![],
            span: DUMMY_SP,
            ctxt: Default::default(),
            body: Some(FunctionBody {
                span: DUMMY_SP,
                stmts: fn_body_stmts,
            }),
            is_generator: false,
            is_async: false,
            type_params: None,
            return_type: None,
        }
    }

    /// Generates bindings for a synthetic setup function when used in combination
    /// with `TemplateGenerationMode::RenderFn`.
    pub fn generate_return_bindings(&self) -> ObjectLit {
        let mut props =
            Vec::<PropOrSpread>::with_capacity(self.bindings_helper.used_bindings.len());

        let options_api_iter = self
            .bindings_helper
            .options_api_bindings
            .as_ref()
            .map_or_else(
                || [].iter().chain([].iter()),
                |v| v.imports.iter().chain(v.setup.iter()),
            );
        let setup_iter = self.bindings_helper.setup_bindings.iter();

        let all_bindings = options_api_iter.chain(setup_iter);
        let is_ts = self.bindings_helper.is_ts;

        // https://github.com/vuejs/core/blob/530d9ec5f69a39246314183d942d37986c01dc46/packages/compiler-sfc/src/compileScript.ts#L826-L844
        for binding in all_bindings {
            // Skip if TS and the import is unused
            if is_ts
                && matches!(
                    binding.binding_type,
                    BindingTypes::Imported | BindingTypes::Component
                )
                && !self
                    .bindings_helper
                    .used_bindings
                    .contains_key(&binding.sym)
            {
                continue;
            }

            match binding.binding_type {
                // `get smth() { return smth }`
                BindingTypes::Imported => {
                    let ident = Ident {
                        span: DUMMY_SP,
                        ctxt: Default::default(),
                        sym: binding.sym.to_owned(),
                        optional: false,
                    };
                    props.push(PropOrSpread::Prop(Box::new(Prop::Getter(GetterProp {
                        span: DUMMY_SP,
                        key: PropName::Ident(ident.to_owned().into()),
                        function: Box::new(Function {
                            this_param: None,
                            params: vec![],
                            decorators: vec![],
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            body: Some(FunctionBody {
                                span: DUMMY_SP,
                                stmts: vec![Stmt::Return(ReturnStmt {
                                    span: DUMMY_SP,
                                    arg: Some(Box::new(Expr::Ident(ident))),
                                })],
                            }),
                            is_generator: false,
                            is_async: false,
                            type_params: None,
                            return_type: None,
                        }),
                    }))));
                }

                // `get smth() { return smth }`
                // `set smth(v) { smth = v }`
                BindingTypes::SetupLet => {
                    let ident = Ident {
                        span: DUMMY_SP,
                        ctxt: Default::default(),
                        sym: binding.sym.to_owned(),
                        optional: false,
                    };

                    // `get smth() { return smth }`
                    props.push(PropOrSpread::Prop(Box::new(Prop::Getter(GetterProp {
                        span: DUMMY_SP,
                        key: PropName::Ident(ident.to_owned().into()),
                        function: Box::new(Function {
                            this_param: None,
                            params: vec![],
                            decorators: vec![],
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            body: Some(FunctionBody {
                                span: DUMMY_SP,
                                stmts: vec![Stmt::Return(ReturnStmt {
                                    span: DUMMY_SP,
                                    arg: Some(Box::new(Expr::Ident(ident.to_owned()))),
                                })],
                            }),
                            is_generator: false,
                            is_async: false,
                            type_params: None,
                            return_type: None,
                        }),
                    }))));

                    // `set smth(v) { smth = v }`
                    let set_arg = if binding.sym == "v" {
                        fervid_atom!("_v")
                    } else {
                        fervid_atom!("v")
                    };
                    props.push(PropOrSpread::Prop(Box::new(Prop::Setter(SetterProp {
                        span: DUMMY_SP,
                        key: PropName::Ident(ident.to_owned().into()),
                        function: Box::new(Function {
                            this_param: None,
                            params: vec![Param {
                                span: DUMMY_SP,
                                decorators: vec![],
                                pat: Pat::Ident(BindingIdent {
                                    id: Ident {
                                        span: DUMMY_SP,
                                        ctxt: Default::default(),
                                        sym: set_arg.to_owned(),
                                        optional: false,
                                    },
                                    type_ann: None,
                                }),
                            }],
                            decorators: vec![],
                            span: DUMMY_SP,
                            ctxt: Default::default(),
                            body: Some(FunctionBody {
                                span: DUMMY_SP,
                                stmts: vec![Stmt::Expr(ExprStmt {
                                    span: DUMMY_SP,
                                    expr: Box::new(Expr::Assign(AssignExpr {
                                        span: DUMMY_SP,
                                        op: swc_core::ecma::ast::AssignOp::Assign,
                                        left: swc_core::ecma::ast::AssignTarget::Simple(
                                            swc_core::ecma::ast::SimpleAssignTarget::Ident(
                                                BindingIdent {
                                                    id: ident,
                                                    type_ann: None,
                                                },
                                            ),
                                        ),
                                        right: Box::new(Expr::Ident(set_arg.into_ident())),
                                    })),
                                })],
                            }),
                            is_generator: false,
                            is_async: false,
                            type_params: None,
                            return_type: None,
                        }),
                    }))));
                }

                BindingTypes::Component
                | BindingTypes::SetupConst
                | BindingTypes::SetupReactiveConst
                | BindingTypes::SetupMaybeRef
                | BindingTypes::SetupRef
                | BindingTypes::LiteralConst => {
                    props.push(PropOrSpread::Prop(Box::new(Prop::Shorthand(Ident {
                        span: DUMMY_SP,
                        ctxt: Default::default(),
                        sym: binding.sym.to_owned(),
                        optional: false,
                    }))));
                }

                BindingTypes::Data
                | BindingTypes::Props
                | BindingTypes::PropsAliased
                | BindingTypes::Options
                | BindingTypes::TemplateLocal
                | BindingTypes::JsGlobal
                | BindingTypes::Unresolved => {}
            }
        }

        ObjectLit {
            span: DUMMY_SP,
            props,
        }
    }

    pub fn stringify<T>(
        source: &str,
        module: &T,
        filename: FileName,
        generate_source_map: bool,
        minify: bool,
    ) -> (String, Option<String>)
    where
        T: Node + VisitWith<IdentCollector>,
    {
        let cm: Lrc<SourceMap> = Default::default();
        cm.new_source_file(Lrc::new(filename), source.to_owned());
        Self::stringify_with_source_map(module, cm, generate_source_map, minify)
    }

    /// Emits code using the source map that owns the module's spans.
    pub fn stringify_with_source_map<T>(
        module: &T,
        cm: Lrc<SourceMap>,
        generate_source_map: bool,
        minify: bool,
    ) -> (String, Option<String>)
    where
        T: Node + VisitWith<IdentCollector>,
    {
        let mut source_map_buf = vec![];

        let generated = {
            let mut buff: Vec<u8> = Vec::new();
            let src_map = if generate_source_map {
                Some(&mut source_map_buf)
            } else {
                None
            };
            let writer: JsWriter<&mut Vec<u8>> =
                JsWriter::new(cm.clone(), "\n", &mut buff, src_map);

            let mut emitter_cfg = swc_ecma_codegen::Config::default();
            emitter_cfg.minify = minify;

            let mut emitter = Emitter {
                cfg: emitter_cfg,
                comments: None,
                wr: writer,
                cm: cm.clone(),
            };

            module.emit_with(&mut emitter).expect("Failed to emit");
            String::from_utf8(buff).expect("Invalid UTF-8")
        };

        let map = if generate_source_map {
            let source_map_names = {
                let mut v = IdentCollector {
                    names: Default::default(),
                };

                module.visit_with(&mut v);

                v.names
            };

            let map = cm.build_source_map(
                &source_map_buf,
                None,
                SourceMapConfig {
                    names: &source_map_names,
                },
            );
            let mut buf = vec![];

            map.to_writer(&mut buf).expect("Failed to write source map");
            Some(String::from_utf8(buf).expect("Invalid UTF-8 in source map"))
        } else {
            None
        };

        (generated, map)
    }
}

struct SourceMapConfig<'a> {
    names: &'a FxHashMap<BytePos, FervidAtom>,
}

impl SourceMapGenConfig for SourceMapConfig<'_> {
    fn file_name_to_source(&self, f: &FileName) -> String {
        f.to_string()
    }

    fn inline_sources_content(&self, _f: &FileName) -> bool {
        true
    }

    fn name_for_bytepos(&self, pos: BytePos) -> Option<&str> {
        self.names.get(&pos).map(|v| &**v)
    }
}

// Adapted from `swc_compiler_base`
pub struct IdentCollector {
    pub names: FxHashMap<BytePos, Atom>,
}

impl Visit for IdentCollector {
    noop_visit_type!();

    fn visit_ident(&mut self, ident: &Ident) {
        self.names.insert(ident.span.lo, ident.sym.clone());
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::{
        ElementNode, Node, SfcDescriptor, SfcTemplateBlock, StartingTag, VueDirectives,
    };
    use swc_core::common::DUMMY_SP;

    use crate::{
        context::CodegenContext,
        test_utils::{NAME_ONLY_DIRECTIVE, to_str},
    };

    // Vue source: https://github.com/vuejs/core/blob/68f25a4a1957710de71731702bd42e05535f494b/packages/compiler-core/src/transform.ts#L378-L400
    #[test]
    fn multiple_sfc_roots_generate_fragment_instead_of_template_element() {
        // <template><div /><span /></template>
        let mut template = SfcTemplateBlock {
            content_span: DUMMY_SP,
            lang: "html".into(),
            content: fervid_core::SfcTemplateContent::Inline(vec![element("div"), element("span")]),
            span: DUMMY_SP,
        };

        transform_template(&mut template);

        let mut codegen = CodegenContext::default();
        let generated = codegen
            .generate_sfc_template(&template)
            .expect("multiple SFC roots should produce a Fragment");
        assert_eq!(
            to_str(generated),
            "(_openBlock(),_createElementBlock(_Fragment,null,[_createElementVNode(\"div\"),_createElementVNode(\"span\")],64))"
        );
    }

    // Vue parser reference: https://github.com/vuejs/core/blob/68f25a4a1957710de71731702bd42e05535f494b/packages/compiler-core/src/parser.ts#L638-L648
    #[test]
    fn native_template_root_keeps_template_element_tag() {
        // <template><template v-cloak><div /></template></template>
        let Node::Element(mut native_template) = element("template") else {
            panic!("test helper should create an element");
        };
        native_template.starting_tag.directives = Some(Box::new(VueDirectives {
            v_cloak: Some(NAME_ONLY_DIRECTIVE),
            ..Default::default()
        }));
        native_template.children.push(element("div"));
        let mut template = SfcTemplateBlock {
            content_span: DUMMY_SP,
            lang: "html".into(),
            content: fervid_core::SfcTemplateContent::Inline(vec![Node::Element(native_template)]),
            span: DUMMY_SP,
        };

        transform_template(&mut template);

        let mut codegen = CodegenContext::default();
        let generated = codegen
            .generate_sfc_template(&template)
            .expect("native template root should produce an element");
        assert_eq!(
            to_str(generated),
            "(_openBlock(),_createElementBlock(\"template\",null,[_createElementVNode(\"div\")]))"
        );
    }

    fn transform_template(template: &mut SfcTemplateBlock) {
        let descriptor = SfcDescriptor::default();
        let options = fervid_transform::TransformSfcOptions {
            is_prod: false,
            is_ce: false,
            inline_template: false,
            props_destructure: Default::default(),
            scope_id: "",
            filename: "anonymous.vue",
            transform_asset_urls: Default::default(),
            directive_transforms: Default::default(),
            node_transforms: Default::default(),
        };
        let mut ctx = fervid_transform::TransformSfcContext::new(&descriptor, &options);
        fervid_transform::template::transform_and_record_template(template, &mut ctx);
        assert!(ctx.errors.is_empty(), "{:#?}", ctx.errors);
    }

    fn element(tag_name: &str) -> Node {
        Node::Element(ElementNode::new(StartingTag {
            tag_name: tag_name.into(),
            attributes: vec![],
            directives: None,
        }))
    }
}
