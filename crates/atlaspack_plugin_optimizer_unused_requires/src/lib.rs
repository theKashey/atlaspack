//! Removes `parcelRequire("id")` calls whose result is unused when the target module declares
//! `sideEffects: false`, then removes `parcelRegister("id", ...)` registrations of modules that are
//! no longer reachable.
//!
//! This is meant to run on packaged (and usually minified) scope-hoisted bundles. Packaging drops
//! unused exports and minification folds dead branches, both of which can leave behind requires
//! whose result nothing reads. Those requires keep their target modules, and everything they
//! require, registered in the bundle.
//!
//! The `parcelRequire` and `parcelRegister` helpers are recognised by their declarations in the
//! bundle prelude, so this also works after the minifier has renamed them:
//!
//! ```js
//! var parcelRequire = $parcel$global["parcelRequire94c2"];
//! var parcelRegister = parcelRequire.register;
//! ```
//!
//! Requires are removed only for module ids in `side_effect_free_module_ids`. Registrations are
//! removed only for module ids in `removable_module_ids`, which must exclude anything that can be
//! required from outside the bundle. Registration removal is skipped entirely if the helpers are
//! used in any way that could hide a require (aliasing, non-literal ids, ...).

use std::collections::{HashMap, HashSet};

use swc_core::atoms::Atom;
use swc_core::common::DUMMY_SP;
use swc_core::ecma::ast::*;
use swc_core::ecma::visit::{Visit, VisitMut, VisitMutWith, VisitWith};

#[derive(Default)]
pub struct UnusedRequiresOptimizer {
  side_effect_free_module_ids: HashSet<Atom>,
  removable_module_ids: HashSet<Atom>,
  removed_requires: usize,
  removed_modules: Vec<Atom>,
}

impl UnusedRequiresOptimizer {
  pub fn new(
    side_effect_free_module_ids: HashSet<Atom>,
    removable_module_ids: HashSet<Atom>,
  ) -> Self {
    Self {
      side_effect_free_module_ids,
      removable_module_ids,
      ..Default::default()
    }
  }

  /// Number of `parcelRequire` calls removed because their result was unused.
  pub fn removed_requires(&self) -> usize {
    self.removed_requires
  }

  /// Module ids whose registration was removed because they became unreachable.
  pub fn removed_modules(&self) -> &[Atom] {
    &self.removed_modules
  }
}

impl VisitMut for UnusedRequiresOptimizer {
  fn visit_mut_module(&mut self, module: &mut Module) {
    let Some(helpers) = Helpers::find(module) else {
      return;
    };

    let mut usage = UnusedRequireBindings::new(&helpers, &self.side_effect_free_module_ids);
    module.visit_with(&mut usage);

    let no_registrations = HashSet::new();
    let mut remover = Remover {
      helpers: &helpers,
      side_effect_free_module_ids: &self.side_effect_free_module_ids,
      unused_bindings: usage.unused(),
      dropped_registrations: &no_registrations,
      removed_requires: 0,
      removed_registrations: 0,
    };
    module.visit_mut_with(&mut remover);
    self.removed_requires = remover.removed_requires;

    let mut graph = ModuleGraph::new(&helpers);
    module.visit_with(&mut graph);
    let unreachable = graph.unreachable(&self.removable_module_ids);
    if unreachable.is_empty() {
      return;
    }

    let no_requires = HashSet::new();
    let mut remover = Remover {
      helpers: &helpers,
      side_effect_free_module_ids: &no_requires,
      unused_bindings: HashSet::new(),
      dropped_registrations: &unreachable,
      removed_requires: 0,
      removed_registrations: 0,
    };
    module.visit_mut_with(&mut remover);

    let mut removed_modules: Vec<Atom> = unreachable.into_iter().collect();
    removed_modules.sort();
    self.removed_modules = removed_modules;
  }
}

/// Scope-aware ids of the `parcelRequire` and `parcelRegister` bindings of the bundle prelude.
struct Helpers {
  require: HashSet<Id>,
  register: HashSet<Id>,
}

