use std::cell::Cell;

use crate::{
    attrs::{Attr, Attrs},
    builtins::PrimDef,
    ir::{Expr, Lambda},
};

#[derive(Clone, Copy)]
pub enum Value<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'a Str<'a>),
    Path(&'a Text<'a>),
    Attrs(&'a Attrs<'a>),
    List(&'a List<'a>),
    Lambda(&'a Closure<'a>),
    Prim(&'a Prim<'a>),
}

pub struct Text<'a>(pub &'a [u8]);

pub struct List<'a>(pub &'a [Slot<'a>]);

pub struct Str<'a> {
    pub text: &'a [u8],
    pub context: &'a [Context<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Context<'a> {
    Path(&'a [u8]),
    DrvClosure(&'a [u8]),
    Output(&'a Single<'a>, &'a [u8]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Single<'a> {
    Path(&'a [u8]),
    Output(&'a Self, &'a [u8]),
}

pub struct Closure<'a> {
    pub lambda: &'a Lambda<'a>,
    pub env: &'a Env<'a>,
}

pub struct Prim<'a> {
    pub def: &'static PrimDef,
    pub args: &'a [Slot<'a>],
}

pub struct Env<'a> {
    pub up: Option<&'a Self>,
    pub slots: &'a [Cell<Option<Slot<'a>>>],
}

#[derive(Clone, Copy)]
pub enum Slot<'a> {
    Ready(Value<'a>),
    Lazy(&'a Thunk<'a>),
}

pub struct Thunk<'a>(Cell<State<'a>>);

#[derive(Clone, Copy)]
pub enum State<'a> {
    Done(Value<'a>),
    Expr(&'a Expr<'a>, &'a Env<'a>),
    Call(&'a PendingCall<'a>),
    Map(&'a Slot<'a>, &'a Slot<'a>),
    MapAttr(&'a Slot<'a>, &'a Attr<'a>),
    Busy,
}

pub struct PendingCall<'a> {
    pub fun: Slot<'a>,
    pub args: &'a [Slot<'a>],
}

impl<'a> Thunk<'a> {
    pub fn new(state: State<'a>) -> Self {
        Self(Cell::new(state))
    }

    pub fn get(&self) -> State<'a> {
        self.0.get()
    }

    pub fn set(&self, state: State<'a>) {
        self.0.set(state);
    }
}

impl<'a> From<Value<'a>> for Slot<'a> {
    fn from(value: Value<'a>) -> Self {
        Self::Ready(value)
    }
}

impl<'a> Env<'a> {
    pub fn slot(&self, index: usize) -> Option<Slot<'a>> {
        self.slots.get(index)?.get()
    }

    pub fn set(&self, index: usize, slot: Slot<'a>) {
        if let Some(cell) = self.slots.get(index) {
            cell.set(Some(slot));
        }
    }
}

impl Value<'_> {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "string",
            Self::Path(_) => "path",
            Self::Attrs(_) => "set",
            Self::List(_) => "list",
            Self::Lambda(_) | Self::Prim(_) => "lambda",
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "a Boolean",
            Self::Int(_) => "an integer",
            Self::Float(_) => "a float",
            Self::Str(_) => "a string",
            Self::Path(_) => "a path",
            Self::Attrs(_) => "a set",
            Self::List(_) => "a list",
            Self::Lambda(_) => "a function",
            Self::Prim(prim) if prim.args.is_empty() => "a built-in function",
            Self::Prim(_) => "a partially applied built-in function",
        }
    }
}

impl Context<'_> {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Path(path) => path.to_vec(),
            Self::DrvClosure(path) => [b"=", *path].concat(),
            Self::Output(drv, output) => {
                let (path, outputs) = drv.parts();
                let mut encoded = Vec::new();
                for output in outputs.iter().chain([output]) {
                    encoded.push(b'!');
                    encoded.extend_from_slice(output);
                }
                encoded.push(b'!');
                encoded.extend_from_slice(path);
                encoded
            }
        }
    }
}

impl<'a> Single<'a> {
    fn parts(&self) -> (&'a [u8], Vec<&'a [u8]>) {
        match self {
            Self::Path(path) => (path, Vec::new()),
            Self::Output(drv, output) => {
                let (path, mut outputs) = drv.parts();
                outputs.push(output);
                (path, outputs)
            }
        }
    }
}
