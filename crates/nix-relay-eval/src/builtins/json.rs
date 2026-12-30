use std::collections::BTreeMap;

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    eval::Eval,
    pos::Pos,
    value::Value,
};

prims! {
    "toJSON" / 1 => to_json,
    "fromJSON" / 1 => from_json,
}

fn to_json<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut out = Vec::new();
    let mut contexts = Vec::new();
    args.eval
        .write_json(&mut out, args.value(0)?, &mut contexts, args.pos, true)?;
    Ok(args
        .eval
        .alloc_str_with(&out, args.eval.alloc_contexts(contexts)))
}

fn from_json<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let text = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.fromJSON",
    )?;
    let mut parser = Parser {
        input: text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text),
        eval: args.eval,
        pos: args.pos,
    };
    let value = parser.value()?;
    parser.skip_space();
    if !parser.input.is_empty() {
        return Err(Error::eval(
            args.pos,
            "trailing characters after JSON value",
        ));
    }
    Ok(value)
}

struct Parser<'e, 'a> {
    input: &'a [u8],
    eval: &'e Eval<'a>,
    pos: Pos,
}

impl<'a> Parser<'_, 'a> {
    fn skip_space(&mut self) {
        while let [b' ' | b'\r' | b'\t' | b'\n', rest @ ..] = self.input {
            self.input = rest;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.skip_space();
        if let Some(rest) = self.input.strip_prefix(&[byte]) {
            self.input = rest;
            return true;
        }
        false
    }

    fn require(&mut self, byte: u8) -> Result<()> {
        if self.eat(byte) {
            return Ok(());
        }
        Err(Error::eval(
            self.pos,
            format!(
                "expected '{}' while decoding a JSON string",
                char::from(byte)
            ),
        ))
    }

    fn value(&mut self) -> Result<Value<'a>> {
        let _depth = self.eval.enter_call(self.pos)?;
        if self.eat(b'{') {
            let mut attrs = BTreeMap::new();
            if !self.eat(b'}') {
                loop {
                    let mut keys =
                        serde_json::Deserializer::from_slice(self.input).into_iter::<String>();
                    let key = keys
                        .next()
                        .ok_or_else(|| Error::eval(self.pos, "missing JSON object key"))?
                        .map_err(|error| Error::eval(self.pos, error.to_string()))?;
                    self.input = self.input.get(keys.byte_offset()..).unwrap_or_default();
                    let name = self
                        .eval
                        .symbols
                        .intern(super::without_null(&key, self.pos)?);
                    self.require(b':')?;
                    attrs.insert(name, self.value()?.into());
                    if self.eat(b'}') {
                        break;
                    }
                    self.require(b',')?;
                }
            }
            return Ok(self.eval.attrs_of(attrs));
        }
        if self.eat(b'[') {
            let mut items = Vec::new();
            if !self.eat(b']') {
                loop {
                    items.push(self.value()?.into());
                    if self.eat(b']') {
                        break;
                    }
                    self.require(b',')?;
                }
            }
            return Ok(self.eval.alloc_list(items));
        }
        let mut values =
            serde_json::Deserializer::from_slice(self.input).into_iter::<serde_json::Value>();
        let scalar = values
            .next()
            .ok_or_else(|| Error::eval(self.pos, "missing JSON value"))?
            .map_err(|error| {
                Error::eval(self.pos, format!("while decoding a JSON string: {error}"))
            })?;
        let (token, rest) = self.input.split_at(values.byte_offset());
        self.input = rest;
        Ok(match scalar {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(boolean) => Value::Bool(boolean),
            serde_json::Value::String(text) => {
                self.eval.alloc_str(super::without_null(&text, self.pos)?)
            }
            serde_json::Value::Number(number) => {
                if token == b"-0" {
                    Value::Int(0)
                } else if let Some(int) = number.as_i64() {
                    Value::Int(int)
                } else if let Some(unsigned) = number.as_u64() {
                    return Err(Error::eval(
                        self.pos,
                        format!("unsigned json number {unsigned} outside of Nix integer range"),
                    ));
                } else {
                    Value::Float(
                        number
                            .as_f64()
                            .ok_or_else(|| Error::eval(self.pos, "invalid JSON number"))?,
                    )
                }
            }
            serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
                return Err(Error::eval(self.pos, "expected JSON scalar"));
            }
        })
    }
}
