use fervid_core::{IntoIdent, VueImports, fervid_atom};
use swc_core::{
    common::{DUMMY_SP, Span, util::take::Take},
    ecma::{
        ast::{
            ArrayPat, ArrowExpr, ArrowFunctionBody, AssignExpr, AssignOp, AwaitExpr, CallExpr,
            Callee, Constructor, Decl, Expr, ExprOrSpread, ExprStmt, Function, Ident, Lit,
            ParenExpr, Pat, SeqExpr, StaticBlock, Stmt, VarDecl, VarDeclKind, VarDeclarator,
        },
        visit::{VisitMut, VisitMutWith},
    },
};

/// Transforms awaits and returns whether `setup` must be async
pub(super) fn transform_setup_awaits(stmts: &mut Vec<Stmt>) -> bool {
    let mut transform = AwaitTransform {
        temp: fervid_atom!("__temp").into_ident(),
        restore: fervid_atom!("__restore").into_ident(),
        found: false,
    };
    stmts.visit_mut_with(&mut transform);
    if !transform.found {
        return false;
    }

    let decls = [transform.temp, transform.restore]
        .into_iter()
        .map(|ident| VarDeclarator {
            span: DUMMY_SP,
            name: Pat::Ident(ident.into()),
            init: None,
            definite: false,
        })
        .collect();
    // Keep directive prologues at the start of the function
    let insert_at = stmts
        .iter()
        .take_while(
            |stmt| matches!(stmt, Stmt::Expr(stmt) if matches!(*stmt.expr, Expr::Lit(Lit::Str(_)))),
        )
        .count();
    stmts.insert(
        insert_at,
        Stmt::Decl(Decl::Var(Box::new(VarDecl {
            kind: VarDeclKind::Let,
            decls,
            ..Default::default()
        }))),
    );

    true
}

// TODO: Use the single-pass script collector to avoid collisions with user names
struct AwaitTransform {
    temp: Ident,
    restore: Ident,
    found: bool,
}

impl AwaitTransform {
    fn rewrite(&mut self, await_expr: &mut AwaitExpr, value_used: bool) -> Expr {
        let span = await_expr.span;
        let mut operand = await_expr.arg.take();
        // `await foo(await bar())` needs an async callback for the outer await
        self.found = false;
        operand.visit_mut_with(self);
        let callback_is_async = self.found;
        self.found = true;

        let temp = &self.temp;
        let restore = &self.restore;

        // [__temp, __restore] = _withAsyncContext(() => expr)
        let capture = Expr::Assign(AssignExpr {
            span,
            op: AssignOp::Assign,
            left: ArrayPat {
                span,
                elems: vec![
                    Some(Pat::Ident(temp.clone().into())),
                    Some(Pat::Ident(restore.clone().into())),
                ],
                optional: false,
                type_ann: None,
            }
            .into(),
            right: Box::new(call(
                VueImports::WithAsyncContext.as_atom().into_ident(),
                vec![ExprOrSpread {
                    spread: None,
                    expr: Box::new(Expr::Arrow(ArrowExpr {
                        span,
                        body: Box::new(ArrowFunctionBody::Expr(operand)),
                        is_async: callback_is_async,
                        ..Default::default()
                    })),
                }],
                span,
            )),
        });

        // `await __temp` for a statement,
        // `__temp = await __temp` when the result is used
        let awaited = Expr::Await(AwaitExpr {
            span,
            arg: Box::new(Expr::Ident(temp.clone())),
        });
        let awaited = if value_used {
            Expr::Assign(AssignExpr {
                span,
                op: AssignOp::Assign,
                left: temp.clone().into(),
                right: Box::new(awaited),
            })
        } else {
            awaited
        };

        // ([temp, restore] = helper(() => operand), temp = await temp, restore(), temp)
        let mut exprs = Vec::with_capacity(if value_used { 4 } else { 3 });
        exprs.push(Box::new(capture));
        exprs.push(Box::new(awaited));
        exprs.push(Box::new(call(restore.clone(), Vec::new(), span)));
        if value_used {
            exprs.push(Box::new(Expr::Ident(temp.clone())));
        }
        Expr::Paren(ParenExpr {
            span,
            expr: Box::new(Expr::Seq(SeqExpr { span, exprs })),
        })
    }
}

