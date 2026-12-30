use std::collections::BTreeMap;

use nix_relay_store::hash::NIX32;

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    eval::{Coerce, Contexts},
    path,
    value::{Context, Single, Slot, Value},
};

prims! {
    "hasContext" / 1 => has_context,
    "getContext" / 1 => get_context,
    "appendContext" / 2 => append_context,
    "unsafeDiscardStringContext" / 1 => discard_context,
    "unsafeDiscardOutputDependency" / 1 => discard_output_dependency,
    "addDrvOutputDependencies" / 1 => add_drv_output_dependencies,
}

fn has_context<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let s = args.str(
        0,
        "while evaluating the argument passed to builtins.hasContext",
    )?;
    Ok(Value::Bool(!s.context.is_empty()))
}

#[derive(Default)]
struct Dependencies<'a> {
    path: bool,
    all_outputs: bool,
    outputs: Vec<Slot<'a>>,
}

fn get_context<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let s = args.str(
        0,
        "while evaluating the argument passed to builtins.getContext",
    )?;
    let eval = args.eval;
    let mut paths = BTreeMap::<_, Dependencies<'a>>::new();
    for &dep in s.context {
        match dep {
            Context::Path(path) => paths.entry(path).or_default().path = true,
            Context::DrvClosure(path) => paths.entry(path).or_default().all_outputs = true,
            Context::Output(Single::Path(path), output) => {
                paths
                    .entry(*path)
                    .or_default()
                    .outputs
                    .push(eval.wrap_str(output, &[]).into());
            }
            Context::Output(Single::Output(..), _) => {
                return Err(Error::eval(
                    args.pos,
                    "cannot resolve a dynamic derivation output",
                ));
            }
        }
    }
    let all_outputs = eval.symbols.intern(b"allOutputs");
    Ok(eval.attrs_of(paths.into_iter().map(|(path, deps)| {
        let mut fields = Vec::with_capacity(3);
        if deps.path {
            fields.push((eval.known.path, Value::Bool(true).into()));
        }
        if deps.all_outputs {
            fields.push((all_outputs, Value::Bool(true).into()));
        }
        if !deps.outputs.is_empty() {
            fields.push((eval.known.outputs, eval.alloc_list(deps.outputs).into()));
        }
        (eval.symbols.intern(path), eval.attrs_of(fields).into())
    })))
}

fn valid_store_path(path: &[u8]) -> bool {
    let Some((hash, [b'-', name @ ..])) = path
        .strip_prefix(b"/nix/store/")
        .and_then(|s| s.split_at_checked(32))
    else {
        return false;
    };
    hash.iter().all(|b| NIX32.contains(b))
        && (1..=211).contains(&name.len())
        && !matches!(name, b"." | b"..")
        && !name.starts_with(b".-")
        && !name.starts_with(b"..-")
        && name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"+-._?=".contains(b))
}

fn append_context<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let s = args.str(
        0,
        "while evaluating the first argument passed to builtins.appendContext",
    )?;
    let paths = args.attrs(
        1,
        "while evaluating the second argument passed to builtins.appendContext",
    )?;
    let eval = args.eval;
    let mut context = s.context.to_vec();
    for attr in eval.all(paths) {
        let key = eval.symbols.name(attr.name);
        let canonical = path::canonical(key);
        if !key.starts_with(b"/") || !valid_store_path(&canonical) {
            return Err(Error::eval(
                attr.pos,
                format!(
                    "context key '{}' is not a store path",
                    eval.symbols.show(attr.name)
                ),
            ));
        }
        let path = if canonical == key {
            key
        } else {
            eval.arena.alloc_slice_copy(&canonical)
        };
        let deps = eval.expect_attrs(
            eval.force_at(attr.value, attr.pos)?,
            attr.pos,
            "while evaluating the value of a string context",
        )?;
        let enabled = |field, doing| {
            let Some(attr) = deps.get(field) else {
                return Ok(false);
            };
            eval.expect_bool(eval.force_at(attr.value, attr.pos)?, attr.pos, doing)
        };
        let check_drv = |kind: &str| {
            if !path.ends_with(b".drv") {
                return Err(Error::eval(
                    attr.pos,
                    format!(
                        "tried to add {kind} context of {}, which is not a derivation, to a string",
                        eval.symbols.show(attr.name)
                    ),
                ));
            }
            Ok(())
        };
        if enabled(
            eval.known.path,
            "while evaluating the `path` attribute of a string context",
        )? {
            context.push(Context::Path(path));
        }
        if enabled(
            eval.symbols.intern(b"allOutputs"),
            "while evaluating the `allOutputs` attribute of a string context",
        )? {
            check_drv("all-outputs")?;
            context.push(Context::DrvClosure(path));
        }
        if let Some(outputs) = deps.get(eval.known.outputs) {
            let names = eval.expect_list(
                eval.force_at(outputs.value, outputs.pos)?,
                outputs.pos,
                "while evaluating the `outputs` attribute of a string context",
            )?;
            if !names.is_empty() {
                check_drv("derivation output")?;
                let drv = eval.arena.alloc(Single::Path(path));
                for name in names {
                    let output = eval.expect_plain_str(
                        eval.force_at(*name, outputs.pos)?,
                        outputs.pos,
                        "while evaluating an output name within a string context",
                    )?;
                    context.push(Context::Output(drv, output));
                }
            }
        }
    }
    Ok(eval.wrap_str(s.text, eval.alloc_contexts(context)))
}

fn coerce<'a>(args: &Args<'_, 'a>, doing: &str) -> Result<(&'a [u8], Contexts<'a>)> {
    let mut context = Vec::new();
    let text = args.eval.coerce_slot(
        args.slot(0),
        Coerce::INTERPOLATE,
        &mut context,
        args.pos,
        doing,
    )?;
    Ok((text, context))
}

fn discard_context<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let (text, _) = coerce(
        args,
        "while evaluating the argument passed to builtins.unsafeDiscardStringContext",
    )?;
    Ok(args.eval.wrap_str(text, &[]))
}

fn discard_output_dependency<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let (text, mut context) = coerce(
        args,
        "while evaluating the argument passed to builtins.unsafeDiscardOutputDependency",
    )?;
    for dep in &mut context {
        if let Context::DrvClosure(path) = dep {
            *dep = Context::Path(path);
        }
    }
    Ok(args.eval.wrap_str(text, args.eval.alloc_contexts(context)))
}

fn add_drv_output_dependencies<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let (text, mut context) = coerce(
        args,
        "while evaluating the argument passed to builtins.addDrvOutputDependencies",
    )?;
    let [dep] = context.as_mut_slice() else {
        return Err(Error::eval(
            args.pos,
            format!(
                "context of string '{}' must have exactly one element, but has {}",
                String::from_utf8_lossy(text),
                context.len()
            ),
        ));
    };
    match dep {
        Context::Path(path) => {
            if !path.ends_with(b".drv") {
                return Err(Error::eval(
                    args.pos,
                    format!(
                        "path '{}' is not a derivation",
                        String::from_utf8_lossy(path)
                    ),
                ));
            }
            *dep = Context::DrvClosure(path);
        }
        Context::Output(_, output) => {
            return Err(Error::eval(
                args.pos,
                format!(
                    "`addDrvOutputDependencies` can only act on derivations, not on a derivation output such as '{}'",
                    String::from_utf8_lossy(output)
                ),
            ));
        }
        Context::DrvClosure(_) => {}
    }
    Ok(args.eval.wrap_str(text, args.eval.alloc_contexts(context)))
}