impl Helpers {
  fn find(module: &Module) -> Option<Self> {
    let mut finder = HelperFinder {
      helpers: Helpers {
        require: HashSet::new(),
        register: HashSet::new(),
      },
    };
    module.visit_with(&mut finder);
    if finder.helpers.require.is_empty() {
      return None;
    }
    // A second pass so that `.register` aliases are found regardless of declaration order.
    module.visit_with(&mut finder);
    Some(finder.helpers)
  }

  fn is_require(&self, ident: &Ident) -> bool {
    self.require.contains(&ident.to_id())
  }

  fn is_helper(&self, ident: &Ident) -> bool {
    let id = ident.to_id();
    self.require.contains(&id) || self.register.contains(&id)
  }

  /// `Some(Some(id))` for `parcelRequire("id")`, `Some(None)` for a require with any other
  /// arguments, `None` if this is not a require.
  fn require_target(&self, call: &CallExpr) -> Option<Option<Atom>> {
    let Callee::Expr(callee) = &call.callee else {
      return None;
    };
    let Expr::Ident(ident) = &**callee else {
      return None;
    };
    if !self.is_require(ident) {
      return None;
    }
    Some(single_string_arg(&call.args).cloned())
  }

  /// `Some((id, factory))` for `parcelRegister("id", function () {})` or
  /// `parcelRequire.register(...)`. The id is `None` if the arguments have any other shape.
  fn registration<'a>(&self, call: &'a CallExpr) -> Option<(Option<Atom>, Option<&'a Expr>)> {
    let Callee::Expr(callee) = &call.callee else {
      return None;
    };
    let is_registration = match &**callee {
      Expr::Ident(ident) => self.register.contains(&ident.to_id()),
      Expr::Member(member) => is_register_member(self, member),
      callee => register_alias_assignment(self, callee).is_some(),
    };
    if !is_registration {
      return None;
    }
    let shape = match call.args.as_slice() {
      [id, factory] if id.spread.is_none() && factory.spread.is_none() => {
        let id = match &*id.expr {
          Expr::Lit(Lit::Str(str)) => Some(str.value.clone()),
          _ => None,
        };
        let factory =
          matches!(&*factory.expr, Expr::Fn(_) | Expr::Arrow(_)).then_some(&*factory.expr);
        (id, factory)
      }
      _ => (None, None),
    };
    Some(shape)
  }
}

fn is_register_member(helpers: &Helpers, member: &MemberExpr) -> bool {
  matches!(
    (&*member.obj, &member.prop),
    (Expr::Ident(obj), MemberProp::Ident(prop)) if helpers.is_require(obj) && &*prop.sym == "register"
  )
}

fn single_string_arg(args: &[ExprOrSpread]) -> Option<&Atom> {
  match args {
    [arg] if arg.spread.is_none() => match &*arg.expr {
      Expr::Lit(Lit::Str(str)) => Some(&str.value),
      _ => None,
    },
    _ => None,
  }
}

struct HelperFinder {
  helpers: Helpers,
}

impl HelperFinder {
  fn add_binding(&mut self, binding: &Ident, value: &Expr) {
    let Expr::Member(member) = value else {
      return;
    };
    let is_global_require = match &member.prop {
      MemberProp::Ident(prop) => prop.sym.starts_with("parcelRequire"),
      MemberProp::Computed(computed) => matches!(
        &*computed.expr,
        Expr::Lit(Lit::Str(str)) if str.value.starts_with("parcelRequire")
      ),
      MemberProp::PrivateName(_) => false,
    };
    if is_global_require {
      self.helpers.require.insert(binding.to_id());
    } else if is_register_member(&self.helpers, member) {
      self.helpers.register.insert(binding.to_id());
    }
  }
}

impl Visit for HelperFinder {
  fn visit_var_declarator(&mut self, declarator: &VarDeclarator) {
    if let (Pat::Ident(binding), Some(init)) = (&declarator.name, &declarator.init) {
      self.add_binding(&binding.id, init);
    }
    declarator.visit_children_with(self);
  }

