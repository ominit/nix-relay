use bumpalo::Bump;
use rustc_hash::FxHashMap;

use crate::{
    error::{Error, Result},
    ir,
    pos::Pos,
    symbol::{Symbol, Symbols, WellKnown},
    syntax::ast,
    value::{Str, Text, Value},
};

pub type Globals<'a> = FxHashMap<Symbol, Value<'a>>;

pub struct Binder<'a, 'b> {
    pub arena: &'a Bump,
    pub symbols: &'b Symbols<'a>,
    pub known: &'b WellKnown,
    pub globals: &'b Globals<'a>,
    scopes: Vec<Level>,
}

enum Level {
    Names(FxHashMap<Symbol, usize>),
    With,
    From,
}

impl<'a, 'b> Binder<'a, 'b> {
    pub fn new(
        arena: &'a Bump,
        symbols: &'b Symbols<'a>,
        known: &'b WellKnown,
        globals: &'b Globals<'a>,
    ) -> Self {
        Self {
            arena,
            symbols,
            known,
            globals,
            scopes: Vec::new(),
        }
    }

    pub fn with_scope(mut self, names: impl IntoIterator<Item = Symbol>) -> Self {
        self.scopes.push(Level::Names(numbered(names)));
        self
    }

    pub fn bind(&mut self, expr: ast::Expr) -> Result<ir::Expr<'a>> {
        Ok(match expr {
            ast::Expr::Int(int) => ir::Expr::Const(Value::Int(int)),
            ast::Expr::Float(float) => ir::Expr::Const(Value::Float(float)),
            ast::Expr::Str(text) => ir::Expr::Const(Value::Str(self.arena.alloc(Str {
                text: self.arena.alloc_slice_copy(&text),
                context: &[],
            }))),
            ast::Expr::Path(path) => ir::Expr::Const(Value::Path(
                self.arena.alloc(Text(self.arena.alloc_slice_copy(&path))),
            )),
            ast::Expr::Var(pos, name) => self.variable(pos, name)?,
            ast::Expr::CurPos(pos) => ir::Expr::CurPos(pos),
            ast::Expr::InheritFrom(slot) => ir::Expr::Var {
                pos: Pos::NONE,
                name: self.known.or,
                depth: 0,
                slot,
            },
            ast::Expr::Select {
                pos,
                base,
                path,
                default,
            } => {
                let base = self.bind(*base)?;
                let path = self.path(path)?;
                let default = default.map(|default| self.bind(*default)).transpose()?;
                ir::Expr::Select(self.arena.alloc(ir::Select {
                    pos,
                    base,
                    path,
                    default,
                }))
            }
            ast::Expr::HasAttr(base, path) => {
                ir::Expr::HasAttr(self.boxed(*base)?, self.path(path)?)
            }
            ast::Expr::Attrs(attrs) => {
                let (attrs, _) = self.attrs(*attrs, |_| Ok(()))?;
                ir::Expr::Attrs(attrs)
            }
            ast::Expr::List(items) => ir::Expr::List(self.all(items)?),
            ast::Expr::Lambda(lambda) => self.lambda(*lambda)?,
            ast::Expr::Call { pos, fun, args } => self.call(pos, *fun, args)?,
            ast::Expr::Let(mut attrs, body) => {
                attrs.recursive = true;
                let (attrs, body) = self.attrs(*attrs, |binder| binder.boxed(*body))?;
                ir::Expr::Let(attrs, body)
            }
            ast::Expr::With(pos, attrs, body) => {
                let attrs = self.boxed(*attrs)?;
                self.scopes.push(Level::With);
                let body = self.boxed(*body);
                self.scopes.pop();
                ir::Expr::With(pos, attrs, body?)
            }
            ast::Expr::If(pos, condition, then, otherwise) => ir::Expr::If(
                pos,
                self.arena.alloc([
                    self.bind(*condition)?,
                    self.bind(*then)?,
                    self.bind(*otherwise)?,
                ]),
            ),
            ast::Expr::Assert(pos, condition, body) => {
                ir::Expr::Assert(pos, self.boxed(*condition)?, self.boxed(*body)?)
            }
            ast::Expr::Not(expr) => ir::Expr::Not(self.boxed(*expr)?),
            ast::Expr::Binary(pos, op, left, right) => {
                let operands = [self.bind(*left)?, self.bind(*right)?];
                ir::Expr::Binary(pos, op, self.arena.alloc(operands))
            }
            ast::Expr::Concat {
                pos,
                force_string,
                parts,
            } => {
                let parts = parts
                    .into_iter()
                    .map(|(pos, part)| Ok((pos, self.bind(part)?)))
                    .collect::<Result<Vec<_>>>()?;
                ir::Expr::Concat {
                    pos,
                    force_string,
                    parts: self.arena.alloc_slice_fill_iter(parts),
                }
            }
        })
    }

    fn boxed(&mut self, expr: ast::Expr) -> Result<&'a ir::Expr<'a>> {
        let expr = self.bind(expr)?;
        Ok(self.arena.alloc(expr))
    }

    fn all(&mut self, exprs: Vec<ast::Expr>) -> Result<&'a [ir::Expr<'a>]> {
        let exprs = exprs
            .into_iter()
            .map(|expr| self.bind(expr))
            .collect::<Result<Vec<_>>>()?;
        Ok(self.arena.alloc_slice_fill_iter(exprs))
    }

    fn path(&mut self, path: Vec<ast::AttrName>) -> Result<&'a [ir::AttrName<'a>]> {
        let path = path
            .into_iter()
            .map(|name| {
                Ok(match name {
                    ast::AttrName::Static(name) => ir::AttrName::Static(name),
                    ast::AttrName::Dynamic(expr) => ir::AttrName::Dynamic(self.bind(expr)?),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self.arena.alloc_slice_fill_iter(path))
    }

    fn call(&mut self, pos: Pos, fun: ast::Expr, mut args: Vec<ast::Expr>) -> Result<ir::Expr<'a>> {
        if let ast::Expr::Var(_, name) = &fun
            && let Some(op) = self.arithmetic(*name)
            && args.len() == 2
            && self.is_global(*name)
            && let (Some(right), Some(left)) = (args.pop(), args.pop())
        {
            let operands = [self.bind(left)?, self.bind(right)?];
            return Ok(ir::Expr::Arithmetic(pos, op, self.arena.alloc(operands)));
        }
        Ok(ir::Expr::Call {
            pos,
            fun: self.boxed(fun)?,
            args: self.all(args)?,
        })
    }

    fn arithmetic(&self, name: Symbol) -> Option<ir::Arithmetic> {
        let known = self.known;
        [
            (known.sub, ir::Arithmetic::Sub),
            (known.mul, ir::Arithmetic::Mul),
            (known.div, ir::Arithmetic::Div),
            (known.less_than, ir::Arithmetic::Less),
        ]
        .into_iter()
        .find_map(|(known, op)| (known == name).then_some(op))
    }

    fn is_global(&self, name: Symbol) -> bool {
        !self.scopes.iter().any(|scope| match scope {
            Level::Names(names) => names.contains_key(&name),
            Level::With | Level::From => false,
        })
    }

    fn variable(&self, pos: Pos, name: Symbol) -> Result<ir::Expr<'a>> {
        let mut withs = Vec::new();
        for (depth, scope) in (0..).zip(self.scopes.iter().rev()) {
            match scope {
                Level::Names(names) => {
                    if let Some(slot) = names.get(&name) {
                        return Ok(ir::Expr::Var {
                            pos,
                            name,
                            depth,
                            slot: *slot,
                        });
                    }
                }
                Level::With => withs.push(depth),
                Level::From => {}
            }
        }
        if let Some(value) = self.globals.get(&name) {
            return Ok(ir::Expr::Const(*value));
        }
        if withs.is_empty() {
            return Err(Error::eval(
                pos,
                format!("undefined variable '{}'", self.symbols.show(name)),
            ));
        }
        Ok(ir::Expr::WithVar {
            pos,
            name,
            depths: self.arena.alloc_slice_copy(&withs),
        })
    }

    fn lambda(&mut self, lambda: ast::Lambda) -> Result<ir::Expr<'a>> {
        let names = lambda.arg.into_iter().chain(
            lambda
                .formals
                .iter()
                .flat_map(|f| f.formals.iter().map(|f| f.name)),
        );
        self.scopes.push(Level::Names(numbered(names)));
        let bound = self.lambda_body(lambda);
        self.scopes.pop();
        Ok(ir::Expr::Lambda(self.arena.alloc(bound?)))
    }

    fn lambda_body(&mut self, lambda: ast::Lambda) -> Result<ir::Lambda<'a>> {
        let formals = lambda
            .formals
            .map(|formals| {
                let bound = formals
                    .formals
                    .into_iter()
                    .map(|formal| {
                        Ok(ir::Formal {
                            pos: formal.pos,
                            name: formal.name,
                            default: formal
                                .default
                                .map(|default| self.bind(default))
                                .transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok::<_, Box<Error>>(ir::Formals {
                    formals: self.arena.alloc_slice_fill_iter(bound),
                    ellipsis: formals.ellipsis,
                })
            })
            .transpose()?;
        Ok(ir::Lambda {
            pos: lambda.pos,
            arg: lambda.arg,
            formals,
            body: self.bind(lambda.body)?,
        })
    }

    fn attrs<T>(
        &mut self,
        attrs: ast::Attrs,
        body: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(&'a ir::AttrsExpr<'a>, T)> {
        if attrs.recursive {
            self.scopes
                .push(Level::Names(numbered(attrs.attrs.keys().copied())));
        }
        self.attrs_body(attrs, body)
    }

    fn attrs_body<T>(
        &mut self,
        attrs: ast::Attrs,
        body: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(&'a ir::AttrsExpr<'a>, T)> {
        let recursive = attrs.recursive;
        let overrides = recursive && attrs.attrs.contains_key(&self.known.overrides);
        let mut defs = Vec::with_capacity(attrs.attrs.len());
        let inherit_from = self.all(attrs.inherit_from)?;
        for (name, def) in attrs.attrs {
            let (scope, value) = match def.kind {
                ast::AttrKind::Plain => (ir::Scope::Own, self.bind(def.value)?),
                ast::AttrKind::Inherited => {
                    let own = if recursive { self.scopes.pop() } else { None };
                    let value = self.bind(def.value);
                    self.scopes.extend(own);
                    (ir::Scope::Outer, value?)
                }
                ast::AttrKind::InheritedFrom => {
                    self.scopes.push(Level::From);
                    let value = self.bind(def.value);
                    self.scopes.pop();
                    (ir::Scope::From, value?)
                }
            };
            defs.push(ir::AttrDef {
                name,
                pos: def.pos,
                scope,
                value,
            });
        }
        let dynamic = attrs
            .dynamic
            .into_iter()
            .map(|attr| {
                Ok(ir::DynamicAttr {
                    pos: attr.pos,
                    name: self.bind(attr.name)?,
                    value: self.bind(attr.value)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let body = body(self)?;
        if recursive {
            self.scopes.pop();
        }
        let expr = &*self.arena.alloc(ir::AttrsExpr {
            pos: attrs.pos,
            recursive,
            overrides,
            attrs: self.arena.alloc_slice_fill_iter(defs),
            inherit_from,
            dynamic: self.arena.alloc_slice_fill_iter(dynamic),
        });
        Ok((expr, body))
    }
}

fn numbered(names: impl IntoIterator<Item = Symbol>) -> FxHashMap<Symbol, usize> {
    names
        .into_iter()
        .enumerate()
        .map(|(slot, name)| (name, slot))
        .collect()
}
