use std::{cmp::Ordering, collections::BTreeMap};

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    symbol::Symbol,
    value::{List, Slot, State, Value},
};

prims! {
    "all" / 2 => all,
    "any" / 2 => any,
    "concatLists" / 1 => concat_lists,
    "concatMap" / 2 => concat_map,
    "elem" / 2 => elem,
    "elemAt" / 2 => elem_at,
    "filter" / 2 => filter,
    "foldl'" / 3 => foldl,
    "genList" / 2 => gen_list,
    "genericClosure" / 1 => generic_closure,
    "groupBy" / 2 => group_by,
    "head" / 1 => head,
    "length" / 1 => length,
    "map" / 2 => map,
    "partition" / 2 => partition,
    "sort" / 2 => sort,
    "tail" / 1 => tail,
}

fn test<'a>(args: &Args<'_, 'a>, fun: Value<'a>, item: Slot<'a>, name: &str) -> Result<bool> {
    let result = args.eval.call(fun, &[item], args.pos)?;
    args.eval.expect_bool(
        result,
        args.pos,
        &format!("while evaluating the return value of the function passed to builtins.{name}"),
    )
}

fn all<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.all",
    )?;
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.all",
    )? {
        if !test(args, fun, *item, "all")? {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

fn any<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.any",
    )?;
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.any",
    )? {
        if test(args, fun, *item, "any")? {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn concat_lists<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let doing = "while evaluating a value of the list passed to builtins.concatLists";
    let mut items = Vec::new();
    for list in args.list(
        0,
        "while evaluating the first argument passed to builtins.concatLists",
    )? {
        let list = args.eval.force_at(*list, args.pos)?;
        items.extend_from_slice(args.eval.expect_list(list, args.pos, doing)?);
    }
    Ok(args.eval.alloc_list(items))
}

fn concat_map<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.concatMap",
    )?;
    let mut items = Vec::new();
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.concatMap",
    )? {
        let list = args.eval.call(fun, &[*item], args.pos)?;
        items.extend_from_slice(args.eval.expect_list(
            list,
            args.pos,
            "while evaluating the return value of the function passed to builtins.concatMap",
        )?);
    }
    Ok(args.eval.alloc_list(items))
}

fn elem<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.elem",
    )? {
        if args.eval.equal_slots(args.slot(0), *item, args.pos)? {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn elem_at<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let index = args.int(
        1,
        "while evaluating the second argument passed to 'builtins.elemAt'",
    )?;
    let list = args.list(
        0,
        "while evaluating the first argument passed to 'builtins.elemAt'",
    )?;
    let item = usize::try_from(index)
        .ok()
        .and_then(|index| list.get(index))
        .ok_or_else(|| {
            Error::eval(
                args.pos,
                format!(
                    "'builtins.elemAt' called with index {index} on a list of size {}",
                    list.len()
                ),
            )
        })?;
    args.eval.force_at(*item, args.pos)
}

fn filter<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        1,
        "while evaluating the second argument passed to builtins.filter",
    )?;
    if list.is_empty() {
        return args.value(1);
    }
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.filter",
    )?;
    let mut kept = Vec::new();
    for item in list {
        if test(args, fun, *item, "filter")? {
            kept.push(*item);
        }
    }
    if kept.len() == list.len() {
        return args.value(1);
    }
    Ok(args.eval.alloc_list(kept))
}

fn foldl<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.foldlStrict",
    )?;
    let list = args.list(
        2,
        "while evaluating the third argument passed to builtins.foldlStrict",
    )?;
    if list.is_empty() {
        return args.value(1);
    }
    let mut acc = args.slot(1);
    for item in list {
        acc = Slot::Ready(args.eval.call(fun, &[acc, *item], args.pos)?);
    }
    args.eval.force_at(acc, args.pos)
}

fn gen_list<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let len = args.int(
        1,
        "while evaluating the second argument passed to builtins.genList",
    )?;
    if len < 0 {
        return Err(Error::eval(
            args.pos,
            format!("cannot create list of size {len}"),
        ));
    }
    let items = (0..len).map(|index| {
        args.eval
            .defer(args.slot(0), &[Slot::Ready(Value::Int(index))])
    });
    Ok(args.eval.alloc_list(items))
}

fn head<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        0,
        "while evaluating the first argument passed to 'builtins.head'",
    )?;
    match list.first() {
        Some(item) => args.eval.force_at(*item, args.pos),
        None => Err(Error::eval(
            args.pos,
            "'builtins.head' called on an empty list",
        )),
    }
}

fn length<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        0,
        "while evaluating the first argument passed to builtins.length",
    )?;
    Ok(Value::Int(i64::try_from(list.len()).unwrap_or(i64::MAX)))
}

fn map<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        1,
        "while evaluating the second argument passed to builtins.map",
    )?;
    if list.is_empty() {
        return args.value(1);
    }
    args.function(
        0,
        "while evaluating the first argument passed to builtins.map",
    )?;
    let fun = &*args.eval.arena.alloc(args.slot(0));
    let items = list
        .iter()
        .map(|item| args.eval.lazy(State::Map(fun, item)));
    Ok(args.eval.alloc_list(items))
}

fn partition<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.partition",
    )?;
    let (mut right, mut wrong) = (Vec::new(), Vec::new());
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.partition",
    )? {
        if test(args, fun, *item, "partition")? {
            right.push(*item);
        } else {
            wrong.push(*item);
        }
    }
    let eval = args.eval;
    Ok(eval.attrs_of([
        (eval.known.right, eval.alloc_list(right).into()),
        (eval.known.wrong, eval.alloc_list(wrong).into()),
    ]))
}

