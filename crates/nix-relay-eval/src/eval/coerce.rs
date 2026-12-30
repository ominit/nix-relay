use super::{Error, Eval, Pos, Result, Slot, Value};
use crate::{
    attrs::Attrs,
    error::Context as _,
    path,
    value::{Context, Str},
};

pub type Contexts<'a> = Vec<Context<'a>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Coerce {
    pub more: bool,
    pub copy_paths: bool,
    pub keep_slash: bool,
}

impl Coerce {
    pub const INTERPOLATE: Self = Self {
        more: false,
        copy_paths: true,
        keep_slash: false,
    };
    pub const PLAIN: Self = Self {
        more: false,
        copy_paths: false,
        keep_slash: false,
    };
    pub const TO_STRING: Self = Self {
        more: true,
        copy_paths: false,
        keep_slash: false,
    };
    pub const ENVIRONMENT: Self = Self {
        more: true,
        copy_paths: true,
        keep_slash: false,
    };
}

impl<'a> Eval<'a> {
    pub fn expected(&self, found: Value<'a>, wanted: &str, pos: Pos) -> Box<Error> {
        Error::eval(
            pos,
            format!(
                "expected {wanted} but found {}: {}",
                found.describe(),
                self.show(found)
            ),
        )
    }

    pub fn expect_bool(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<bool> {
        if let Value::Bool(bool) = value {
            return Ok(bool);
        }
        Err(self.expected(value, "a Boolean", pos).traced(pos, doing))
    }

    pub fn expect_int(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<i64> {
        if let Value::Int(int) = value {
            return Ok(int);
        }
        Err(self.expected(value, "an integer", pos).traced(pos, doing))
    }

    pub fn expect_attrs(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<&'a Attrs<'a>> {
        if let Value::Attrs(attrs) = value {
            return Ok(attrs);
        }
        Err(self.expected(value, "a set", pos).traced(pos, doing))
    }

    pub fn expect_list(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<&'a [Slot<'a>]> {
        if let Value::List(list) = value {
            return Ok(list.0);
        }
        Err(self.expected(value, "a list", pos).traced(pos, doing))
    }

    pub fn expect_str(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<&'a Str<'a>> {
        if let Value::Str(str) = value {
            return Ok(str);
        }
        Err(self.expected(value, "a string", pos).traced(pos, doing))
    }

    pub fn expect_plain_str(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<&'a [u8]> {
        let str = self.expect_str(value, pos, doing)?;
        if let Some(context) = str.context.first() {
            return Err(Error::eval(
                pos,
                format!(
                    "the string '{}' is not allowed to refer to a store path (such as '{}')",
                    String::from_utf8_lossy(str.text),
                    String::from_utf8_lossy(&context.encode()),
                ),
            )
            .traced(pos, doing));
        }
        Ok(str.text)
    }

    pub fn expect_function(&self, value: Value<'a>, pos: Pos, doing: &str) -> Result<Value<'a>> {
        let callable = match value {
            Value::Lambda(_) | Value::Prim(_) => true,
            Value::Attrs(attrs) => attrs.get(self.known.functor).is_some(),
            Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Float(_)
            | Value::Str(_)
            | Value::Path(_)
            | Value::List(_) => false,
        };
        if callable {
            return Ok(value);
        }
        Err(self.expected(value, "a function", pos).traced(pos, doing))
    }

    pub fn is_derivation(&self, attrs: &Attrs<'a>) -> Result<bool> {
        let Some(kind) = attrs.value(self.known.r#type) else {
            return Ok(false);
        };
        Ok(matches!(self.force(kind)?, Value::Str(kind) if kind.text == b"derivation"))
    }

    pub(crate) fn peel(&self, mut value: Value<'a>, mut pos: Pos) -> Result<(Value<'a>, bool)> {
        let mut through_string = false;
        let mut depth = self.calls.get();
        while let Value::Attrs(attrs) = value {
            if depth >= super::call::MAX_CALLS {
                return Err(Error::eval(pos, "stack overflow; max-call-depth exceeded"));
            }
            depth += 1;
            if let Some(attr) = attrs.get(self.known.to_string) {
                through_string = true;
                pos = attr.pos;
                value = self
                    .force_at(attr.value, pos)
                    .and_then(|fun| self.call(fun, &[value.into()], pos))
                    .trace(pos, || {
                        "while calling the `__toString` attribute".to_owned()
                    })?;
            } else if let Some(attr) = attrs.get(self.known.out_path) {
                pos = attr.pos;
                value = self.force_at(attr.value, pos)?;
            } else {
                break;
            }
        }
        Ok((value, through_string))
    }

    pub fn coerce(
        &self,
        value: Value<'a>,
        how: Coerce,
        contexts: &mut Contexts<'a>,
        pos: Pos,
        doing: &str,
    ) -> Result<&'a [u8]> {
        let _depth = self.enter_call(pos)?;
        let arena = self.arena;
        let more = |text: &str| -> Result<&'a [u8]> {
            if how.more {
                Ok(arena.alloc_slice_copy(text.as_bytes()))
            } else {
                Err(self.uncoercible(value, pos).traced(pos, doing))
            }
        };
        match value {
            Value::Str(str) => {
                contexts.extend_from_slice(str.context);
                Ok(str.text)
            }
            Value::Path(path) if how.copy_paths => {
                let copied = self.store.copy_path(self, path.0, pos)?;
                contexts.push(Context::Path(copied));
                Ok(copied)
            }
            Value::Path(path) if how.keep_slash => Ok(path::external(path.0)),
            Value::Path(path) => {
                Ok(arena.alloc_slice_copy(&path::canonical(path::external(path.0))))
            }
            Value::Attrs(_) => {
                let (value, _) = self.peel(value, pos)?;
                if matches!(value, Value::Attrs(_)) {
                    return Err(self.uncoercible(value, pos).traced(pos, doing));
                }
                self.coerce(
                    value,
                    Coerce {
                        keep_slash: false,
                        ..how
                    },
                    contexts,
                    pos,
                    doing,
                )
            }
            Value::Null | Value::Bool(false) => more(""),
            Value::Bool(true) => more("1"),
            Value::Int(int) => more(&int.to_string()),
            Value::Float(float) if float.is_nan() => more(if float.is_sign_negative() {
                "-nan"
            } else {
                "nan"
            }),
            Value::Float(float) => more(&format!("{float:.6}")),
            Value::List(list) if how.more => {
                let mut text = Vec::new();
                let mut items = list.0.iter().peekable();
                while let Some(item) = items.next() {
                    let item = self.force_at(*item, pos)?;
                    let part = self
                        .coerce(
                            item,
                            how,
                            contexts,
                            pos,
                            "while evaluating one element of the list",
                        )
                        .trace(pos, || doing.to_owned())?;
                    text.extend_from_slice(part);
                    let is_empty_list = matches!(item, Value::List(list) if list.0.is_empty());
                    if items.peek().is_some() && !is_empty_list {
                        text.push(b' ');
                    }
                }
                Ok(arena.alloc_slice_copy(&text))
            }
            Value::List(_) | Value::Lambda(_) | Value::Prim(_) => {
                Err(self.uncoercible(value, pos).traced(pos, doing))
            }
        }
    }

    fn uncoercible(&self, value: Value<'a>, pos: Pos) -> Box<Error> {
        Error::eval(
            pos,
            format!(
                "cannot coerce {} to a string: {}",
                value.describe(),
                self.show(value)
            ),
        )
    }

    pub fn coerce_slot(
        &self,
        slot: Slot<'a>,
        how: Coerce,
        contexts: &mut Contexts<'a>,
        pos: Pos,
        doing: &str,
    ) -> Result<&'a [u8]> {
        let value = self.force_at(slot, pos).trace(pos, || doing.to_owned())?;
        self.coerce(value, how, contexts, pos, doing)
    }

    pub fn coerce_to_path(
        &self,
        slot: Slot<'a>,
        contexts: &mut Contexts<'a>,
        pos: Pos,
        doing: &str,
    ) -> Result<Vec<u8>> {
        let value = self.force_at(slot, pos)?;
        if let Value::Path(path) = value {
            return Ok(path::canonical(path.0));
        }
        if let Value::Attrs(attrs) = value
            && attrs.get(self.known.to_string).is_none()
            && let Some(out_path) = attrs.value(self.known.out_path)
        {
            return self.coerce_to_path(out_path, contexts, pos, doing);
        }
        let text = self.coerce(value, Coerce::PLAIN, contexts, pos, doing)?;
        if text.first() != Some(&b'/') {
            return Err(Error::eval(
                pos,
                format!(
                    "string '{}' doesn't represent an absolute path",
                    String::from_utf8_lossy(text)
                ),
            )
            .traced(pos, doing));
        }
        Ok(path::canonical(text))
    }

    pub fn alloc_contexts(&self, mut contexts: Contexts<'a>) -> &'a [Context<'a>] {
        if contexts.is_empty() {
            return &[];
        }
        contexts.sort_unstable();
        contexts.dedup();
        self.arena.alloc_slice_copy(&contexts)
    }
}
