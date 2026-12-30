use std::collections::BTreeMap;

use crate::{pos::Pos, symbol::Symbol};

#[derive(Debug)]
pub enum Expr {
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
    Path(Vec<u8>),
    Var(Pos, Symbol),
    CurPos(Pos),
    InheritFrom(usize),
    Select {
        pos: Pos,
        base: Box<Self>,
        path: Vec<AttrName>,
        default: Option<Box<Self>>,
    },
    HasAttr(Box<Self>, Vec<AttrName>),
    Attrs(Box<Attrs>),
    List(Vec<Self>),
    Lambda(Box<Lambda>),
    Call {
        pos: Pos,
        fun: Box<Self>,
        args: Vec<Self>,
    },
    Let(Box<Attrs>, Box<Self>),
    With(Pos, Box<Self>, Box<Self>),
    If(Pos, Box<Self>, Box<Self>, Box<Self>),
    Assert(Pos, Box<Self>, Box<Self>),
    Not(Box<Self>),
    Binary(Pos, BinaryOp, Box<Self>, Box<Self>),
    Concat {
        pos: Pos,
        force_string: bool,
        parts: Vec<(Pos, Self)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Eq,
    NotEq,
    And,
    Or,
    Implies,
    Update,
    ConcatLists,
}

#[derive(Debug)]
pub enum AttrName {
    Static(Symbol),
    Dynamic(Expr),
}

#[derive(Debug, Default)]
pub struct Attrs {
    pub pos: Pos,
    pub recursive: bool,
    pub attrs: BTreeMap<Symbol, AttrDef>,
    pub inherit_from: Vec<Expr>,
    pub dynamic: Vec<DynamicAttr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrKind {
    Plain,
    Inherited,
    InheritedFrom,
}

#[derive(Debug)]
pub struct AttrDef {
    pub pos: Pos,
    pub kind: AttrKind,
    pub value: Expr,
}

#[derive(Debug)]
pub struct DynamicAttr {
    pub pos: Pos,
    pub name: Expr,
    pub value: Expr,
}

#[derive(Debug)]
pub struct Lambda {
    pub pos: Pos,
    pub arg: Option<Symbol>,
    pub formals: Option<Formals>,
    pub body: Expr,
}

#[derive(Debug)]
pub struct Formals {
    pub formals: Vec<Formal>,
    pub ellipsis: bool,
}

#[derive(Debug)]
pub struct Formal {
    pub pos: Pos,
    pub name: Symbol,
    pub default: Option<Expr>,
}