impl VisitMut for AwaitTransform {
    fn visit_mut_expr_stmt(&mut self, stmt: &mut ExprStmt) {
        if let Expr::Await(await_expr) = stmt.expr.as_mut() {
            *stmt.expr = self.rewrite(await_expr, false);
        } else {
            stmt.expr.visit_mut_with(self);
        }
    }

    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        if let Expr::Await(await_expr) = expr {
            *expr = self.rewrite(await_expr, true);
        } else {
            expr.visit_mut_children_with(self);
        }
    }

    fn visit_mut_function(&mut self, function: &mut Function) {
        function.decorators.visit_mut_with(self);
    }

    fn visit_mut_arrow_expr(&mut self, _: &mut ArrowExpr) {}

    fn visit_mut_constructor(&mut self, _: &mut Constructor) {}

    fn visit_mut_static_block(&mut self, _: &mut StaticBlock) {}
}

fn call(callee: Ident, args: Vec<ExprOrSpread>, span: Span) -> Expr {
    Expr::Call(CallExpr {
        span,
        callee: Callee::Expr(Box::new(Expr::Ident(callee))),
        args,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    //! https://github.com/vuejs/core/blob/46c2b63981b8321be2d8bb1892b74d7e50bdd668/packages/compiler-sfc/__tests__/compileScript.spec.ts#L748-L860
    use crate::test_utils::parser::parse_typescript_module;
    use swc_core::ecma::ast::ModuleItem;

    use super::*;

    macro_rules! assert_await_detection {
        ($code: literal) => {
            assert_await_detection_fn($code, true);
        };
        ($code: literal, false) => {
            assert_await_detection_fn($code, false);
        };
    }

    #[test]
    fn expression_statement() {
        assert_await_detection!("await foo");
    }

    #[test]
    fn variable() {
        assert_await_detection!("const a = 1 + (await foo)");
    }

    #[test]
    fn ref_() {
        assert_await_detection!("let a = ref(1 + (await foo))");
    }

    #[test]
    fn nested_await() {
        assert_await_detection!("await (await foo)");
        assert_await_detection!("await ((await foo))");
        assert_await_detection!("await (await (await foo))");
    }

    #[test]
    fn nested_leading_await_in_expression_statement() {
        assert_await_detection!("foo()\nawait 1 + await 2");
    }

    #[test]
    fn single_line_conditions() {
        assert_await_detection!("if (false) await foo()");
    }

    #[test]
    fn nested_statements() {
        assert_await_detection!("if (ok) { await foo } else { await bar }");
    }

    #[test]
    fn multiple_if_nested_statements() {
        assert_await_detection!(
            "if (ok) {
          let a = 'foo'
          await 0 + await 1
          await 2
        } else if (a) {
          await 10
          if (b) {
            await 0 + await 1
          } else {
            let a = 'foo'
            await 2
          }
          if (b) {
            await 3
            await 4
          }
        } else {
          await 5
        }"
        );
    }

    #[test]
    fn multiple_if_while_nested_statements() {
        assert_await_detection!(
            "if (ok) {
          while (d) {
            await 5
          }
          while (d) {
            await 5
            await 6
            if (c) {
              let f = 10
              10 + await 7
            } else {
              await 8
              await 9
            }
          }
        }"
        );
    }

    #[test]
    fn multiple_if_for_nested_statements() {
        assert_await_detection!(
            "if (ok) {
          for (let a of [1,2,3]) {
            await a
          }
          for (let a of [1,2,3]) {
            await a
            await a
          }
        }"
        );
    }

    #[test]
    fn should_ignore_await_inside_functions() {
        // function declaration
        assert_await_detection!("async function foo() { await bar }", false);
        // function expression
        assert_await_detection!("const foo = async () => { await bar }", false);
        // object method
        assert_await_detection!("const obj = { async method() { await bar }}", false);
        // class method
        assert_await_detection!(
            "const cls = class Foo { async method() { await bar }}",
            false
        );
    }

    fn assert_await_detection_fn(input: &str, should_async: bool) {
        let code = parse_typescript_module(input, 0, Default::default())
            .expect("Should be parseable")
            .0;

        let mut stmts = code.body.into_iter().filter_map(ModuleItem::stmt).collect();
        assert_eq!(should_async, transform_setup_awaits(&mut stmts));
    }
}
