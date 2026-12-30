use super::{Args, prims};
use crate::{
    error::{Error, Result},
    eval::Coerce,
    path,
    value::Value,
};

prims! {
    "baseNameOf" / 1 => base_name_of,
    "concatStringsSep" / 2 => concat_strings_sep,
    "dirOf" / 1 => dir_of,
    "replaceStrings" / 3 => replace_strings,
    "stringLength" / 1 => string_length,
    "substring" / 3 => substring,
    "toString" / 1 => to_string,
}

fn to_string<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut context = Vec::new();
    let text = args.eval.coerce_slot(
        args.slot(0),
        Coerce::TO_STRING,
        &mut context,
        args.pos,
        "while evaluating the first argument passed to builtins.toString",
    )?;
    Ok(args.eval.wrap_str(text, args.eval.alloc_contexts(context)))
}

fn substring<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let start = args.int(
        0,
        "while evaluating the first argument (the start offset) passed to builtins.substring",
    )?;
    if start < 0 {
        return Err(Error::eval(
            args.pos,
            "negative start position in 'substring'",
        ));
    }
    let len = args.int(
        1,
        "while evaluating the second argument (the substring length) passed to builtins.substring",
    )?;
    let value = args.value(2)?;
    let (text, context) = if let Value::Str(s) = value {
        (s.text, s.context)
    } else {
        let mut context = Vec::new();
        let text = args.eval.coerce(
            value,
            Coerce::INTERPOLATE,
            &mut context,
            args.pos,
            "while evaluating the third argument (the string) passed to builtins.substring",
        )?;
        (text, args.eval.alloc_contexts(context))
    };
    let tail = text
        .get(usize::try_from(start).unwrap_or(usize::MAX)..)
        .unwrap_or_default();
    let part = tail
        .get(..usize::try_from(len).unwrap_or(usize::MAX))
        .unwrap_or(tail);
    Ok(args.eval.wrap_str(part, context))
}

fn string_length<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let text = args.eval.coerce_slot(
        args.slot(0),
        Coerce::INTERPOLATE,
        &mut Vec::new(),
        args.pos,
        "while evaluating the argument passed to builtins.stringLength",
    )?;
    Ok(Value::Int(i64::try_from(text.len()).unwrap_or(i64::MAX)))
}

fn concat_strings_sep<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let sep = args.str(
        0,
        "while evaluating the first argument (the separator string) passed to builtins.concatStringsSep",
    )?;
    let items = args.list(
        1,
        "while evaluating the second argument (the list of strings to concat) passed to builtins.concatStringsSep",
    )?;
    let mut context = sep.context.to_vec();
    let mut text = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i != 0 {
            text.extend_from_slice(sep.text);
        }
        text.extend_from_slice(args.eval.coerce_slot(
            *item,
            Coerce::INTERPOLATE,
            &mut context,
            args.pos,
            "while evaluating one element of the list of strings to concat passed to builtins.concatStringsSep",
        )?);
    }
    Ok(args
        .eval
        .alloc_str_with(&text, args.eval.alloc_contexts(context)))
}

fn replace_strings<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let from = args.list(
        0,
        "while evaluating the first argument passed to builtins.replaceStrings",
    )?;
    let to = args.list(
        1,
        "while evaluating the second argument passed to builtins.replaceStrings",
    )?;
    if from.len() != to.len() {
        return Err(Error::eval(
            args.pos,
            "'from' and 'to' arguments passed to builtins.replaceStrings have different lengths",
        ));
    }
    let mut replacements = Vec::with_capacity(from.len());
    for (&pattern, &replacement) in from.iter().zip(to) {
        let pattern = args.eval.expect_str(
            args.eval.force_at(pattern, args.pos)?,
            args.pos,
            "while evaluating one of the strings to replace passed to builtins.replaceStrings",
        )?;
        replacements.push((pattern.text, replacement, None));
    }
    let input = args.str(
        2,
        "while evaluating the third argument passed to builtins.replaceStrings",
    )?;
    let mut context = input.context.to_vec();
    let mut text = Vec::with_capacity(input.text.len());
    let mut rest = input.text;
    loop {
        if let Some((pattern, slot, cached)) = replacements
            .iter_mut()
            .find(|(pat, ..)| rest.starts_with(pat))
        {
            let replacement = if let Some(bytes) = *cached {
                bytes
            } else {
                let value = args.eval.expect_str(
                    args.eval.force_at(*slot, args.pos)?,
                    args.pos,
                    "while evaluating one of the replacement strings passed to builtins.replaceStrings",
                )?;
                context.extend_from_slice(value.context);
                *cached = Some(value.text);
                value.text
            };
            text.extend_from_slice(replacement);
            if !pattern.is_empty() {
                rest = rest.get(pattern.len()..).unwrap_or_default();
                continue;
            }
        }
        let Some((&byte, tail)) = rest.split_first() else {
            break;
        };
        text.push(byte);
        rest = tail;
    }
    Ok(args
        .eval
        .alloc_str_with(&text, args.eval.alloc_contexts(context)))
}

fn base_name_of<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut context = Vec::new();
    let text = args.eval.coerce_slot(
        args.slot(0),
        Coerce::PLAIN,
        &mut context,
        args.pos,
        "while evaluating the first argument passed to builtins.baseNameOf",
    )?;
    Ok(args
        .eval
        .wrap_str(path::base_name(text), args.eval.alloc_contexts(context)))
}

fn dir_of<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let value = args.value(0)?;
    if let Value::Path(file) = value {
        return Ok(args.eval.alloc_path(path::parent(&path::canonical(file.0))));
    }
    let mut context = Vec::new();
    let text = args.eval.coerce(
        value,
        Coerce::PLAIN,
        &mut context,
        args.pos,
        "while evaluating the first argument passed to 'builtins.dirOf'",
    )?;
    let dir = if text.contains(&b'/') {
        path::parent(text)
    } else {
        b"."
    };
    Ok(args.eval.wrap_str(dir, args.eval.alloc_contexts(context)))
}
