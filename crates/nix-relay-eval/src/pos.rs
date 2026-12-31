use std::{cell::RefCell, fmt};

use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos(u32);

impl Pos {
    pub const NONE: Self = Self(0);

    pub fn is_none(self) -> bool {
        self == Self::NONE
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Origin<'a> {
    File(&'a [u8]),
    Text,
}

#[derive(Clone, Copy)]
pub struct Source<'a> {
    base: u32,
    pub origin: Origin<'a>,
    pub text: &'a [u8],
}

impl Source<'_> {
    pub fn pos(&self, offset: usize) -> Pos {
        Pos(u32::try_from(offset).map_or(u32::MAX, |offset| self.base.saturating_add(offset)))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Location<'a> {
    pub origin: Origin<'a>,
    pub line: usize,
    pub column: usize,
}

#[derive(Default)]
pub struct Sources<'a> {
    sources: RefCell<Vec<Source<'a>>>,
    lines: RefCell<FxHashMap<usize, Vec<usize>>>,
}

impl<'a> Sources<'a> {
    pub fn add(&self, origin: Origin<'a>, text: &'a [u8]) -> Source<'a> {
        let mut sources = self.sources.borrow_mut();
        let base = sources.last().map_or(1, |last| {
            let len = u32::try_from(last.text.len()).unwrap_or(u32::MAX);
            last.base.saturating_add(len).saturating_add(1)
        });
        let source = Source { base, origin, text };
        sources.push(source);
        source
    }

    pub fn locate(&self, pos: Pos) -> Option<Location<'a>> {
        if pos.is_none() {
            return None;
        }
        let sources = self.sources.borrow();
        let index = sources.partition_point(|source| source.base <= pos.0);
        let index = index.checked_sub(1)?;
        let source = sources.get(index)?;
        let offset = usize::try_from(pos.0.checked_sub(source.base)?).ok()?;
        let offset = offset.min(source.text.len());
        let mut lines = self.lines.borrow_mut();
        let starts = lines
            .entry(index)
            .or_insert_with(|| line_starts(source.text));
        let line = starts.partition_point(|start| *start <= offset);
        let start = starts.get(line.checked_sub(1)?)?;
        Some(Location {
            origin: source.origin,
            line,
            column: offset - start + 1,
        })
    }
}

fn line_starts(text: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    let mut bytes = text.iter().enumerate().peekable();
    while let Some((index, byte)) = bytes.next() {
        let ends_line = match byte {
            b'\n' => true,
            b'\r' => bytes.peek().is_none_or(|(_, next)| **next != b'\n'),
            _ => false,
        };
        if ends_line {
            starts.push(index + 1);
        }
    }
    starts
}

impl fmt::Display for Location<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.origin {
            Origin::File(path) => f.write_str(&String::from_utf8_lossy(path))?,
            Origin::Text => f.write_str("«string»")?,
        }
        write!(f, ":{}:{}", self.line, self.column)
    }
}
