use nix_relay_store::drv::placeholder;

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    value::{Context, Single, Value},
};

prims! {
    "derivationStrict" / 1 => derivation_strict,
    "outputOf" / 2 => output_of,
    "placeholder" / 1 => output_placeholder,
}

fn derivation_strict<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let attrs = args.attrs(
        0,
        "while evaluating the argument passed to builtins.derivationStrict",
    )?;
    args.eval.derivation_strict(attrs, args.pos)
}

fn output_placeholder<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let output = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.placeholder",
    )?;
    Ok(args
        .eval
        .alloc_str(placeholder(&String::from_utf8_lossy(output)).as_bytes()))
}

fn output_of<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let doing = "while evaluating the first argument to builtins.outputOf";
    let mut contexts = crate::eval::Contexts::new();
    let text = args.eval.coerce_slot(
        args.slot(0),
        crate::eval::Coerce::PLAIN,
        &mut contexts,
        args.pos,
        doing,
    )?;
    contexts.sort_unstable();
    contexts.dedup();
    let wrong = |problem: &str| {
        Err(Error::eval(
            args.pos,
            format!("string '{}' {problem}", String::from_utf8_lossy(text)),
        )
        .traced(args.pos, doing))
    };
    let drv = match contexts.as_slice() {
        [Context::Path(path)] => &*args.eval.arena.alloc(Single::Path(path)),
        [Context::Output(drv, output)] => &*args.eval.arena.alloc(Single::Output(drv, output)),
        [Context::DrvClosure(_)] => {
            return wrong(
                "has a context which refers to a complete source and binary closure. This is not supported at this time",
            );
        }
        [] => return wrong("has no context"),
        _ => return wrong("has multiple entries in its context. It should only have exactly one"),
    };
    let output = args.plain_str(
        1,
        "while evaluating the second argument to builtins.outputOf",
    )?;
    args.eval.output_of(drv, output, args.pos)
}
