use super::{Args, prims};
use crate::{error::Result, value::Value};

prims! {
    "isAttrs" / 1 => is_attrs,
    "isBool" / 1 => is_bool,
    "isFloat" / 1 => is_float,
    "isFunction" / 1 => is_function,
    "isInt" / 1 => is_int,
    "isList" / 1 => is_list,
    "isNull" / 1 => is_null,
    "isPath" / 1 => is_path,
    "isString" / 1 => is_string,
    "typeOf" / 1 => type_of,
}

fn type_of<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(args.eval.alloc_str(args.value(0)?.type_name().as_bytes()))
}

fn is_attrs<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Attrs(_))))
}

fn is_bool<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Bool(_))))
}

fn is_float<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Float(_))))
}

fn is_function<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(
        args.value(0)?,
        Value::Lambda(_) | Value::Prim(_)
    )))
}

fn is_int<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Int(_))))
}

fn is_list<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::List(_))))
}

fn is_null<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Null)))
}

fn is_path<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Path(_))))
}

fn is_string<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    Ok(Value::Bool(matches!(args.value(0)?, Value::Str(_))))
}