  // Minified preludes assign the helpers inside expressions, e.g.
  // `null == (r = globalThis.parcelRequire94c2) && ...` and `(n = r.register)("id", ...)`.
  fn visit_assign_expr(&mut self, assign: &AssignExpr) {
    if assign.op == AssignOp::Assign
      && let AssignTarget::Simple(SimpleAssignTarget::Ident(binding)) = &assign.left
    {
      self.add_binding(&binding.id, &assign.right);
    }
    assign.visit_children_with(self);
  }
}

/// `n = r.register` in `(n = r.register)("id", function () {})`.
fn register_alias_assignment<'a>(helpers: &Helpers, callee: &'a Expr) -> Option<&'a AssignExpr> {
  let Expr::Paren(paren) = callee else {
    return None;
  };
  let Expr::Assign(assign) = &*paren.expr else {
    return None;
  };
  let AssignTarget::Simple(SimpleAssignTarget::Ident(binding)) = &assign.left else {
    return None;
  };
  let Expr::Member(member) = &*assign.right else {
    return None;
  };
  (assign.op == AssignOp::Assign
    && helpers.register.contains(&binding.id.to_id())
    && is_register_member(helpers, member))
  .then_some(assign)
}

/// Finds `var x = parcelRequire("id")` declarators of side-effect free modules whose binding is
/// never referenced.
struct UnusedRequireBindings<'a> {
  helpers: &'a Helpers,
  side_effect_free_module_ids: &'a HashSet<Atom>,
  candidates: HashSet<Id>,
  occurrences: HashMap<Id, usize>,
}

impl<'a> UnusedRequireBindings<'a> {
  fn new(helpers: &'a Helpers, side_effect_free_module_ids: &'a HashSet<Atom>) -> Self {
    Self {
      helpers,
      side_effect_free_module_ids,
      candidates: HashSet::new(),
      occurrences: HashMap::new(),
    }
  }

  fn unused(self) -> HashSet<Id> {
    let occurrences = self.occurrences;
    self
      .candidates
      .into_iter()
      .filter(|id| occurrences.get(id) == Some(&1))
      .collect()
  }
}

impl Visit for UnusedRequireBindings<'_> {
  fn visit_var_declarator(&mut self, declarator: &VarDeclarator) {
    if let (Pat::Ident(binding), Some(init)) = (&declarator.name, &declarator.init)
      && let Expr::Call(call) = &**init
      && let Some(Some(target)) = self.helpers.require_target(call)
      && self.side_effect_free_module_ids.contains(&target)
    {
      self.candidates.insert(binding.id.to_id());
    }
    declarator.visit_children_with(self);
  }

  fn visit_ident(&mut self, ident: &Ident) {
    *self.occurrences.entry(ident.to_id()).or_default() += 1;
  }
}

/// Removes droppable requires and registrations wherever their value is discarded.
struct Remover<'a> {
  helpers: &'a Helpers,
  side_effect_free_module_ids: &'a HashSet<Atom>,
  unused_bindings: HashSet<Id>,
  dropped_registrations: &'a HashSet<Atom>,
  removed_requires: usize,
  removed_registrations: usize,
}