fn group_by<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.groupBy",
    )?;
    let mut groups: BTreeMap<Symbol, Vec<Slot<'a>>> = BTreeMap::new();
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.groupBy",
    )? {
        let name = eval.call(fun, &[*item], args.pos)?;
        let name = eval.expect_plain_str(
            name,
            args.pos,
            "while evaluating the return value of the grouping function passed to builtins.groupBy",
        )?;
        groups
            .entry(eval.symbols.intern(name))
            .or_default()
            .push(*item);
    }
    Ok(eval.attrs_of(
        groups
            .into_iter()
            .map(|(name, items)| (name, eval.alloc_list(items).into())),
    ))
}

fn tail<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        0,
        "while evaluating the first argument passed to 'builtins.tail'",
    )?;
    match list.split_first() {
        Some((_, rest)) => Ok(Value::List(args.eval.arena.alloc(List(rest)))),
        None => Err(Error::eval(
            args.pos,
            "'builtins.tail' called on an empty list",
        )),
    }
}

fn sort<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let list = args.list(
        1,
        "while evaluating the second argument passed to builtins.sort",
    )?;
    if list.is_empty() {
        return args.value(1);
    }
    let fun = args.function(
        0,
        "while evaluating the first argument passed to builtins.sort",
    )?;
    let native =
        matches!(fun, Value::Prim(prim) if prim.def.name == "lessThan" && prim.args.is_empty());
    for item in list {
        args.eval.force_at(*item, args.pos)?;
    }
    let less = |left: Slot<'a>, right: Slot<'a>| {
        if native {
            let left = args.eval.force_at(left, args.pos)?;
            let right = args.eval.force_at(right, args.pos)?;
            return args.eval.less(left, right, args.pos);
        }
        let result = args.eval.call(fun, &[left, right], args.pos)?;
        args.eval.expect_bool(
            result,
            args.pos,
            "while evaluating the return value of the sorting function passed to builtins.sort",
        )
    };
    Ok(args.eval.alloc_list(merge_sort(list.to_vec(), &less)?))
}

fn merge_sort<T: Copy>(items: Vec<T>, less: &impl Fn(T, T) -> Result<bool>) -> Result<Vec<T>> {
    if items.len() < 2 {
        return Ok(items);
    }
    let (left, right) = items.split_at(items.len() / 2);
    let left = merge_sort(left.to_vec(), less)?;
    let right = merge_sort(right.to_vec(), less)?;
    let mut sorted = Vec::with_capacity(items.len());
    let mut left = left.into_iter().peekable();
    let mut right = right.into_iter().peekable();
    while let (Some(first), Some(second)) = (left.peek(), right.peek()) {
        let next = if less(*second, *first)? {
            right.next()
        } else {
            left.next()
        };
        sorted.extend(next);
    }
    sorted.extend(left);
    sorted.extend(right);
    Ok(sorted)
}

fn generic_closure<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let attrs = args.attrs(
        0,
        "while evaluating the first argument passed to builtins.genericClosure",
    )?;
    let field = |name: &str| {
        attrs
            .value(eval.symbols.intern(name.as_bytes()))
            .ok_or_else(|| {
                Error::eval(args.pos, format!("attribute '{name}' missing")).traced(
                    args.pos,
                    format!("in the attrset passed as argument to builtins.genericClosure, while looking for '{name}'"),
                )
            })
    };
    let start = eval.force_at(field("startSet")?, args.pos)?;
    let start = eval.expect_list(
        start,
        args.pos,
        "while evaluating the 'startSet' attribute passed as argument to builtins.genericClosure",
    )?;
    if start.is_empty() {
        return Ok(eval.alloc_list([]));
    }
    let operator = eval.force_at(field("operator")?, args.pos)?;
    let operator = eval.expect_function(
        operator,
        args.pos,
        "while evaluating the 'operator' attribute passed as argument to builtins.genericClosure",
    )?;
    let key_name = eval.symbols.intern(b"key");
    let mut queue: std::collections::VecDeque<Slot<'a>> = start.iter().copied().collect();
    let mut keys: Vec<Value<'a>> = Vec::new();
    let mut found = Vec::new();
    while let Some(item) = queue.pop_front() {
        let value = eval.force_at(item, args.pos)?;
        let fields = eval.expect_attrs(
            value,
            args.pos,
            "while evaluating one of the elements generated by (or initially passed to) builtins.genericClosure",
        )?;
        let key = fields
            .value(key_name)
            .ok_or_else(|| Error::eval(args.pos, "attribute 'key' missing"))?;
        let key = eval.force_at(key, args.pos)?;
        let mut failure = None;
        let place = keys.binary_search_by(|known| {
            order(args, *known, key).unwrap_or_else(|error| {
                failure.get_or_insert(error);
                Ordering::Equal
            })
        });
        if let Some(error) = failure {
            return Err(error);
        }
        let Err(place) = place else { continue };
        keys.insert(place, key);
        found.push(item);
        let next = eval.call(operator, &[item], args.pos)?;
        queue.extend(eval.expect_list(
            next,
            args.pos,
            "while evaluating the return value of the `operator` passed to builtins.genericClosure",
        )?);
    }
    Ok(eval.alloc_list(found))
}

fn order<'a>(args: &Args<'_, 'a>, left: Value<'a>, right: Value<'a>) -> Result<Ordering> {
    if args.eval.less(left, right, args.pos)? {
        return Ok(Ordering::Less);
    }
    if args.eval.less(right, left, args.pos)? {
        return Ok(Ordering::Greater);
    }
    Ok(Ordering::Equal)
}
