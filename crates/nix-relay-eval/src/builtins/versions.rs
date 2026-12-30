use super::{Args, prims};
use crate::{error::Result, value::Value};

prims! {
    "compareVersions" / 2 => compare_versions,
    "parseDrvName" / 1 => parse_drv_name,
    "splitVersion" / 1 => split_version,
}

fn components(version: &[u8]) -> impl Iterator<Item = &[u8]> {
    version
        .split(|c| matches!(c, b'.' | b'-'))
        .flat_map(|part| part.chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit()))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Component<'a> {
    Pre,
    Text(&'a [u8]),
    Number(i32),
}

fn component(bytes: &[u8]) -> Component<'_> {
    if bytes == b"pre" {
        Component::Pre
    } else if let Ok(text) = str::from_utf8(bytes)
        && let Ok(number) = text.parse()
    {
        Component::Number(number)
    } else {
        Component::Text(bytes)
    }
}

fn compare_versions<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut left = components(args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.compareVersions",
    )?);
    let mut right = components(args.plain_str(
        1,
        "while evaluating the second argument passed to builtins.compareVersions",
    )?);
    loop {
        let pair = (left.next(), right.next());
        if pair == (None, None) {
            return Ok(Value::Int(0));
        }
        let order =
            component(pair.0.unwrap_or_default()).cmp(&component(pair.1.unwrap_or_default()));
        if !order.is_eq() {
            return Ok(Value::Int(order as i64));
        }
    }
}

fn split_version<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let version = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.splitVersion",
    )?;
    Ok(args
        .eval
        .alloc_list(components(version).map(|part| args.eval.wrap_str(part, &[]).into())))
}

fn parse_drv_name<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let text = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.parseDrvName",
    )?;
    let (name, version) = text
        .windows(2)
        .position(|pair| matches!(pair, [b'-', c] if !c.is_ascii_alphabetic()))
        .and_then(|at| text.split_at_checked(at))
        .map_or((text, b"".as_slice()), |(name, suffix)| {
            (name, suffix.strip_prefix(b"-").unwrap_or_default())
        });
    Ok(args.eval.attrs_of([
        (args.eval.known.name, args.eval.wrap_str(name, &[]).into()),
        (
            args.eval.symbols.intern(b"version"),
            args.eval.wrap_str(version, &[]).into(),
        ),
    ]))
}
