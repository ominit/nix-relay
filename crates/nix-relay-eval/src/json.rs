use crate::{
    error::{Context as _, Error, Result},
    eval::{Coerce, Contexts, Eval},
    pos::Pos,
    value::{Slot, State, Value},
};

mod float;

pub(crate) fn quote(out: &mut Vec<u8>, text: &[u8], pos: Pos) -> Result<()> {
    let text = std::str::from_utf8(text).map_err(|error| {
        let index = error.valid_up_to();
        let message = match error.error_len() {
            Some(len) => {
                let index = if matches!(text.get(index), Some(0xc2..=0xf4)) {
                    index + len
                } else {
                    index
                };
                let byte = text.get(index).copied().unwrap_or_default();
                format!("invalid UTF-8 byte at index {index}: 0x{byte:02X}")
            }
            None => {
                let byte = text.last().copied().unwrap_or_default();
                format!("incomplete UTF-8 string; last byte: 0x{byte:02X}")
            }
        };
        Error::eval(
            pos,
            format!("JSON serialization error: [json.exception.type_error.316] {message}"),
        )
    })?;
    serde_json::to_writer(out, text).map_err(|error| Error::eval(pos, error.to_string()))
}

impl<'a> Eval<'a> {
    pub fn write_json(
        &self,
        out: &mut Vec<u8>,
        value: Value<'a>,
        contexts: &mut Contexts<'a>,
        pos: Pos,
        copy_paths: bool,
    ) -> Result<()> {
        Json {
            eval: self,
            out,
            contexts,
            strict: true,
            copy_paths,
        }
        .value(value, pos)
    }

    pub fn print_json(&self, value: Value<'a>, strict: bool) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        Json {
            eval: self,
            out: &mut out,
            contexts: &mut Vec::new(),
            strict,
            copy_paths: true,
        }
        .value(value, Pos::NONE)?;
        Ok(out)
    }
}

struct Json<'e, 'a> {
    eval: &'e Eval<'a>,
    out: &'e mut Vec<u8>,
    contexts: &'e mut Contexts<'a>,
    strict: bool,
    copy_paths: bool,
}

impl<'a> Json<'_, 'a> {
    fn slot(&mut self, slot: Slot<'a>, pos: Pos) -> Result<()> {
        if !self.strict
            && let Slot::Lazy(thunk) = slot
            && !matches!(thunk.get(), State::Done(_))
        {
            return Err(Error::eval(pos, "cannot convert a thunk to JSON"));
        }
        self.value(self.eval.force_at(slot, pos)?, pos)
    }

    fn value(&mut self, value: Value<'a>, pos: Pos) -> Result<()> {
        let eval = self.eval;
        let _depth = eval.enter_call(pos)?;
        let (value, through_string) = eval.peel(value, pos)?;
        if through_string && !matches!(value, Value::Str(_) | Value::Path(_)) {
            let verb = if matches!(value, Value::Attrs(_)) {
                "must"
            } else {
                "should"
            };
            return Err(Error::eval(
                pos,
                format!(
                    "`__toString` {verb} return a string, but got {}: {}",
                    value.describe(),
                    eval.show(value)
                ),
            ));
        }
        match value {
            Value::Null => self.out.extend_from_slice(b"null"),
            Value::Bool(true) => self.out.extend_from_slice(b"true"),
            Value::Bool(false) => self.out.extend_from_slice(b"false"),
            Value::Int(number) => self.out.extend_from_slice(number.to_string().as_bytes()),
            Value::Float(number) => self.out.extend_from_slice(float::format(number).as_bytes()),
            Value::Str(_) | Value::Path(_) => {
                let how = if self.copy_paths && !through_string {
                    Coerce::INTERPOLATE
                } else {
                    Coerce::PLAIN
                };
                let text = eval.coerce(value, how, self.contexts, pos, "while encoding JSON")?;
                quote(self.out, text, pos)?;
            }
            Value::List(list) => {
                self.out.push(b'[');
                for (i, &item) in list.0.iter().enumerate() {
                    if i > 0 {
                        self.out.push(b',');
                    }
                    self.slot(item, pos).trace(pos, || {
                        format!("while evaluating list element at index {i}")
                    })?;
                }
                self.out.push(b']');
            }
            Value::Attrs(attrs) => {
                self.out.push(b'{');
                for (i, attr) in eval.sorted(attrs).into_iter().enumerate() {
                    if i > 0 {
                        self.out.push(b',');
                    }
                    quote(self.out, eval.symbols.name(attr.name), attr.pos)?;
                    self.out.push(b':');
                    self.slot(attr.value, attr.pos).trace(attr.pos, || {
                        format!(
                            "while evaluating attribute '{}'",
                            eval.symbols.show(attr.name)
                        )
                    })?;
                }
                self.out.push(b'}');
            }
            Value::Lambda(_) | Value::Prim(_) => {
                return Err(Error::eval(
                    pos,
                    format!("cannot convert {} to JSON", value.describe()),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