impl Remover<'_> {
  fn is_droppable_require(&self, call: &CallExpr) -> bool {
    matches!(
      self.helpers.require_target(call),
      Some(Some(target)) if self.side_effect_free_module_ids.contains(&target)
    )
  }

  fn is_dropped_registration(&self, call: &CallExpr) -> bool {
    matches!(
      self.helpers.registration(call),
      Some((Some(id), Some(_))) if self.dropped_registrations.contains(&id)
    )
  }

  /// Simplifies an expression whose value is discarded. Returns `None` if nothing is left.
  fn discard(&mut self, expr: Expr) -> Option<Box<Expr>> {
    match expr {
      Expr::Call(call) if self.is_droppable_require(&call) => {
        self.removed_requires += 1;
        None
      }
      Expr::Call(call) if self.is_dropped_registration(&call) => {
        self.removed_registrations += 1;
        // Later registrations call through the alias, so its assignment must stay.
        match &call.callee {
          Callee::Expr(callee) => register_alias_assignment(self.helpers, callee)
            .map(|assign| Box::new(Expr::Assign(assign.clone()))),
          _ => None,
        }
      }
      Expr::Paren(paren) => self.discard(*paren.expr).map(|expr| {
        Box::new(Expr::Paren(ParenExpr {
          span: paren.span,
          expr,
        }))
      }),
      Expr::Seq(seq) => {
        let mut exprs: Vec<Box<Expr>> = seq
          .exprs
          .into_iter()
          .filter_map(|expr| self.discard(*expr))
          .collect();
        match exprs.len() {
          0 => None,
          1 => exprs.pop(),
          _ => Some(Box::new(Expr::Seq(SeqExpr {
            span: seq.span,
            exprs,
          }))),
        }
      }
      Expr::Bin(bin) if matches!(bin.op, BinaryOp::LogicalAnd | BinaryOp::LogicalOr) => {
        let BinExpr {
          span,
          op,
          left,
          right,
        } = bin;
        match self.discard(*right) {
          None => Some(left),
          Some(right) => Some(Box::new(Expr::Bin(BinExpr {
            span,
            op,
            left,
            right,
          }))),
        }
      }
      Expr::Cond(cond) => {
        let CondExpr {
          span,
          test,
          cons,
          alt,
        } = cond;
        match (self.discard(*cons), self.discard(*alt)) {
          (None, None) => Some(test),
          (cons, alt) => Some(Box::new(Expr::Cond(CondExpr {
            span,
            test,
            cons: cons.unwrap_or_else(zero),
            alt: alt.unwrap_or_else(zero),
          }))),
        }
      }
      expr => Some(Box::new(expr)),
    }
  }
}

fn zero() -> Box<Expr> {
  Box::new(Expr::Lit(Lit::Num(Number {
    span: DUMMY_SP,
    value: 0.0,
    raw: None,
  })))
}

impl VisitMut for Remover<'_> {
  fn visit_mut_stmt(&mut self, stmt: &mut Stmt) {
    stmt.visit_mut_children_with(self);
    match stmt {
      Stmt::Expr(expr_stmt) => {
        let expr = std::mem::replace(&mut expr_stmt.expr, zero());
        match self.discard(*expr) {
          Some(expr) => expr_stmt.expr = expr,
          None => *stmt = Stmt::Empty(EmptyStmt { span: DUMMY_SP }),
        }
      }
      Stmt::Decl(Decl::Var(var)) if !self.unused_bindings.is_empty() => {
        let before = var.decls.len();
        var.decls.retain(|declarator| match &declarator.name {
          Pat::Ident(binding) => !self.unused_bindings.contains(&binding.id.to_id()),
          _ => true,
        });
        self.removed_requires += before - var.decls.len();
        if var.decls.is_empty() {
          *stmt = Stmt::Empty(EmptyStmt { span: DUMMY_SP });
        }
      }
      _ => {}
    }
  }

  fn visit_mut_seq_expr(&mut self, seq: &mut SeqExpr) {
    seq.visit_mut_children_with(self);
    let Some(last) = seq.exprs.pop() else {
      return;
    };
    let mut exprs: Vec<Box<Expr>> = std::mem::take(&mut seq.exprs)
      .into_iter()
      .filter_map(|expr| self.discard(*expr))
      .collect();
    exprs.push(last);
    seq.exprs = exprs;
  }

  fn visit_mut_expr(&mut self, expr: &mut Expr) {
    expr.visit_mut_children_with(self);
    match expr {
      Expr::Seq(seq) if seq.exprs.len() == 1 => {
        if let Some(only) = seq.exprs.pop() {
          *expr = *only;
        }
      }
      Expr::Paren(paren) if matches!(&*paren.expr, Expr::Lit(_) | Expr::Ident(_)) => {
        *expr = *std::mem::replace(&mut paren.expr, zero());
      }
      _ => {}
    }
  }

  fn visit_mut_stmts(&mut self, stmts: &mut Vec<Stmt>) {
    stmts.visit_mut_children_with(self);
    stmts.retain(|stmt| !matches!(stmt, Stmt::Empty(_)));
  }

  fn visit_mut_module_items(&mut self, items: &mut Vec<ModuleItem>) {
    items.visit_mut_children_with(self);
    items.retain(|item| !matches!(item, ModuleItem::Stmt(Stmt::Empty(_))));
  }
}

