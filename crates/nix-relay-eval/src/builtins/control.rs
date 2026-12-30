use super::{Args, prims};
use crate::{
    error::{Context as _, Error, Kind, Result},
    eval::{Coerce, Contexts},
    value::{Slot, Value},
};

prims! {
    "abort" / 1 => abort,
    "addErrorContext" / 2 => add_error_context,
    "break" / 1 => identity,
    "deepSeq" / 2 => deep_seq,
    "getEnv" / 1 => get_env,
    "import" / 1 => import,
    "scopedImport" / 2 => scoped_import,
    "seq" / 2 => seq,
    "throw" / 1 => throw,
    "trace" / 2 => trace,
    "traceVerbose" / 2 => trace_verbose,
    "tryEval" / 1 => try_eval,
    "warn" / 2 => warn,
}

fn message(args: &Args<'_, '_>, doing: &str) -> Result<String> {
    let text = args.eval.coerce_slot(
        args.slot(0),
        Coerce::INTERPOLATE,
        &mut Contexts::new(),
        args.pos,
        doing,
    )?;
    Ok(String::from_utf8_lossy(text).into_owned())
}

fn abort<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let message = message(
        args,
        "while evaluating the error message passed to builtins.abort",
    )?;
    Err(Error::new(
        Kind::Abort,
        args.pos,
        format!("evaluation aborted with the following error message: '{message}'"),
    ))
}

fn throw<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let message = message(
        args,
        "while evaluating the error message passed to builtin.throw",
    )?;
    Err(Error::new(Kind::Throw, args.pos, message))
}

fn add_error_context<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let doing = "while evaluating the error message passed to builtins.addErrorContext";
    args.value(1).map_err(|error| {
        let context = message(args, doing)
            .unwrap_or_else(|secondary| format!("{doing}, another error occurred: {secondary}"));
        error.traced(args.pos, context)
    })
}

fn identity<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    args.value(0)
}

fn seq<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    args.value(0)?;
    args.value(1)
}

fn deep_seq<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    args.eval.force_deep(args.slot(0), args.pos)?;
    args.value(1)
}

fn try_eval<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let (success, value) = match args.value(0) {
        Ok(_) => (true, args.slot(0)),
        Err(error) if error.is_catchable() => (false, Slot::Ready(Value::Bool(false))),
        Err(error) => return Err(error),
    };
    Ok(args.eval.attrs_of([
        (args.eval.known.success, Value::Bool(success).into()),
        (args.eval.known.value, value),
    ]))
}

fn trace<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let value = args.value(0)?;
    let shown = if let Value::Str(text) = value {
        String::from_utf8_lossy(text.text).into_owned()
    } else {
        args.eval.show(value)
    };
    args.eval.log(&format!("trace: {shown}"));
    args.value(1)
}

fn trace_verbose<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    args.value(1)
}

fn warn<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let text = args.plain_str(
        0,
        "while evaluating the first argument; the message passed to builtins.warn",
    )?;
    args.eval.log(&format!(
        "evaluation warning: {}",
        String::from_utf8_lossy(text)
    ));
    args.value(1)
}

fn get_env<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.getEnv",
    )?;
    let value = if args.eval.settings.pure {
        Vec::new()
    } else {
        std::env::var_os(std::ffi::OsStr::from_bytes(name))
            .map(OsStringExt::into_vec)
            .unwrap_or_default()
    };
    Ok(args.eval.alloc_str(&value))
}

fn import<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let path = args
        .eval
        .import_path(args.slot(0), args.pos)
        .trace(args.pos, || {
            "while evaluating the argument passed to builtins.import".to_owned()
        })?;
    args.eval.eval_file(&path, args.pos)
}

fn scoped_import<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let scope = args.attrs(
        0,
        "while evaluating the first argument passed to builtins.scopedImport",
    )?;
    let scope = args
        .eval
        .all(scope)
        .iter()
        .map(|attr| (attr.name, attr.value))
        .collect();
    let path = args.eval.import_path(args.slot(1), args.pos)?;
    args.eval.eval_file_scoped(&path, scope, args.pos)
}
