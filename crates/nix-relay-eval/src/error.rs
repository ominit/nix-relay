use std::fmt;

use crate::pos::Pos;

pub type Result<T, E = Box<Error>> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Parse,
    Eval,
    Throw,
    Assertion,
    Abort,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: Kind,
    pub message: String,
    pub pos: Pos,
    pub trace: Vec<(Pos, String)>,
}

impl Error {
    pub fn new(kind: Kind, pos: Pos, message: impl Into<String>) -> Box<Self> {
        Box::new(Self {
            kind,
            message: message.into(),
            pos,
            trace: Vec::new(),
        })
    }

    pub fn parse(pos: Pos, message: impl Into<String>) -> Box<Self> {
        Self::new(Kind::Parse, pos, message)
    }

    pub fn eval(pos: Pos, message: impl Into<String>) -> Box<Self> {
        Self::new(Kind::Eval, pos, message)
    }

    pub fn is_catchable(&self) -> bool {
        matches!(self.kind, Kind::Throw | Kind::Assertion)
    }

    #[must_use]
    pub fn traced(mut self: Box<Self>, pos: Pos, message: impl Into<String>) -> Box<Self> {
        self.trace.push((pos, message.into()));
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub trait Context<T> {
    fn trace(self, pos: Pos, message: impl FnOnce() -> String) -> Result<T>;
}

impl<T> Context<T> for Result<T> {
    fn trace(self, pos: Pos, message: impl FnOnce() -> String) -> Self {
        self.map_err(|error| error.traced(pos, message()))
    }
}