/// Module registrations and the requires made by each registered factory and by the rest of the
/// bundle.
struct ModuleGraph<'a> {
  helpers: &'a Helpers,
  owner: Option<Atom>,
  root_requires: HashSet<Atom>,
  factory_requires: HashMap<Atom, HashSet<Atom>>,
  /// Registered module id -> whether every registration can be removed.
  registrations: HashMap<Atom, bool>,
  helper_occurrences: usize,
  accounted_helper_occurrences: usize,
  bail: bool,
}

impl<'a> ModuleGraph<'a> {
  fn new(helpers: &'a Helpers) -> Self {
    Self {
      helpers,
      owner: None,
      root_requires: HashSet::new(),
      factory_requires: HashMap::new(),
      registrations: HashMap::new(),
      helper_occurrences: 0,
      accounted_helper_occurrences: 0,
      bail: false,
    }
  }

  fn unreachable(&self, removable_module_ids: &HashSet<Atom>) -> HashSet<Atom> {
    if self.bail || self.helper_occurrences != self.accounted_helper_occurrences {
      return HashSet::new();
    }

    let mut reachable: HashSet<Atom> = HashSet::new();
    let mut queue: Vec<Atom> = self.root_requires.iter().cloned().collect();
    queue.extend(
      self
        .registrations
        .iter()
        .filter(|(id, removable)| !**removable || !removable_module_ids.contains(*id))
        .map(|(id, _)| id.clone()),
    );
    while let Some(id) = queue.pop() {
      if !reachable.insert(id.clone()) {
        continue;
      }
      if let Some(requires) = self.factory_requires.get(&id) {
        queue.extend(
          requires
            .iter()
            .filter(|id| !reachable.contains(*id))
            .cloned(),
        );
      }
    }

    self
      .registrations
      .keys()
      .filter(|id| !reachable.contains(*id))
      .cloned()
      .collect()
  }

  /// Visits an expression whose value is discarded, where registrations can be removed.
  fn visit_discarded(&mut self, expr: &Expr) {
    match expr {
      Expr::Paren(paren) => self.visit_discarded(&paren.expr),
      Expr::Seq(seq) => {
        for expr in &seq.exprs {
          self.visit_discarded(expr);
        }
      }
      Expr::Call(call) if self.helpers.registration(call).is_some() => {
        self.visit_registration(call, true);
      }
      expr => expr.visit_with(self),
    }
  }

  fn visit_registration(&mut self, call: &CallExpr, discarded: bool) {
    let Some((Some(id), Some(factory))) = self.helpers.registration(call) else {
      self.bail = true;
      return;
    };
    let removable = discarded && self.owner.is_none();
    self
      .registrations
      .entry(id.clone())
      .and_modify(|all_removable| *all_removable &= removable)
      .or_insert(removable);

    let parent = self.owner.replace(id);
    factory.visit_with(self);
    self.owner = parent;
  }

  fn add_require(&mut self, target: Atom) {
    match &self.owner {
      Some(owner) => {
        self
          .factory_requires
          .entry(owner.clone())
          .or_default()
          .insert(target);
      }
      None => {
        self.root_requires.insert(target);
      }
    }
  }

  fn account_if_helper(&mut self, expr: &Expr) {
    if let Expr::Ident(ident) = expr
      && self.helpers.is_helper(ident)
    {
      self.accounted_helper_occurrences += 1;
    }
  }
}

