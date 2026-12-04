use std::collections::HashMap;

use swc_core::ecma::ast::*;
use swc_core::ecma::visit::{VisitMut, VisitMutWith};

/// Inlines calls to module-level `const` functions that take no arguments and only return a
/// literal.
///
/// Static pre-evaluation can reduce helpers such as
/// `const canUseDOM = () => typeof document !== 'undefined'` to `() => false`. Inlining the calls
/// lets the following simplification, dead branch and unused binding passes remove the code (and
/// the dependencies) behind them.
///
/// # Example
///
/// Input:
/// ```js
/// const canUseDOM = () => false;
/// if (canUseDOM()) {
///   render();
/// }
/// ```
///
/// Output:
/// ```js
/// const canUseDOM = () => false;
/// if (false) {
///   render();
/// }
/// ```
#[derive(Default)]
pub struct ConstantCallInliner {
  constants: HashMap<Id, Lit>,
}

impl ConstantCallInliner {
  pub fn new() -> Self {
    Self::default()
  }

  fn collect(&mut self, var: &VarDecl) {
    if var.kind != VarDeclKind::Const {
      return;
    }
    for declarator in &var.decls {
      if let (Pat::Ident(binding), Some(init)) = (&declarator.name, &declarator.init)
        && let Some(lit) = constant_return(init)
      {
        self.constants.insert(binding.id.to_id(), lit.clone());
      }
    }
  }
}

fn constant_return(expr: &Expr) -> Option<&Lit> {
  let returned = match expr {
    Expr::Arrow(arrow) if arrow.params.is_empty() && !arrow.is_async && !arrow.is_generator => {
      match &*arrow.body {
        BlockStmtOrExpr::Expr(expr) => &**expr,
        BlockStmtOrExpr::BlockStmt(block) => single_return(block)?,
      }
    }
    Expr::Fn(fn_expr)
      if fn_expr.function.params.is_empty()
        && !fn_expr.function.is_async
        && !fn_expr.function.is_generator =>
    {
      single_return(fn_expr.function.body.as_ref()?)?
    }
    _ => return None,
  };
  match returned {
    Expr::Lit(lit @ (Lit::Bool(_) | Lit::Null(_) | Lit::Num(_) | Lit::Str(_))) => Some(lit),
    _ => None,
  }
}

fn single_return(block: &BlockStmt) -> Option<&Expr> {
  match block.stmts.as_slice() {
    [Stmt::Return(ReturnStmt { arg: Some(arg), .. })] => Some(arg),
    _ => None,
  }
}

impl VisitMut for ConstantCallInliner {
  fn visit_mut_module(&mut self, module: &mut Module) {
    for item in &module.body {
      match item {
        ModuleItem::Stmt(Stmt::Decl(Decl::Var(var))) => self.collect(var),
        ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(ExportDecl {
          decl: Decl::Var(var),
          ..
        })) => self.collect(var),
        _ => {}
      }
    }
    if !self.constants.is_empty() {
      module.visit_mut_children_with(self);
    }
  }

  fn visit_mut_expr(&mut self, expr: &mut Expr) {
    expr.visit_mut_children_with(self);
    if let Expr::Call(call) = expr
      && call.args.is_empty()
      && let Callee::Expr(callee) = &call.callee
      && let Expr::Ident(ident) = &**callee
      && let Some(lit) = self.constants.get(&ident.to_id())
    {
      *expr = Expr::Lit(lit.clone());
    }
  }
}

#[cfg(test)]
mod tests {
  use atlaspack_swc_runner::test_utils::{RunVisitResult, run_test_visit};
  use indoc::indoc;
  use pretty_assertions::assert_eq;

  use super::*;

  #[test]
  fn test_inlines_constant_calls() {
    let RunVisitResult { output_code, .. } = run_test_visit(
      indoc! {r#"
        const canUseDOM = () => false;
        export const mode = function() {
          return "server";
        };
        const zero = () => {
          return 0;
        };
        function render() {
          if (canUseDOM()) {
            return mount(mode(), zero());
          }
          return null;
        }
      "#},
      |_| ConstantCallInliner::new(),
    );

    assert_eq!(
      output_code,
      indoc! {r#"
        const canUseDOM = ()=>false;
        export const mode = function() {
            return "server";
        };
        const zero = ()=>{
            return 0;
        };
        function render() {
            if (false) {
                return mount("server", 0);
            }
            return null;
        }
      "#}
    );
  }

  #[test]
  fn test_keeps_calls_that_are_not_constant() {
    let code = indoc! {r#"
      let reassignable = ()=>false;
      const withParam = (a)=>false;
      const withArgs = ()=>false;
      const computed = ()=>check();
      const asyncFn = async ()=>false;
      function declared() {
          return false;
      }
      function nested() {
          const local = ()=>false;
          return local();
      }
      reassignable();
      withParam();
      withArgs(1);
      computed();
      asyncFn();
      declared();
    "#};

    let RunVisitResult { output_code, .. } = run_test_visit(code, |_| ConstantCallInliner::new());

    assert_eq!(output_code, code);
  }
}
