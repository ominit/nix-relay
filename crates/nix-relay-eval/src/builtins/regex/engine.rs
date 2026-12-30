use std::collections::HashMap;

#[derive(Clone, Copy, Default)]
pub(super) struct ByteSet {
    low: u128,
    high: u128,
}

impl ByteSet {
    pub(super) fn all() -> Self {
        Self {
            low: u128::MAX,
            high: u128::MAX,
        }
    }

    pub(super) fn single(byte: u8) -> Self {
        let mut set = Self::default();
        set.add(byte, byte);
        set
    }

    pub(super) fn add(&mut self, lo: u8, hi: u8) {
        for byte in lo..=hi {
            if byte < 128 {
                self.low |= 1 << byte;
            } else {
                self.high |= 1 << (byte - 128);
            }
        }
    }

    pub(super) fn negate(&mut self) {
        self.low = !self.low;
        self.high = !self.high;
    }

    fn contains(self, byte: u8) -> bool {
        let mask = if byte < 128 { self.low } else { self.high };
        mask & (1 << (byte % 128)) != 0
    }
}

pub(super) enum Expr {
    Begin,
    End,
    Byte(ByteSet),
    Group(usize, Box<Self>),
    Sequence(Vec<Self>),
    Alternatives(Vec<Self>),
    Repeat(Box<Self>, u32, Option<u32>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Alternative,
    Optional,
    Loop,
}

enum Op {
    Accept,
    Begin(usize),
    End(usize),
    Byte(ByteSet, usize),
    Save(usize, usize),
    Branch {
        kind: Choice,
        first: usize,
        second: usize,
        id: usize,
    },
}

#[derive(Default)]
pub(super) struct Program {
    ops: Vec<Op>,
    entry: usize,
    branches: usize,
    groups: usize,
}

impl Program {
    pub(super) fn compile(expr: &Expr, groups: usize) -> Option<Self> {
        let mut program = Self {
            groups,
            ..Self::default()
        };
        let end = program.push(Op::Accept)?;
        program.entry = program.emit(expr, end)?;
        Some(program)
    }

    fn push(&mut self, op: Op) -> Option<usize> {
        let index = self.ops.len();
        if index >= 100_000 {
            return None;
        }
        self.ops.push(op);
        Some(index)
    }

    fn branch(&mut self, kind: Choice, first: usize, second: usize) -> Option<usize> {
        let id = self.branches;
        self.branches += 1;
        self.push(Op::Branch {
            kind,
            first,
            second,
            id,
        })
    }

    fn emit(&mut self, expr: &Expr, next: usize) -> Option<usize> {
        match expr {
            Expr::Begin => self.push(Op::Begin(next)),
            Expr::End => self.push(Op::End(next)),
            Expr::Byte(set) => self.push(Op::Byte(*set, next)),
            Expr::Group(group, body) => {
                let end = self.push(Op::Save(group * 2 + 1, next))?;
                let start = self.emit(body, end)?;
                self.push(Op::Save(group * 2, start))
            }
            Expr::Sequence(terms) => terms
                .iter()
                .rev()
                .try_fold(next, |at, term| self.emit(term, at)),
            Expr::Alternatives(alts) => {
                let (last, rest) = alts.split_last()?;
                let mut at = self.emit(last, next)?;
                for alt in rest.iter().rev() {
                    let first = self.emit(alt, next)?;
                    at = self.branch(Choice::Alternative, first, at)?;
                }
                Some(at)
            }
            Expr::Repeat(body, min, max) => {
                let mut at = next;
                let mut required = *min;
                if let Some(max) = max {
                    for _ in *min..*max {
                        let first = self.emit(body, at)?;
                        at = self.branch(Choice::Optional, first, next)?;
                    }
                } else {
                    let loop_at = self.branch(Choice::Loop, 0, next)?;
                    let start = self.emit(body, loop_at)?;
                    let Op::Branch { first, .. } = self.ops.get_mut(loop_at)? else {
                        return None;
                    };
                    *first = start;
                    if required == 0 {
                        at = loop_at;
                    } else {
                        required -= 1;
                        at = start;
                    }
                }
                for _ in 0..required {
                    let start = self.emit(body, at)?;
                    if start == at {
                        break;
                    }
                    at = start;
                }
                Some(at)
            }
        }
    }