impl Visit for ModuleGraph<'_> {
  fn visit_expr_stmt(&mut self, expr_stmt: &ExprStmt) {
    self.visit_discarded(&expr_stmt.expr);
  }

  fn visit_seq_expr(&mut self, seq: &SeqExpr) {
    let Some((last, rest)) = seq.exprs.split_last() else {
      return;
    };
    for expr in rest {
      self.visit_discarded(expr);
    }
    last.visit_with(self);
  }

  fn visit_call_expr(&mut self, call: &CallExpr) {
    if self.helpers.registration(call).is_some() {
      self.visit_registration(call, false);
      return;
    }
    match self.helpers.require_target(call) {
      Some(Some(target)) => self.add_require(target),
      Some(None) => self.bail = true,
      None => call.visit_children_with(self),
    }
  }

  fn visit_member_expr(&mut self, member: &MemberExpr) {
    if let Expr::Ident(obj) = &*member.obj
      && self.helpers.is_require(obj)
    {
      self.accounted_helper_occurrences += 1;
    }
    member.visit_children_with(self);
  }

  fn visit_expr(&mut self, expr: &Expr) {
    match expr {
      Expr::Bin(bin)
        if matches!(
          bin.op,
          BinaryOp::EqEq | BinaryOp::NotEq | BinaryOp::EqEqEq | BinaryOp::NotEqEq
        ) =>
      {
        self.account_if_helper(&bin.left);
        self.account_if_helper(&bin.right);
      }
      Expr::Assign(assign) => {
        if let AssignTarget::Simple(SimpleAssignTarget::Ident(binding)) = &assign.left
          && self.helpers.is_helper(&binding.id)
        {
          self.accounted_helper_occurrences += 1;
        }
        if let AssignTarget::Simple(SimpleAssignTarget::Member(_)) = &assign.left
          && let Expr::Ident(ident) = &*assign.right
          && self.helpers.is_require(ident)
        {
          self.accounted_helper_occurrences += 1;
        }
      }
      _ => {}
    }
    expr.visit_children_with(self);
  }

  fn visit_var_declarator(&mut self, declarator: &VarDeclarator) {
    if let Pat::Ident(binding) = &declarator.name
      && self.helpers.is_helper(&binding.id)
    {
      self.accounted_helper_occurrences += 1;
    }
    declarator.visit_children_with(self);
  }

  fn visit_ident(&mut self, ident: &Ident) {
    if self.helpers.is_helper(ident) {
      self.helper_occurrences += 1;
    }
  }
}

#[cfg(test)]
mod tests {
  use atlaspack_swc_runner::test_utils::{RunVisitResult, run_test_visit};
  use indoc::indoc;
  use pretty_assertions::assert_eq;

  use super::*;

