use super::{
    Error, Eval, Pos, Result, Value,
    coerce::{Coerce, Contexts},
    compare::as_float,
};
use crate::{
    ir::{Arithmetic, Expr},
    path,
    value::Env,
};

#[derive(Clone, Copy)]
enum Sum {
    Start,
    Int(i64),
    Float(f64),
    Text { path: bool, copy: bool },
}

impl<'a> Eval<'a> {
    pub fn arithmetic(
        &self,
        pos: Pos,
        op: Arithmetic,
        left: Value<'a>,
        right: Value<'a>,
    ) -> Result<Value<'a>> {
        if op == Arithmetic::Less {
            return self.less(left, right, pos).map(Value::Bool);
        }
        let (verb, symbol) = match op {
            Arithmetic::Sub => ("subtracting", '-'),
            Arithmetic::Mul => ("multiplying", '*'),
            Arithmetic::Div | Arithmetic::Less => ("dividing", '/'),
        };
        if op == Arithmetic::Div && as_float(right) == Some(0.0) {
            return Err(Error::eval(pos, "division by zero"));
        }
        if let (Value::Int(left), Value::Int(right)) = (left, right) {
            let result = match op {
                Arithmetic::Sub => left.checked_sub(right),
                Arithmetic::Mul => left.checked_mul(right),
                Arithmetic::Div | Arithmetic::Less => left.checked_div(right),
            };
            return result.map(Value::Int).ok_or_else(|| {
                Error::eval(
                    pos,
                    format!("integer overflow in {verb} {left} {symbol} {right}"),
                )
            });
        }
        let number =
            |value: Value<'a>| as_float(value).ok_or_else(|| self.expected(value, "a float", pos));
        let (left, right) = (number(left)?, number(right)?);
        Ok(Value::Float(match op {
            Arithmetic::Sub => left - right,
            Arithmetic::Mul => left * right,
            Arithmetic::Div | Arithmetic::Less => left / right,
        }))
    }

    pub(super) fn concat(
        &self,
        pos: Pos,
        force_string: bool,
        parts: &'a [(Pos, Expr<'a>)],
        env: &'a Env<'a>,
    ) -> Result<Value<'a>> {
        let mut sum = if force_string {
            Sum::Text {
                path: false,
                copy: true,
            }
        } else {
            Sum::Start
        };
        let mut text = bumpalo::collections::Vec::new_in(self.arena);
        let mut contexts = Contexts::new();
        for (part_pos, part) in parts {
            let value = self.eval(part, env)?;
            let first = matches!(sum, Sum::Start);
            if first {
                sum = match value {
                    Value::Int(int) => {
                        sum = Sum::Int(int);
                        continue;
                    }
                    Value::Float(float) => {
                        sum = Sum::Float(float);
                        continue;
                    }
                    Value::Path(_) => Sum::Text {
                        path: true,
                        copy: false,
                    },
                    Value::Str(_) => Sum::Text {
                        path: false,
                        copy: true,
                    },
                    Value::Null
                    | Value::Bool(_)
                    | Value::Attrs(_)
                    | Value::List(_)
                    | Value::Lambda(_)
                    | Value::Prim(_) => Sum::Text {
                        path: false,
                        copy: false,
                    },
                };
            }
            sum = match (sum, value) {
                (Sum::Int(sum), Value::Int(int)) => {
                    Sum::Int(sum.checked_add(int).ok_or_else(|| {
                        Error::eval(
                            *part_pos,
                            format!("integer overflow in adding {sum} + {int}"),
                        )
                    })?)
                }
                (Sum::Int(_), Value::Float(float)) => {
                    let Sum::Int(int) = sum else { continue };
                    Sum::Float(as_float(Value::Int(int)).unwrap_or_default() + float)
                }
                (Sum::Float(sum), value) if as_float(value).is_some() => {
                    Sum::Float(sum + as_float(value).unwrap_or_default())
                }
                (Sum::Int(_), value) => {
                    return Err(Error::eval(
                        *part_pos,
                        format!("cannot add {} to an integer", value.describe()),
                    ));
                }
                (Sum::Float(_), value) => {
                    return Err(Error::eval(
                        *part_pos,
                        format!("cannot add {} to a float", value.describe()),
                    ));
                }
                (Sum::Text { copy, .. }, value) => {
                    let how = Coerce {
                        more: false,
                        copy_paths: copy,
                        keep_slash: first,
                    };
                    let part = self.coerce(
                        value,
                        how,
                        &mut contexts,
                        *part_pos,
                        "while evaluating a path segment",
                    )?;
                    text.extend_from_slice(part);
                    sum
                }
                (Sum::Start, _) => sum,
            };
        }
        Ok(match sum {
            Sum::Int(int) => Value::Int(int),
            Sum::Float(float) => Value::Float(float),
            Sum::Text { path: true, .. } => {
                if !contexts.is_empty() {
                    return Err(Error::eval(
                        pos,
                        "a string that refers to a store path cannot be appended to a path",
                    ));
                }
                self.alloc_path(&path::canonical(&text))
            }
            Sum::Text { path: false, .. } | Sum::Start => {
                self.wrap_str(text.into_bump_slice(), self.alloc_contexts(contexts))
            }
        })
    }
}

#[cfg(test)]
mod tests;
