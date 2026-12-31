use std::cell::{Cell, RefCell};

use bumpalo::Bump;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    attrs::{Attr, Attrs},
    bind::{Binder, Globals},
    builtins,
    error::{Context as _, Error, Kind, Result},
    instantiate::Derivations,
    ir::{AttrName, AttrsExpr, Expr, Scope, Select},
    pos::{Pos, Sources},
    store::Store,
    symbol::{Symbol, Symbols, WellKnown},
    syntax::ast::BinaryOp,
    value::{Closure, Context, Env, List, PendingCall, Slot, State, Str, Text, Thunk, Value},
};

mod call;
mod coerce;
mod compare;
mod files;
mod ops;

pub use coerce::{Coerce, Contexts};
pub use compare::as_float;

const MAX_DEPTH: usize = 400_000;

pub struct Question<'q> {
    pub expr: &'q str,
    pub pinned: bool,
}

pub type AskNix = dyn Fn(Question<'_>) -> Result<String, String>;
pub type Created = dyn Fn(&str, &[u8]);

pub struct Settings {
    pub system: String,
    pub pure: bool,
    pub pipe_operators: bool,
    pub home: Option<Vec<u8>>,
    pub search_path: Vec<(Vec<u8>, Vec<u8>)>,
    pub log: Box<dyn Fn(&str)>,
    pub ask_nix: Box<AskNix>,
    pub created: Box<Created>,
}

pub struct Eval<'a> {
    pub arena: &'a Bump,
    pub symbols: Symbols<'a>,
    pub known: WellKnown,
    pub sources: Sources<'a>,
    pub settings: Settings,
    pub store: Store<'a>,
    pub derivations: Derivations<'a>,
    pub(crate) regexes: builtins::regex::Patterns<'a>,
    globals: Globals<'a>,
    files: RefCell<FxHashMap<Vec<u8>, Slot<'a>>>,
    depth: Cell<usize>,
    calls: Cell<usize>,
}

impl<'a> Eval<'a> {
    pub fn new(arena: &'a Bump, settings: Settings, store: Store<'a>) -> Result<Self> {
        let symbols = Symbols::new(arena);
        let known = WellKnown::new(&symbols);
        let mut eval = Self {
            arena,
            symbols,
            known,
            sources: Sources::default(),
            settings,
            store,
            derivations: Derivations::default(),
            regexes: builtins::regex::Patterns::default(),
            globals: Globals::default(),
            files: RefCell::default(),
            depth: Cell::new(0),
            calls: Cell::new(0),
        };
        eval.globals = builtins::globals(&eval, None);
        let derivation = eval.eval_text(include_bytes!("derivation.nix"), b"/")?;
        eval.globals = builtins::globals(&eval, Some(derivation));
        Ok(eval)
    }

