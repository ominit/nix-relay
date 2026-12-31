use std::{cell::RefCell, rc::Rc};

use rustc_hash::FxHashMap;

use self::engine::{Matcher, Program};
use super::{Args, prims};
use crate::{
    error::{Error, Result},
    eval::Eval,
    pos::Pos,
    value::{Slot, Value},
};

mod engine;
mod ere;

prims! {
    "match" / 2 => matches,
    "split" / 2 => split,
}

#[derive(Default)]
pub(crate) struct Patterns<'a> {
    entries: RefCell<FxHashMap<&'a [u8], Rc<Program>>>,
}

impl<'a> Patterns<'a> {
    fn get(&self, re: &'a [u8], pos: Pos) -> Result<Rc<Program>> {
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.get(re) {
            return Ok(Rc::clone(entry));
        }
        let (expr, groups) = ere::parse(re).ok_or_else(|| {
            Error::eval(
                pos,
                format!(
                    "invalid regular expression '{}'",
                    String::from_utf8_lossy(re)
                ),
            )
        })?;
        let program = Program::compile(&expr, groups).ok_or_else(|| {
            Error::eval(
                pos,
                format!(
                    "memory limit exceeded by regular expression '{}'",
                    String::from_utf8_lossy(re)
                ),
            )
        })?;
        let pattern = Rc::new(program);
        entries.insert(re, Rc::clone(&pattern));
        Ok(pattern)
    }
}

fn groups<'a>(matcher: &Matcher<'_>, eval: &Eval<'a>, input: &'a [u8]) -> Value<'a> {
    eval.alloc_list(matcher.captures().map(|range| {
        let bytes = range.and_then(|range| input.get(range));
        Slot::Ready(bytes.map_or(Value::Null, |s| eval.wrap_str(s, &[])))
    }))
}

fn matches<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let re = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.match",
    )?;
    let pattern = args.eval.regexes.get(re, args.pos)?;
    let input = args
        .str(
            1,
            "while evaluating the second argument passed to builtins.match",
        )?
        .text;
    let mut matcher = pattern.matcher();
    if matcher.find(input, 0, true).is_some() {
        Ok(groups(&matcher, args.eval, input))
    } else {
        Ok(Value::Null)
    }
}

fn split<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let re = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.split",
    )?;
    let pattern = args.eval.regexes.get(re, args.pos)?;
    let s = args.str(
        1,
        "while evaluating the second argument passed to builtins.split",
    )?;
    let mut matcher = pattern.matcher();
    let text = s.text;
    let mut pieces = Vec::new();
    let mut from = 0;
    let mut last = 0;
    while from <= text.len()
        && let Some((start, end)) = matcher.find(text, from, false)
    {
        let prefix = text.get(last..start).unwrap_or_default();
        pieces.push(args.eval.wrap_str(prefix, &[]).into());
        pieces.push(groups(&matcher, args.eval, text).into());
        last = end;
        from = end + usize::from(start == end);
    }
    if pieces.is_empty() {
        pieces.push(args.slot(1));
    } else {
        pieces.push(
            args.eval
                .wrap_str(text.get(last..).unwrap_or_default(), &[])
                .into(),
        );
    }
    Ok(args.eval.alloc_list(pieces))
}

#[cfg(test)]
mod tests;
