use toml::de::{DeTable, DeValue};

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    eval::Eval,
    pos::Pos,
    value::Value,
};

prims! {
    "fromTOML" / 1 => from_toml,
}

fn from_toml<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let text = args.plain_str(
        0,
        "while evaluating the argument passed to builtins.fromTOML",
    )?;
    let text = std::str::from_utf8(text)
        .map_err(|error| Error::eval(args.pos, format!("while parsing TOML: {error}")))?;
    let table = DeTable::parse(text)
        .map_err(|error| Error::eval(args.pos, format!("while parsing TOML: {error}")))?;
    check_version(text, args.pos)?;
    convert(args.eval, DeValue::Table(table.into_inner()), args.pos)
}

fn convert<'a>(eval: &Eval<'a>, value: DeValue<'_>, pos: Pos) -> Result<Value<'a>> {
    Ok(match value {
        DeValue::String(text) => eval.alloc_str(super::without_null(&text, pos)?),
        DeValue::Integer(int) => {
            let value = i64::from_str_radix(int.as_str(), int.radix())
                .map_err(|error| Error::eval(pos, format!("while parsing TOML: {error}")))?;
            Value::Int(value)
        }
        DeValue::Float(float) => {
            let value = float
                .as_str()
                .parse::<f64>()
                .map_err(|error| Error::eval(pos, format!("while parsing TOML: {error}")))?;
            if value.is_infinite() && !float.as_str().ends_with("inf") {
                return Err(Error::eval(
                    pos,
                    "while parsing TOML: floating point overflow",
                ));
            }
            Value::Float(value)
        }
        DeValue::Boolean(boolean) => Value::Bool(boolean),
        DeValue::Datetime(_) => {
            return Err(Error::eval(
                pos,
                "while parsing TOML: dates and times cannot be represented as Nix values",
            ));
        }
        DeValue::Array(array) => {
            let mut items = Vec::with_capacity(array.len());
            for item in array {
                items.push(convert(eval, item.into_inner(), pos)?.into());
            }
            eval.alloc_list(items)
        }
        DeValue::Table(table) => {
            let mut attrs = Vec::with_capacity(table.len());
            for (name, item) in table {
                let name = eval
                    .symbols
                    .intern(super::without_null(name.get_ref(), pos)?);
                attrs.push((name, convert(eval, item.into_inner(), pos)?.into()));
            }
            eval.attrs_of(attrs)
        }
    })
}

fn check_version(text: &str, pos: Pos) -> Result<()> {
    use toml_parser::lexer::TokenKind;

    let mut containers = Vec::new();
    let mut comma = false;
    for token in toml_parser::Source::new(text).lex() {
        let kind = token.kind();
        match kind {
            TokenKind::Whitespace => continue,
            TokenKind::LeftCurlyBracket | TokenKind::LeftSquareBracket => containers.push(kind),
            TokenKind::RightCurlyBracket | TokenKind::RightSquareBracket => {
                if comma && kind == TokenKind::RightCurlyBracket {
                    return Err(Error::eval(
                        pos,
                        "while parsing TOML: trailing comma in inline table",
                    ));
                }
                containers.pop();
            }
            TokenKind::Newline | TokenKind::Comment => {
                if containers.last() == Some(&TokenKind::LeftCurlyBracket) {
                    return Err(Error::eval(
                        pos,
                        "while parsing TOML: newline in inline table",
                    ));
                }
            }
            TokenKind::BasicString | TokenKind::MlBasicString => {
                let span = token.span();
                let mut bytes = text
                    .get(span.start()..span.end())
                    .unwrap_or_default()
                    .bytes();
                while let Some(byte) = bytes.next() {
                    if byte == b'\\' && matches!(bytes.next(), Some(b'e' | b'x')) {
                        return Err(Error::eval(
                            pos,
                            "while parsing TOML: invalid escape in string",
                        ));
                    }
                }
            }
            TokenKind::LiteralString
            | TokenKind::MlLiteralString
            | TokenKind::Eof
            | TokenKind::Atom
            | TokenKind::Comma
            | TokenKind::Dot
            | TokenKind::Equals => {}
        }
        comma = kind == TokenKind::Comma;
    }
    Ok(())
}