    pub fn alloc_str(&self, text: &[u8]) -> Value<'a> {
        self.alloc_str_with(text, &[])
    }

    pub fn alloc_str_with(&self, text: &[u8], context: &'a [Context<'a>]) -> Value<'a> {
        self.wrap_str(self.arena.alloc_slice_copy(text), context)
    }

    pub fn wrap_str(&self, text: &'a [u8], context: &'a [Context<'a>]) -> Value<'a> {
        Value::Str(self.arena.alloc(Str { text, context }))
    }

    pub fn alloc_path(&self, path: &[u8]) -> Value<'a> {
        Value::Path(self.arena.alloc(Text(self.arena.alloc_slice_copy(path))))
    }

    pub fn alloc_list(&self, items: impl IntoIterator<Item = Slot<'a>>) -> Value<'a> {
        let items: Vec<_> = items.into_iter().collect();
        Value::List(self.arena.alloc(List(self.arena.alloc_slice_copy(&items))))
    }

    pub fn alloc_attrs(&self, attrs: Vec<Attr<'a>>) -> Value<'a> {
        Value::Attrs(Attrs::new(self.arena, attrs))
    }

    pub fn attrs_of(&self, attrs: impl IntoIterator<Item = (Symbol, Slot<'a>)>) -> Value<'a> {
        self.alloc_attrs(
            attrs
                .into_iter()
                .map(|(name, value)| Attr {
                    name,
                    pos: Pos::NONE,
                    value,
                })
                .collect(),
        )
    }

    pub fn defer(&self, fun: Slot<'a>, args: &[Slot<'a>]) -> Slot<'a> {
        let args = self.arena.alloc_slice_copy(args);
        let call = self.arena.alloc(PendingCall { fun, args });
        self.lazy(State::Call(call))
    }

    pub fn lazy(&self, state: State<'a>) -> Slot<'a> {
        Slot::Lazy(self.arena.alloc(Thunk::new(state)))
    }

    pub fn all(&self, attrs: &Attrs<'a>) -> &'a [Attr<'a>] {
        attrs.all(self.arena)
    }

    pub fn sorted(&self, attrs: &Attrs<'a>) -> Vec<&'a Attr<'a>> {
        let mut sorted: Vec<_> = self.all(attrs).iter().collect();
        sorted.sort_by_cached_key(|attr| self.symbols.name(attr.name));
        sorted
    }

    fn enter(&self, pos: Pos) -> Result<Depth<'_>> {
        let depth = self.depth.get() + 1;
        if depth > MAX_DEPTH {
            return Err(Error::eval(
                pos,
                "stack overflow; evaluation is nested too deeply",
            ));
        }
        self.depth.set(depth);
        Ok(Depth(&self.depth))
    }

    pub fn force(&self, slot: Slot<'a>) -> Result<Value<'a>> {
        self.force_at(slot, Pos::NONE)
    }

    pub fn force_at(&self, slot: Slot<'a>, pos: Pos) -> Result<Value<'a>> {
        let thunk = match slot {
            Slot::Ready(value) => return Ok(value),
            Slot::Lazy(thunk) => thunk,
        };
        let state = thunk.get();
        let value = match state {
            State::Done(value) => return Ok(value),
            State::Busy => return Err(Error::eval(pos, "infinite recursion encountered")),
            State::Expr(expr, env) => {
                let _depth = self.enter(pos)?;
                thunk.set(State::Busy);
                self.eval(expr, env)
            }
            State::Call(call) => {
                let _depth = self.enter(pos)?;
                thunk.set(State::Busy);
                self.force(call.fun)
                    .and_then(|fun| self.call(fun, call.args, pos))
            }
            State::Map(fun, item) => {
                let _depth = self.enter(pos)?;
                thunk.set(State::Busy);
                self.force(*fun)
                    .and_then(|fun| self.call(fun, &[*item], pos))
            }
            State::MapAttr(fun, attr) => {
                let _depth = self.enter(pos)?;
                thunk.set(State::Busy);
                let name = self.wrap_str(self.symbols.name(attr.name), &[]);
                self.force(*fun)
                    .and_then(|fun| self.call(fun, &[name.into(), attr.value], pos))
            }
        };
        match value {
            Ok(value) => {
                thunk.set(State::Done(value));
                Ok(value)
            }
            Err(error) => {
                thunk.set(state);
                Err(error)
            }
        }
    }

    pub fn force_deep(&self, slot: Slot<'a>, pos: Pos) -> Result<()> {
        let mut seen = FxHashSet::default();
        let mut pending = vec![slot];
        while let Some(slot) = pending.pop() {
            let value = self.force_at(slot, pos)?;
            if let Value::Attrs(attrs) = value {
                if seen.insert(std::ptr::from_ref(attrs).cast::<()>()) {
                    pending.extend(self.all(attrs).iter().rev().map(|attr| attr.value));
                }
            } else if let Value::List(list) = value
                && seen.insert(std::ptr::from_ref(list).cast::<()>())
            {
                pending.extend(list.0.iter().rev());
            }
        }
        Ok(())
    }

    pub fn log(&self, line: &str) {
        (self.settings.log)(line);
    }

    pub fn delay(&self, expr: &'a Expr<'a>, env: &'a Env<'a>) -> Slot<'a> {
        if let Some(slot) = self.immediate(expr, env) {
            return slot;
        }
        self.thunk(expr, env)
    }

    fn thunk(&self, expr: &'a Expr<'a>, env: &'a Env<'a>) -> Slot<'a> {
        self.lazy(State::Expr(expr, env))
    }

    fn immediate(&self, expr: &'a Expr<'a>, env: &'a Env<'a>) -> Option<Slot<'a>> {
        if let Expr::Const(value) = expr {
            return Some(Slot::Ready(*value));
        }
        if let Expr::Var { depth, slot, .. } = expr {
            return level(env, *depth)?.slot(*slot);
        }
        if let Expr::Lambda(lambda) = expr {
            return Some(Slot::Ready(Value::Lambda(
                self.arena.alloc(Closure { lambda, env }),
            )));
        }
        None
    }

    pub fn alloc_env(&self, up: Option<&'a Env<'a>>, len: usize) -> &'a Env<'a> {
        let slots = self.arena.alloc_slice_fill_with(len, |_| Cell::new(None));
        self.arena.alloc(Env { up, slots })
    }

    pub fn eval(&self, mut expr: &'a Expr<'a>, mut env: &'a Env<'a>) -> Result<Value<'a>> {
        loop {
            match expr {
                Expr::Const(value) => return Ok(*value),
                Expr::CurPos(pos) => return Ok(self.position(*pos)),
                Expr::Var {
                    pos,
                    name,
                    depth,
                    slot,
                } => {
                    let slot = level(env, *depth)
                        .and_then(|env| env.slot(*slot))
                        .ok_or_else(|| self.undefined(*pos, *name))?;
                    return self.force_at(slot, *pos);
                }
                Expr::WithVar { pos, name, depths } => {
                    return self.with_variable(env, *pos, *name, depths);
                }
                Expr::Select(select) => return self.select(select, env),
                Expr::HasAttr(base, path) => return self.has_attr(base, path, env),
                Expr::Attrs(attrs) => return self.attrs(attrs, env),
                Expr::List(items) => {
                    let items = self
                        .arena
                        .alloc_slice_fill_iter(items.iter().map(|item| self.delay(item, env)));
                    return Ok(Value::List(self.arena.alloc(List(items))));
                }
                Expr::Lambda(lambda) => {
                    return Ok(Value::Lambda(self.arena.alloc(Closure { lambda, env })));
                }
                Expr::Call { pos, fun, args } => {
                    let fun = self.eval(fun, env)?;
                    if let [arg] = args {
                        return self.call(fun, &[self.delay(arg, env)], *pos);
                    }
                    if let [first, second] = args {
                        let args = [self.delay(first, env), self.delay(second, env)];
                        return self.call(fun, &args, *pos);
                    }
                    let args: Vec<_> = args.iter().map(|arg| self.delay(arg, env)).collect();
                    return self.call(fun, &args, *pos);
                }
                Expr::Let(attrs, body) => {
                    env = self.recursive_env(attrs, env);
                    expr = body;
                }
                Expr::With(_, attrs, body) => {
                    let scope = self.alloc_env(Some(env), 1);
                    scope.set(0, self.delay(attrs, env));
                    env = scope;
                    expr = body;
                }
                Expr::If(pos, branches) => {
                    let [condition, then, otherwise] = branches;
                    let condition = self.eval(condition, env)?;
                    expr = if self.expect_bool(
                        condition,
                        *pos,
                        "while evaluating a branch condition",
                    )? {
                        then
                    } else {
                        otherwise
                    };
                }
                Expr::Assert(pos, condition, body) => {
                    let value = self.eval(condition, env)?;
                    if !self.expect_bool(value, *pos, "in the condition of the assert statement")? {
                        return Err(self.failed_assertion(*pos, condition, env));
                    }
                    expr = body;
                }
                Expr::Not(operand) => {
                    let operand = self.eval(operand, env)?;
                    let operand = self.expect_bool(
                        operand,
                        Pos::NONE,
                        "in the argument of the not operator",
                    )?;
                    return Ok(Value::Bool(!operand));
                }
                Expr::Binary(pos, op, operands) => {
                    let [left, right] = operands;
                    return self.binary(*pos, *op, left, right, env);
                }
                Expr::Arithmetic(pos, op, operands) => {
                    let [left, right] = operands;
                    let left = self.eval(left, env)?;
                    let right = self.eval(right, env)?;
                    return self.arithmetic(*pos, *op, left, right);
                }
                Expr::Concat {
                    pos,
                    force_string,
                    parts,
                } => return self.concat(*pos, *force_string, parts, env),
            }
        }
    }

    fn undefined(&self, pos: Pos, name: Symbol) -> Box<Error> {
        Error::eval(
            pos,
            format!("undefined variable '{}'", self.symbols.show(name)),
        )
    }

    fn with_variable(
        &self,
        env: &'a Env<'a>,
        pos: Pos,
        name: Symbol,
        depths: &[u32],
    ) -> Result<Value<'a>> {
        for depth in depths {
            let Some(slot) = level(env, *depth).and_then(|env| env.slot(0)) else {
                continue;
            };
            let attrs = self.force_at(slot, pos).and_then(|attrs| {
                self.expect_attrs(
                    attrs,
                    pos,
                    "while evaluating the first subexpression of a with expression",
                )
            })?;
            if let Some(slot) = attrs.value(name) {
                return self.force_at(slot, pos);
            }
        }
        Err(self.undefined(pos, name))
    }

    fn name_of(&self, name: &'a AttrName<'a>, env: &'a Env<'a>) -> Result<Symbol> {
        match name {
            AttrName::Static(name) => Ok(*name),
            AttrName::Dynamic(expr) => {
                let name = self.eval(expr, env)?;
                let name =
                    self.expect_plain_str(name, Pos::NONE, "while evaluating an attribute name")?;
                Ok(self.symbols.intern(name))
            }
        }
    }

    fn select(&self, select: &'a Select<'a>, env: &'a Env<'a>) -> Result<Value<'a>> {
        let mut value = self.eval(&select.base, env)?;
        for name in select.path {
            let name = self.name_of(name, env)?;
            let attr = if let Value::Attrs(attrs) = value {
                attrs.get(name)
            } else if select.default.is_some() {
                None
            } else {
                return Err(self.expected(value, "a set", select.pos).traced(
                    select.pos,
                    format!("while selecting an attribute '{}'", self.symbols.show(name)),
                ));
            };
            let Some(attr) = attr else {
                if let Some(default) = &select.default {
                    return self.eval(default, env);
                }
                return Err(Error::eval(
                    select.pos,
                    format!("attribute '{}' missing", self.symbols.show(name)),
                ));
            };
            value = self.force_at(attr.value, select.pos).trace(attr.pos, || {
                format!(
                    "while evaluating the attribute '{}'",
                    self.symbols.show(name)
                )
            })?;
        }
        Ok(value)
    }

    fn has_attr(
        &self,
        base: &'a Expr<'a>,
        path: &'a [AttrName<'a>],
        env: &'a Env<'a>,
    ) -> Result<Value<'a>> {
        let mut slot = Slot::Ready(self.eval(base, env)?);
        for name in path {
            let name = self.name_of(name, env)?;
            let Value::Attrs(attrs) = self.force(slot)? else {
                return Ok(Value::Bool(false));
            };
            let Some(next) = attrs.value(name) else {
                return Ok(Value::Bool(false));
            };
            slot = next;
        }
        Ok(Value::Bool(true))
    }

    fn inherit_env(&self, attrs: &'a AttrsExpr<'a>, env: &'a Env<'a>) -> &'a Env<'a> {
        if attrs.inherit_from.is_empty() {
            return env;
        }
        let from = self.alloc_env(Some(env), attrs.inherit_from.len());
        for (index, expr) in attrs.inherit_from.iter().enumerate() {
            from.set(index, self.delay(expr, env));
        }
        from
    }

    fn recursive_env(&self, attrs: &'a AttrsExpr<'a>, outer: &'a Env<'a>) -> &'a Env<'a> {
        let env = self.alloc_env(Some(outer), attrs.attrs.len());
        let from = self.inherit_env(attrs, env);
        for (index, def) in attrs.attrs.iter().enumerate() {
            let scope = match def.scope {
                Scope::Own => env,
                Scope::Outer => outer,
                Scope::From => from,
            };
            let value = if attrs.overrides && def.scope == Scope::Own {
                self.thunk(&def.value, scope)
            } else {
                self.delay(&def.value, scope)
            };
            env.set(index, value);
        }
        env
    }

    fn attrs(&self, expr: &'a AttrsExpr<'a>, env: &'a Env<'a>) -> Result<Value<'a>> {
        let mut attrs = Vec::with_capacity(expr.attrs.len() + expr.dynamic.len());
        let mut inner = env;
        if expr.recursive {
            inner = self.recursive_env(expr, env);
            for (index, def) in expr.attrs.iter().enumerate() {
                if let Some(value) = inner.slot(index) {
                    attrs.push(Attr {
                        name: def.name,
                        pos: def.pos,
                        value,
                    });
                }
            }
            if expr.overrides {
                self.apply_overrides(expr, inner, &mut attrs)?;
            }
        } else {
            let from = self.inherit_env(expr, env);
            for def in expr.attrs {
                let scope = if def.scope == Scope::From { from } else { env };
                attrs.push(Attr {
                    name: def.name,
                    pos: def.pos,
                    value: self.delay(&def.value, scope),
                });
            }
        }
        let ordered = !expr.overrides && expr.dynamic.is_empty();
        for dynamic in expr.dynamic {
            let name = self.eval(&dynamic.name, inner)?;
            if matches!(name, Value::Null) {
                continue;
            }
            let name = self.expect_plain_str(
                name,
                dynamic.pos,
                "while evaluating the name of a dynamic attribute",
            )?;
            let name = self.symbols.intern(name);
            if let Some(existing) = attrs.iter().find(|attr| attr.name == name) {
                let at = self
                    .sources
                    .locate(existing.pos)
                    .map(|location| format!(" at {location}"))
                    .unwrap_or_default();
                return Err(Error::eval(
                    dynamic.pos,
                    format!(
                        "dynamic attribute '{}' already defined{at}",
                        self.symbols.show(name)
                    ),
                ));
            }
            attrs.push(Attr {
                name,
                pos: dynamic.pos,
                value: self.delay(&dynamic.value, inner),
            });
        }
        Ok(if ordered {
            Value::Attrs(Attrs::from_sorted(
                self.arena,
                self.arena.alloc_slice_copy(&attrs),
            ))
        } else {
            self.alloc_attrs(attrs)
        })
    }

    fn apply_overrides(
        &self,
        expr: &'a AttrsExpr<'a>,
        env: &'a Env<'a>,
        attrs: &mut Vec<Attr<'a>>,
    ) -> Result<()> {
        let Some(overrides) = attrs.iter().find(|attr| attr.name == self.known.overrides) else {
            return Ok(());
        };
        let pos = overrides.pos;
        let overrides = self.force_at(overrides.value, pos)?;
        let overrides = self.expect_attrs(
            overrides,
            pos,
            "while evaluating the `__overrides` attribute",
        )?;
        for attr in self.all(overrides) {
            match expr.attrs.iter().position(|def| def.name == attr.name) {
                Some(index) => {
                    env.set(index, attr.value);
                    if let Some(existing) = attrs.get_mut(index) {
                        *existing = *attr;
                    }
                }
                None => attrs.push(*attr),
            }
        }
        Ok(())
    }

    fn binary(
        &self,
        pos: Pos,
        op: BinaryOp,
        left: &'a Expr<'a>,
        right: &'a Expr<'a>,
        env: &'a Env<'a>,
    ) -> Result<Value<'a>> {
        let bool = |expr, message| {
            let value = self.eval(expr, env)?;
            self.expect_bool(value, pos, message)
        };
        Ok(match op {
            BinaryOp::Eq | BinaryOp::NotEq => {
                let left = self.eval(left, env)?;
                let right = self.eval(right, env)?;
                Value::Bool(self.equal(left, right, pos)? == (op == BinaryOp::Eq))
            }
            BinaryOp::And => Value::Bool(
                bool(left, "in the left operand of the AND (&&) operator")?
                    && bool(right, "in the right operand of the AND (&&) operator")?,
            ),
            BinaryOp::Or => Value::Bool(
                bool(left, "in the left operand of the OR (||) operator")?
                    || bool(right, "in the right operand of the OR (||) operator")?,
            ),
            BinaryOp::Implies => Value::Bool(
                !bool(left, "in the left operand of the IMPL (->) operator")?
                    || bool(right, "in the right operand of the IMPL (->) operator")?,
            ),
            BinaryOp::Update => {
                let left = self.eval(left, env)?;
                let left = self.expect_attrs(
                    left,
                    pos,
                    "in the left operand of the update (//) operator",
                )?;
                let right = self.eval(right, env)?;
                let right = self.expect_attrs(
                    right,
                    pos,
                    "in the right operand of the update (//) operator",
                )?;
                Value::Attrs(left.update(self.arena, right))
            }
            BinaryOp::ConcatLists => {
                let left = self.eval(left, env)?;
                let left = self.expect_list(
                    left,
                    pos,
                    "while evaluating one of the elements to concatenate",
                )?;
                let right = self.eval(right, env)?;
                let right = self.expect_list(
                    right,
                    pos,
                    "while evaluating one of the elements to concatenate",
                )?;
                if left.is_empty() {
                    return Ok(Value::List(self.arena.alloc(List(right))));
                }
                if right.is_empty() {
                    return Ok(Value::List(self.arena.alloc(List(left))));
                }
                let items = self.arena.alloc_slice_fill_iter(Chained {
                    left: left.iter(),
                    right: right.iter(),
                });
                Value::List(self.arena.alloc(List(items)))
            }
        })
    }

    pub fn position(&self, pos: Pos) -> Value<'a> {
        let Some(location) = self.sources.locate(pos) else {
            return Value::Null;
        };
        let crate::pos::Origin::File(file) = location.origin else {
            return Value::Null;
        };
        let number = |n: usize| Slot::Ready(Value::Int(i64::try_from(n).unwrap_or(i64::MAX)));
        self.attrs_of([
            (self.known.column, number(location.column)),
            (self.known.file, self.wrap_str(file, &[]).into()),
            (self.known.line, number(location.line)),
        ])
    }

    pub(crate) fn binder(&self) -> Binder<'a, '_> {
        Binder::new(self.arena, &self.symbols, &self.known, &self.globals)
    }

    fn failed_assertion(&self, pos: Pos, condition: &'a Expr<'a>, env: &'a Env<'a>) -> Box<Error> {
        if let Expr::Binary(_, BinaryOp::Eq, operands) = condition {
            let [left, right] = operands;
            let sides = self
                .eval(left, env)
                .and_then(|left| Ok((left, self.eval(right, env)?)));
            if let Ok((left, right)) = sides {
                return Error::new(
                    Kind::Assertion,
                    pos,
                    format!(
                        "assertion failed: {} is not equal to {}",
                        self.show(left),
                        self.show(right)
                    ),
                );
            }
        }
        Error::new(Kind::Assertion, pos, "assertion failed")
    }
}

pub(crate) struct Depth<'e>(&'e Cell<usize>);

impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

struct Chained<'s, 'a> {
    left: std::slice::Iter<'s, Slot<'a>>,
    right: std::slice::Iter<'s, Slot<'a>>,
}

impl<'a> Iterator for Chained<'_, 'a> {
    type Item = Slot<'a>;

    fn next(&mut self) -> Option<Slot<'a>> {
        self.left.next().or_else(|| self.right.next()).copied()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.left.len() + self.right.len();
        (len, Some(len))
    }
}

impl ExactSizeIterator for Chained<'_, '_> {}

fn level<'a>(mut env: &'a Env<'a>, depth: u32) -> Option<&'a Env<'a>> {
    for _ in 0..depth {
        env = env.up?;
    }
    Some(env)
}
