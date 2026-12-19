use fervid_core::FervidAtom;
use fxhash::FxHashSet;
use swc_core::{
    common::{GLOBALS, Globals, Mark, Spanned, SyntaxContext},
    ecma::{
        ast::{
            Decl, Expr, ExprStmt, Ident, Module, ModuleItem, Pat, Stmt, TsModuleName, VarDecl,
            VarDeclKind, VarDeclarator,
        },
        utils::for_each_binding_ident,
        visit::{Visit, VisitMutWith, VisitWith, noop_visit_type, visit_obj_and_computed},
    },
};
use swc_ecma_transforms_base::resolver;

use crate::error::{ScriptError, ScriptErrorKind, TransformError};

#[derive(Default)]
pub(in crate::script) struct SetupLocalNames(FxHashSet<FervidAtom>);

impl SetupLocalNames {
    pub(super) fn collect_stmt(&mut self, stmt: &Stmt) {
        let ident = match stmt {
            Stmt::Decl(Decl::Var(decl)) => {
                if !decl.declare {
                    self.collect_declarators(&decl.decls);
                }
                return;
            }
            Stmt::Decl(Decl::Using(decl)) => {
                self.collect_declarators(&decl.decls);
                return;
            }
            Stmt::Decl(Decl::Class(decl)) if !decl.declare => &decl.ident,
            Stmt::Decl(Decl::Fn(decl)) if !decl.declare => &decl.ident,
            Stmt::Decl(Decl::TsEnum(decl)) if !decl.declare => &decl.id,
            Stmt::Decl(Decl::TsModule(decl)) if !decl.declare && !decl.global => {
                let TsModuleName::Ident(ident) = &decl.id else {
                    return;
                };
                ident
            }
            Stmt::Decl(_) => return,
            _ => {
                // Only `var` inside a nested statement reaches setup scope
                stmt.visit_with(self);
                return;
            }
        };
        self.0.insert(ident.sym.clone());
    }

    fn collect_declarators(&mut self, decls: &[VarDeclarator]) {
        for decl in decls {
            for_each_binding_ident(&decl.name, |binding| {
                self.0.insert(binding.sym.clone());
            });
        }
    }

    pub(super) fn check_hoisted_expr(
        &self,
        expr: &Expr,
        macro_name: &'static str,
        errors: &mut Vec<TransformError>,
    ) {
        if self.0.is_empty() || expr.is_lit() {
            return;
        }

        // Resolve just this expression in strict module scope, with no outer bindings
        let span = expr.span();
        let mut module = Module {
            span,
            body: vec![ModuleItem::Stmt(Stmt::Expr(ExprStmt {
                span,
                expr: Box::new(expr.clone()),
            }))],
            shebang: None,
        };
        GLOBALS.set(&Globals::new(), || {
            // Resolve all binding idents
            let unresolved_mark = Mark::new();
            module.visit_mut_with(&mut resolver(unresolved_mark, Mark::new(), true));

            // Check all unresolved bindings
            module.visit_with(&mut HoistedReferences {
                setup_locals: &self.0,
                unresolved: SyntaxContext::empty().apply_mark(unresolved_mark),
                macro_name,
                errors,
            });
        });
    }
}

// Find setup-scoped `var` without entering another function or class
impl Visit for SetupLocalNames {
    fn visit_decl(&mut self, decl: &Decl) {
        if let Decl::Var(decl) = decl {
            self.visit_var_decl(decl);
        }
    }

    fn visit_var_decl(&mut self, decl: &VarDecl) {
        if decl.kind == VarDeclKind::Var && !decl.declare {
            self.collect_declarators(&decl.decls);
        }
    }

    fn visit_expr(&mut self, _: &Expr) {}
    fn visit_pat(&mut self, _: &Pat) {}
}

struct HoistedReferences<'a> {
    setup_locals: &'a FxHashSet<FervidAtom>,
    unresolved: SyntaxContext,
    macro_name: &'static str,
    errors: &'a mut Vec<TransformError>,
}

impl Visit for HoistedReferences<'_> {
    noop_visit_type!();
    visit_obj_and_computed!();

    fn visit_ident(&mut self, ident: &Ident) {
        if ident.ctxt == self.unresolved && self.setup_locals.contains(&ident.sym) {
            self.errors.push(
                ScriptError {
                    span: ident.span,
                    kind: ScriptErrorKind::HoistedMacroReferencesSetupLocal {
                        macro_name: self.macro_name,
                    },
                }
                .into(),
            );
        }
    }
}
