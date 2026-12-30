use crate::{pos::Pos, symbol::Symbol, syntax::ast::BinaryOp, value::Value};

pub enum Expr<'a> {
    Const(Value<'a>),
    CurPos(Pos),
    Var {
        pos: Pos,
        name: Symbol,
        depth: u32,
        slot: usize,
    },
    WithVar {
        pos: Pos,
        name: Symbol,
        depths: &'a [u32],
    },
    Select(&'a Select<'a>),
    HasAttr(&'a Self, &'a [AttrName<'a>]),
    Attrs(&'a AttrsExpr<'a>),
    List(&'a [Self]),
    Lambda(&'a Lambda<'a>),
    Call {
        pos: Pos,
        fun: &'a Self,
        args: &'a [Self],
    },
    Let(&'a AttrsExpr<'a>, &'a Self),
    With(Pos, &'a Self, &'a Self),
    If(Pos, &'a [Self; 3]),
    Assert(Pos, &'a Self, &'a Self),
    Not(&'a Self),
    Binary(Pos, BinaryOp, &'a [Self; 2]),
    Arithmetic(Pos, Arithmetic, &'a [Self; 2]),
    Concat {
        pos: Pos,
        force_string: bool,
        parts: &'a [(Pos, Self)],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    Sub,
    Mul,
    Div,
    Less,
}

pub struct Select<'a> {
    pub pos: Pos,
    pub base: Expr<'a>,
    pub path: &'a [AttrName<'a>],
    pub default: Option<Expr<'a>>,
}

pub enum AttrName<'a> {
    Static(Symbol),
    Dynamic(Expr<'a>),
}

pub struct AttrsExpr<'a> {
    pub pos: Pos,
    pub recursive: bool,
    pub overrides: bool,
    pub attrs: &'a [AttrDef<'a>],
    pub inherit_from: &'a [Expr<'a>],
    pub dynamic: &'a [DynamicAttr<'a>],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Own,
    Outer,
    From,
}

pub struct AttrDef<'a> {
    pub name: Symbol,
    pub pos: Pos,
    pub scope: Scope,
    pub value: Expr<'a>,
}

pub struct DynamicAttr<'a> {
    pub pos: Pos,
    pub name: Expr<'a>,
    pub value: Expr<'a>,
}

pub struct Lambda<'a> {
    pub pos: Pos,
    pub arg: Option<Symbol>,
    pub formals: Option<Formals<'a>>,
    pub body: Expr<'a>,
}

pub struct Formals<'a> {
    pub formals: &'a [Formal<'a>],
    pub ellipsis: bool,
}

pub struct Formal<'a> {
    pub pos: Pos,
    pub name: Symbol,
    pub default: Option<Expr<'a>>,
}