    pub(super) fn matcher(&self) -> Matcher<'_> {
        Matcher {
            program: self,
            frames: Vec::new(),
            slots: vec![None; self.groups * 2],
            best: vec![None; self.groups * 2],
            memo: Memo::default(),
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Mark {
    #[default]
    New,
    Active,
    Repeated,
    Done(bool),
}

#[derive(Default)]
struct Memo {
    dense: Vec<Mark>,
    sparse: HashMap<usize, Mark>,
}

impl Memo {
    fn entry(&mut self, key: usize) -> &mut Mark {
        if key >= 1 << 22 {
            return self.sparse.entry(key).or_default();
        }
        if self.dense.len() <= key {
            self.dense.resize(key + 1, Mark::New);
        }
        match self.dense.get_mut(key) {
            Some(mark) => mark,
            None => self.sparse.entry(key).or_default(),
        }
    }
}

enum Frame {
    Restore(usize, Option<usize>),
    Branch {
        key: usize,
        pos: usize,
        other: Option<usize>,
        wins: usize,
        greedy: bool,
    },
}

pub(super) struct Matcher<'p> {
    program: &'p Program,
    frames: Vec<Frame>,
    slots: Vec<Option<usize>>,
    best: Vec<Option<usize>>,
    memo: Memo,
}

impl Matcher<'_> {
    pub(super) fn captures(&self) -> impl Iterator<Item = Option<std::ops::Range<usize>>> {
        self.best
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[start, end]| Some((*start)?..(*end)?))
    }

    pub(super) fn find(
        &mut self,
        input: &[u8],
        from: usize,
        whole: bool,
    ) -> Option<(usize, usize)> {
        self.memo.dense.clear();
        self.memo.sparse.clear();
        self.frames.clear();
        self.slots.fill(None);
        let last = if whole { from } else { input.len() };
        for start in from..=last {
            let mut pc = self.program.entry;
            let mut pos = start;
            let mut best = None;
            let mut wins = 0;
            loop {
                match *self.program.ops.get(pc)? {
                    Op::Begin(next) if pos == 0 => {
                        pc = next;
                        continue;
                    }
                    Op::End(next) if pos == input.len() => {
                        pc = next;
                        continue;
                    }
                    Op::Byte(set, next)
                        if input.get(pos).is_some_and(|&byte| set.contains(byte)) =>
                    {
                        pos += 1;
                        pc = next;
                        continue;
                    }
                    Op::Save(slot, next) => {
                        let old = self.slots.get_mut(slot)?.replace(pos);
                        self.frames.push(Frame::Restore(slot, old));
                        pc = next;
                        continue;
                    }
                    Op::Branch {
                        kind,
                        first,
                        second,
                        id,
                    } => {
                        let key = (pos - from) * self.program.branches + id;
                        let mark = self.memo.entry(key);
                        match *mark {
                            Mark::Done(found) => wins += usize::from(found),
                            Mark::Repeated if kind == Choice::Loop => {
                                pc = second;
                                continue;
                            }
                            previous @ (Mark::New | Mark::Active | Mark::Repeated) => {
                                self.frames.push(Frame::Branch {
                                    key,
                                    pos,
                                    other: Some(second),
                                    wins,
                                    greedy: kind != Choice::Alternative,
                                });
                                *mark = if previous == Mark::New {
                                    Mark::Active
                                } else {
                                    Mark::Repeated
                                };
                                pc = first;
                                continue;
                            }
                        }
                    }
                    Op::Accept if !whole || pos == input.len() => {
                        wins += 1;
                        if best.is_none_or(|end| pos > end) {
                            self.best.copy_from_slice(&self.slots);
                            if pos == input.len() {
                                return Some((start, pos));
                            }
                            best = Some(pos);
                        }
                    }
                    Op::Accept | Op::Begin(_) | Op::End(_) | Op::Byte(..) => {}
                }
                let Some((next, offset)) = self.backtrack(wins) else {
                    break;
                };
                pc = next;
                pos = offset;
            }
            if let Some(end) = best {
                return Some((start, end));
            }
        }
        None
    }

    fn backtrack(&mut self, wins: usize) -> Option<(usize, usize)> {
        while let Some(frame) = self.frames.last_mut() {
            match frame {
                Frame::Restore(slot, old) => *self.slots.get_mut(*slot)? = *old,
                Frame::Branch {
                    key,
                    pos,
                    other,
                    wins: before,
                    greedy,
                } => {
                    let found = wins != *before;
                    if (!*greedy || !found)
                        && let Some(next) = other.take()
                    {
                        return Some((next, *pos));
                    }
                    *self.memo.entry(*key) = Mark::Done(found);
                }
            }
            self.frames.pop();
        }
        None
    }
}