  const PRELUDE: &str = indoc! {r#"
    var $parcel$global = globalThis;
    var $parcel$inits = {};
    var parcelRequire = $parcel$global["parcelRequire94c2"];
    if (parcelRequire == null) {
        parcelRequire = function(id) {
            return $parcel$inits[id]();
        };
        parcelRequire.register = function register(id, init) {
            $parcel$inits[id] = init;
        };
        $parcel$global["parcelRequire94c2"] = parcelRequire;
    }
    var parcelRegister = parcelRequire.register;
  "#};

  struct Output {
    code: String,
    removed_requires: usize,
    removed_modules: Vec<String>,
  }

  fn optimize(code: &str, side_effect_free: &[&str], removable: &[&str]) -> Output {
    let RunVisitResult {
      output_code,
      visitor,
      ..
    } = run_test_visit(code, |_| {
      UnusedRequiresOptimizer::new(
        side_effect_free.iter().map(|id| Atom::from(*id)).collect(),
        removable.iter().map(|id| Atom::from(*id)).collect(),
      )
    });

    Output {
      code: output_code,
      removed_requires: visitor.removed_requires(),
      removed_modules: visitor
        .removed_modules()
        .iter()
        .map(|id| id.to_string())
        .collect(),
    }
  }

  fn with_prelude(code: &str) -> String {
    format!("{PRELUDE}{code}")
  }

  #[test]
  fn removes_unused_requires_and_unreachable_modules() {
    let output = optimize(
      &with_prelude(indoc! {r#"
        parcelRegister("pure", function(module, exports) {
            parcelRequire("effect");
            exports.x = 1;
        });
        parcelRegister("effect", function(module, exports) {
            console.log("effect");
        });
        parcelRegister("used", function(module, exports) {
            exports.y = 2;
        });
        parcelRegister("entry", function(module, exports) {
            parcelRequire("pure");
            var used = parcelRequire("used");
            console.log(used.y);
        });
        parcelRequire("entry");
      "#}),
      &["pure", "used"],
      &["pure", "effect", "used"],
    );

    assert_eq!(
      output.code,
      with_prelude(indoc! {r#"
        parcelRegister("used", function(module, exports) {
            exports.y = 2;
        });
        parcelRegister("entry", function(module, exports) {
            var used = parcelRequire("used");
            console.log(used.y);
        });
        parcelRequire("entry");
      "#})
    );
    assert_eq!(output.removed_requires, 1);
    assert_eq!(output.removed_modules, vec!["effect", "pure"]);
  }

  #[test]
  fn keeps_unused_requires_of_modules_with_side_effects() {
    let code = with_prelude(indoc! {r#"
      parcelRegister("effect", function(module, exports) {
          console.log("effect");
      });
      parcelRegister("entry", function(module, exports) {
          parcelRequire("effect");
          var unused = parcelRequire("effect");
      });
      parcelRequire("entry");
    "#});

    let output = optimize(&code, &[], &["effect"]);

    assert_eq!(output.code, code);
    assert_eq!(output.removed_requires, 0);
    assert_eq!(output.removed_modules, Vec::<String>::new());
  }

  #[test]
  fn removes_unused_require_declarators() {
    let output = optimize(
      &with_prelude(indoc! {r#"
        parcelRegister("a", function(module, exports) {});
        parcelRegister("b", function(module, exports) {});
        parcelRegister("entry", function(module, exports) {
            var a = parcelRequire("a"), b = parcelRequire("b");
            exports.b = b;
        });
        parcelRequire("entry");
      "#}),
      &["a", "b"],
      &["a", "b"],
    );

    assert_eq!(
      output.code,
      with_prelude(indoc! {r#"
        parcelRegister("b", function(module, exports) {});
        parcelRegister("entry", function(module, exports) {
            var b = parcelRequire("b");
            exports.b = b;
        });
        parcelRequire("entry");
      "#})
    );
    assert_eq!(output.removed_requires, 1);
    assert_eq!(output.removed_modules, vec!["a"]);
  }

  #[test]
  fn removes_requires_in_discarded_positions() {
    let output = optimize(
      &with_prelude(indoc! {r#"
        parcelRegister("entry", function(module, exports) {
            x && parcelRequire("a");
            x ? parcelRequire("a") : parcelRequire("b");
            y ? parcelRequire("a") : f();
            exports.z = (parcelRequire("a"), parcelRequire("b"), 1);
            exports.w = parcelRequire("a");
            if (x) parcelRequire("b");
        });
        parcelRequire("entry");
      "#}),
      &["a", "b"],
      &[],
    );

    assert_eq!(
      output.code,
      with_prelude(indoc! {r#"
        parcelRegister("entry", function(module, exports) {
            x;
            x;
            y ? 0 : f();
            exports.z = 1;
            exports.w = parcelRequire("a");
            if (x) ;
        });
        parcelRequire("entry");
      "#})
    );
    assert_eq!(output.removed_requires, 7);
  }

  #[test]
  fn works_on_minified_bundles() {
    let output = optimize(
      indoc! {r#"
        !function(){var e=globalThis,r=e.parcelRequire94c2,n=r.register;n("a",function(e,t){r("c")}),n("b",function(e,t){t.x=1}),n("c",function(e,t){}),n("entry",function(e,t){r("a"),t.x=r("b").x}),r("entry")}();
      "#},
      &["a", "b", "c"],
      &["a", "b", "c"],
    );

    assert_eq!(
      output.code,
      indoc! {r#"
        !function() {
            var e = globalThis, r = e.parcelRequire94c2, n = r.register;
            n("b", function(e, t) {
                t.x = 1;
            }), n("entry", function(e, t) {
                t.x = r("b").x;
            }), r("entry");
        }();
      "#}
    );
    assert_eq!(output.removed_requires, 2);
    assert_eq!(output.removed_modules, vec!["a", "c"]);
  }

  #[test]
  fn works_on_minified_preludes_that_assign_helpers_in_expressions() {
    let output = optimize(
      indoc! {r#"
        var e,r,t,o,u;r={},t={},null==(o=(e=globalThis).parcelRequire94c2)&&((o=function(e){if(e in r)return r[e].exports;var o=t[e];delete t[e];var u={id:e,exports:{}};return r[e]=u,o.call(u.exports,u,u.exports),u.exports}).register=function(e,r){t[e]=r},e.parcelRequire94c2=o),(u=o.register)("a",function(e,r){e.exports=1}),u("b",function(e,r){o("a"),o("c"),e.exports=2}),u("c",function(e,r){e.exports=3}),output(o("b"));
      "#},
      &["a", "c"],
      &["a", "c"],
    );

    assert_eq!(
      output.code,
      indoc! {r#"
        var e, r, t, o, u;
        r = {}, t = {}, null == (o = (e = globalThis).parcelRequire94c2) && ((o = function(e) {
            if (e in r) return r[e].exports;
            var o = t[e];
            delete t[e];
            var u = {
                id: e,
                exports: {}
            };
            return r[e] = u, o.call(u.exports, u, u.exports), u.exports;
        }).register = function(e, r) {
            t[e] = r;
        }, e.parcelRequire94c2 = o), u = o.register, u("b", function(e, r) {
            e.exports = 2;
        }), output(o("b"));
      "#}
    );
    assert_eq!(output.removed_requires, 2);
    assert_eq!(output.removed_modules, vec!["a", "c"]);
  }

  #[test]
  fn keeps_registrations_that_are_not_removable() {
    let output = optimize(
      &with_prelude(indoc! {r#"
        parcelRegister("shared", function(module, exports) {
            parcelRequire("dep");
        });
        parcelRegister("dep", function(module, exports) {});
        parcelRegister("unused", function(module, exports) {});
      "#}),
      &[],
      &["dep", "unused"],
    );

    assert_eq!(
      output.code,
      with_prelude(indoc! {r#"
        parcelRegister("shared", function(module, exports) {
            parcelRequire("dep");
        });
        parcelRegister("dep", function(module, exports) {});
      "#})
    );
    assert_eq!(output.removed_modules, vec!["unused"]);
  }

  #[test]
  fn keeps_registrations_when_requires_cannot_be_tracked() {
    for unknown_use in [
      "parcelRequire(name);",
      "var req = parcelRequire;",
      "f(parcelRegister);",
      "parcelRegister(name, function() {});",
    ] {
      let code = with_prelude(&format!(
        indoc! {r#"
          parcelRegister("pure", function(module, exports) {{}});
          parcelRegister("entry", function(module, exports) {{
              parcelRequire("pure");
          }});
          {}
        "#},
        unknown_use
      ));

      let output = optimize(&code, &["pure"], &["pure", "entry"]);

      assert_eq!(output.removed_requires, 1, "{unknown_use}");
      assert_eq!(
        output.removed_modules,
        Vec::<String>::new(),
        "{unknown_use}"
      );
    }
  }

  #[test]
  fn does_nothing_without_a_prelude() {
    let code = indoc! {r#"
      parcelRequire("a");
      parcelRegister("a", function(module, exports) {});
    "#};

    let output = optimize(code, &["a"], &["a"]);

    assert_eq!(output.code, code);
    assert_eq!(output.removed_requires, 0);
  }
}
