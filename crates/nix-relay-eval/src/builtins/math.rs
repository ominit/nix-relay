use super::{Args, prims};
use crate::{
    error::{Error, Result},
    ir::Arithmetic,
    value::Value,
};

prims! {
    "add" / 2 => add,
    "bitAnd" / 2 => bit_and,
    "bitOr" / 2 => bit_or,
    "bitXor" / 2 => bit_xor,
    "ceil" / 1 => ceil,
    "div" / 2 => div,
    "floor" / 1 => floor,
    "lessThan" / 2 => less_than,
    "mul" / 2 => mul,
    "sub" / 2 => sub,
}

fn number<'a>(args: &Args<'_, 'a>, index: usize) -> Result<f64> {
    let value = args.value(index)?;
    crate::eval::as_float(value).ok_or_else(|| args.eval.expected(value, "a float", args.pos))
}

fn add<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    if let (Value::Int(left), Value::Int(right)) = (args.value(0)?, args.value(1)?) {
        return left.checked_add(right).map(Value::Int).ok_or_else(|| {
            Error::eval(
                args.pos,
                format!("integer overflow in adding {left} + {right}"),
            )
        });
    }
    Ok(Value::Float(number(args, 0)? + number(args, 1)?))
}

fn arithmetic<'a>(args: &Args<'_, 'a>, op: Arithmetic) -> Result<Value<'a>> {
    args.eval
        .arithmetic(args.pos, op, args.value(0)?, args.value(1)?)
}

fn sub<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    arithmetic(args, Arithmetic::Sub)
}

fn mul<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    arithmetic(args, Arithmetic::Mul)
}

fn div<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    arithmetic(args, Arithmetic::Div)
}

fn less_than<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    arithmetic(args, Arithmetic::Less)
}

fn bits<'a>(args: &Args<'_, 'a>, name: &str, op: fn(i64, i64) -> i64) -> Result<Value<'a>> {
    let left = args.int(
        0,
        &format!("while evaluating the first argument passed to builtins.{name}"),
    )?;
    let right = args.int(
        1,
        &format!("while evaluating the second argument passed to builtins.{name}"),
    )?;
    Ok(Value::Int(op(left, right)))
}

fn bit_and<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    bits(args, "bitAnd", |left, right| left & right)
}

fn bit_or<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    bits(args, "bitOr", |left, right| left | right)
}

fn bit_xor<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    bits(args, "bitXor", |left, right| left ^ right)
}

fn rounded<'a>(args: &Args<'_, 'a>, name: &str, round: fn(f64) -> f64) -> Result<Value<'a>> {
    if let Value::Int(int) = args.value(0)? {
        return Ok(Value::Int(int));
    }
    let float = number(args, 0)?;
    format!("{:.0}", round(float))
        .parse()
        .ok()
        .map(Value::Int)
        .ok_or_else(|| {
            Error::eval(
                args.pos,
                format!(
                    "NixFloat argument {} is not in the range of NixInt (builtins.{name})",
                    crate::print::general(float)
                ),
            )
        })
}

fn ceil<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    rounded(args, "ceil", f64::ceil)
}

fn floor<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    rounded(args, "floor", f64::floor)
}
