use super::{Error, Eval, Pos, Result};
use crate::{
    error::Context as _,
    ir::Lambda,
    value::{Closure, Env, Prim, Slot, Value},
};

pub(super) const MAX_CALLS: usize = 10_000;

impl<'a> Eval<'a> {
    pub fn call(&self, fun: Value<'a>, args: &[Slot<'a>], pos: Pos) -> Result<Value<'a>> {
        let _depth = self.enter_call(pos)?;
        self.apply(fun, args, pos)
    }

    pub(crate) fn enter_call(&self, pos: Pos) -> Result<super::Depth<'_>> {
        let calls = self.calls.get() + 1;
        if calls > MAX_CALLS {
            return Err(Error::eval(pos, "stack overflow; max-call-depth exceeded"));
        }
        self.calls.set(calls);
        Ok(super::Depth(&self.calls))
    }

    fn apply(&self, mut fun: Value<'a>, mut args: &[Slot<'a>], pos: Pos) -> Result<Value<'a>> {
        while let Some((first, rest)) = args.split_first() {
            if let Value::Lambda(closure) = fun {
                fun = self.call_lambda(closure, *first, pos)?;
                args = rest;
            } else if let Value::Prim(prim) = fun {
                let missing = prim.def.arity.saturating_sub(prim.args.len());
                let Some((now, rest)) = args.split_at_checked(missing) else {
                    let args = [prim.args, args].concat();
                    return Ok(Value::Prim(self.arena.alloc(Prim {
                        def: prim.def,
                        args: self.arena.alloc_slice_copy(&args),
                    })));
                };
                fun = if prim.args.is_empty() {
                    (prim.def.run)(self, now, pos)
                } else {
                    (prim.def.run)(self, &[prim.args, now].concat(), pos)
                }
                .trace(pos, || {
                    format!("while calling the '{}' builtin", prim.def.name)
                })?;
                args = rest;
            } else if let Value::Attrs(attrs) = fun
                && let Some(functor) = attrs.value(self.known.functor)
            {
                let functor = self.force_at(functor, pos)?;
                fun = self
                    .call(functor, &[fun.into(), *first], pos)
                    .trace(pos, || {
                        "while calling a functor (an attribute set with a '__functor' attribute)"
                            .to_owned()
                    })?;
                args = rest;
            } else {
                return Err(Error::eval(
                    pos,
                    format!(
                        "attempt to call something which is not a function but {}: {}",
                        fun.describe(),
                        self.show(fun)
                    ),
                ));
            }
        }
        Ok(fun)
    }

    fn call_lambda(&self, closure: &'a Closure<'a>, arg: Slot<'a>, pos: Pos) -> Result<Value<'a>> {
        let lambda = closure.lambda;
        let env = self.bind_argument(lambda, closure.env, arg, pos)?;
        self.eval(&lambda.body, env)
            .trace(lambda.pos, || "while calling a function".to_owned())
    }

    fn bind_argument(
        &self,
        lambda: &'a Lambda<'a>,
        outer: &'a Env<'a>,
        arg: Slot<'a>,
        pos: Pos,
    ) -> Result<&'a Env<'a>> {
        let named = usize::from(lambda.arg.is_some());
        let Some(formals) = &lambda.formals else {
            let env = self.alloc_env(Some(outer), named);
            env.set(0, arg);
            return Ok(env);
        };
        let env = self.alloc_env(Some(outer), named + formals.formals.len());
        let value = self.force_at(arg, pos)?;
        let attrs = self
            .expect_attrs(
                value,
                lambda.pos,
                "while evaluating the value passed for the lambda argument",
            )
            .trace(pos, || "from call site".to_owned())?;
        if named == 1 {
            env.set(0, arg);
        }
        let mut used = 0;
        for (index, formal) in formals.formals.iter().enumerate() {
            let slot = if let Some(slot) = attrs.value(formal.name) {
                used += 1;
                slot
            } else if let Some(default) = &formal.default {
                self.delay(default, env)
            } else {
                return Err(Error::eval(
                    lambda.pos,
                    format!(
                        "function called without required argument '{}'",
                        self.symbols.show(formal.name)
                    ),
                )
                .traced(pos, "from call site"));
            };
            env.set(named + index, slot);
        }
        if !formals.ellipsis {
            let given = self.all(attrs);
            if given.len() != used {
                let unexpected = given
                    .iter()
                    .find(|attr| formals.formals.iter().all(|f| f.name != attr.name))
                    .map(|attr| self.symbols.show(attr.name))
                    .unwrap_or_default();
                return Err(Error::eval(
                    lambda.pos,
                    format!("function called with unexpected argument '{unexpected}'"),
                )
                .traced(pos, "from call site"));
            }
        }
        Ok(env)
    }

    pub fn call_auto(&self, fun: Value<'a>, given: &[(Vec<u8>, Slot<'a>)]) -> Result<Value<'a>> {
        if let Value::Attrs(attrs) = fun
            && let Some(functor) = attrs.value(self.known.functor)
        {
            let functor = self.force(functor)?;
            let inner = self.call(functor, &[fun.into()], Pos::NONE)?;
            return self.call_auto(inner, given);
        }
        let Value::Lambda(closure) = fun else {
            return Ok(fun);
        };
        let Some(formals) = &closure.lambda.formals else {
            return Ok(fun);
        };
        let given = given
            .iter()
            .map(|(name, value)| (self.symbols.intern(name), *value));
        let mut args = Vec::new();
        for (name, value) in given {
            if formals.ellipsis || formals.formals.iter().any(|f| f.name == name) {
                args.push((name, value));
            }
        }
        if let Some(missing) = formals
            .formals
            .iter()
            .find(|f| f.default.is_none() && args.iter().all(|(name, _)| *name != f.name))
        {
            return Err(Error::eval(
                missing.pos,
                format!(
                    "cannot evaluate a function that has an argument without a value ('{}')",
                    self.symbols.show(missing.name)
                ),
            ));
        }
        self.call(fun, &[self.attrs_of(args).into()], Pos::NONE)
    }
}
