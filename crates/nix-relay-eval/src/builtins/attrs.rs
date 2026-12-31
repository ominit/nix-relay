use std::collections::BTreeMap;

use rustc_hash::{FxBuildHasher, FxHashSet};

use super::{Args, prims};
use crate::{
    attrs::{Attr, Attrs},
    error::{Error, Result},
    pos::Pos,
    symbol::Symbol,
    value::{Slot, State, Value},
};

prims! {
    "attrNames" / 1 => attr_names,
    "attrValues" / 1 => attr_values,
    "catAttrs" / 2 => cat_attrs,
    "functionArgs" / 1 => function_args,
    "getAttr" / 2 => get_attr,
    "hasAttr" / 2 => has_attr,
    "intersectAttrs" / 2 => intersect_attrs,
    "listToAttrs" / 1 => list_to_attrs,
    "mapAttrs" / 2 => map_attrs,
    "removeAttrs" / 2 => remove_attrs,
    "unsafeGetAttrPos" / 2 => unsafe_get_attr_pos,
    "zipAttrsWith" / 2 => zip_attrs_with,
}

fn attr_names<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let attrs = args.attrs(
        0,
        "while evaluating the argument passed to builtins.attrNames",
    )?;
    let names = args
        .eval
        .sorted(attrs)
        .into_iter()
        .map(|attr| Slot::Ready(args.eval.wrap_str(args.eval.symbols.name(attr.name), &[])));
    Ok(args.eval.alloc_list(names))
}

fn attr_values<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let attrs = args.attrs(
        0,
        "while evaluating the argument passed to builtins.attrValues",
    )?;
    let sorted = args.eval.sorted(attrs);
    Ok(args
        .eval
        .alloc_list(sorted.into_iter().map(|attr| attr.value)))
}

fn cat_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.catAttrs",
    )?;
    let name = args.eval.symbols.intern(name);
    let mut found = Vec::new();
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.catAttrs",
    )? {
        let item = args.eval.force_at(*item, args.pos)?;
        let attrs = args.eval.expect_attrs(
            item,
            args.pos,
            "while evaluating an element in the list passed as second argument to builtins.catAttrs",
        )?;
        found.extend(attrs.value(name));
    }
    Ok(args.eval.alloc_list(found))
}

fn function_args<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let fun = args.value(0)?;
    if matches!(fun, Value::Prim(_)) {
        return Ok(args.eval.alloc_attrs(Vec::new()));
    }
    let Value::Lambda(closure) = fun else {
        return Err(Error::eval(args.pos, "'functionArgs' requires a function"));
    };
    let formals = closure.lambda.formals.iter().flat_map(|f| f.formals);
    Ok(args.eval.alloc_attrs(
        formals
            .map(|formal| Attr {
                name: formal.name,
                pos: formal.pos,
                value: Value::Bool(formal.default.is_some()).into(),
            })
            .collect(),
    ))
}

fn get_attr<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.getAttr",
    )?;
    let attrs = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.getAttr",
    )?;
    let value = attrs.value(args.eval.symbols.intern(name)).ok_or_else(|| {
        Error::eval(
            args.pos,
            format!("attribute '{}' missing", String::from_utf8_lossy(name)),
        )
    })?;
    args.eval.force_at(value, args.pos)
}

fn has_attr<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.hasAttr",
    )?;
    let attrs = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.hasAttr",
    )?;
    Ok(Value::Bool(
        attrs.get(args.eval.symbols.intern(name)).is_some(),
    ))
}

fn intersect_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let left = args.attrs(
        0,
        "while evaluating the first argument passed to builtins.intersectAttrs",
    )?;
    let right = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.intersectAttrs",
    )?;
    let left = args.eval.all(left);
    let all = args.eval.all(right);
    let kept: Vec<Attr<'a>> = if left.len() < all.len() {
        left.iter()
            .filter_map(|attr| right.get(attr.name).copied())
            .collect()
    } else {
        all.iter()
            .filter(|attr| left.binary_search_by_key(&attr.name, |a| a.name).is_ok())
            .copied()
            .collect()
    };
    Ok(args.eval.alloc_attrs(kept))
}

fn list_to_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let list = args.list(
        0,
        "while evaluating the argument passed to builtins.listToAttrs",
    )?;
    let mut seen = FxHashSet::with_capacity_and_hasher(list.len(), FxBuildHasher);
    let mut attrs = Vec::with_capacity(list.len());
    for item in list {
        let item = eval.force_at(*item, args.pos)?;
        let item = eval.expect_attrs(
            item,
            args.pos,
            "while evaluating an element of the list passed to builtins.listToAttrs",
        )?;
        let field = |name: Symbol| {
            item.get(name).ok_or_else(|| {
                Error::eval(
                    args.pos,
                    format!("attribute '{}' missing", eval.symbols.show(name)),
                )
                .traced(args.pos, "in a {name=...; value=...;} pair")
            })
        };
        let name = field(eval.known.name)?;
        let name = eval.force_at(name.value, name.pos)?;
        let name = eval.expect_plain_str(
            name,
            args.pos,
            "while evaluating the `name` attribute of an element of the list passed to builtins.listToAttrs",
        )?;
        let name = eval.symbols.intern(name);
        if seen.insert(name) {
            let value = field(eval.known.value)?;
            attrs.push(Attr { name, ..*value });
        }
    }
    Ok(eval.alloc_attrs(attrs))
}

fn map_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let attrs = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.mapAttrs",
    )?;
    let fun = &*eval.arena.alloc(args.slot(0));
    let mapped = eval.all(attrs).iter().map(|attr| Attr {
        name: attr.name,
        pos: Pos::NONE,
        value: eval.lazy(State::MapAttr(fun, attr)),
    });
    Ok(Value::Attrs(Attrs::from_sorted(
        eval.arena,
        eval.arena.alloc_slice_fill_iter(mapped),
    )))
}

fn remove_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let attrs = args.attrs(
        0,
        "while evaluating the first argument passed to builtins.removeAttrs",
    )?;
    let mut removed = FxHashSet::default();
    for name in args.list(
        1,
        "while evaluating the second argument passed to builtins.removeAttrs",
    )? {
        let name = eval.force_at(*name, args.pos)?;
        let name = eval.expect_plain_str(
            name,
            args.pos,
            "while evaluating the values of the second argument passed to builtins.removeAttrs",
        )?;
        removed.insert(eval.symbols.intern(name));
    }
    if removed.is_empty() {
        return args.value(0);
    }
    Ok(eval.alloc_attrs(
        eval.all(attrs)
            .iter()
            .filter(|attr| !removed.contains(&attr.name))
            .copied()
            .collect(),
    ))
}

fn unsafe_get_attr_pos<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.unsafeGetAttrPos",
    )?;
    let attrs = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.unsafeGetAttrPos",
    )?;
    Ok(attrs
        .get(args.eval.symbols.intern(name))
        .map_or(Value::Null, |attr| args.eval.position(attr.pos)))
}

fn zip_attrs_with<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    args.function(
        0,
        "while evaluating the first argument passed to builtins.zipAttrsWith",
    )?;
    let mut groups: BTreeMap<Symbol, Vec<Slot<'a>>> = BTreeMap::new();
    for item in args.list(
        1,
        "while evaluating the second argument passed to builtins.zipAttrsWith",
    )? {
        let item = eval.force_at(*item, args.pos)?;
        let attrs = eval.expect_attrs(
            item,
            args.pos,
            "while evaluating a value of the list passed as second argument to builtins.zipAttrsWith",
        )?;
        for attr in eval.all(attrs) {
            groups.entry(attr.name).or_default().push(attr.value);
        }
    }
    Ok(eval.attrs_of(groups.into_iter().map(|(name, values)| {
        let shown = eval.wrap_str(eval.symbols.name(name), &[]);
        let values = eval.alloc_list(values);
        (
            name,
            eval.defer(args.slot(0), &[shown.into(), values.into()]),
        )
    })))
}
