use std::cmp::Ordering;

use super::{Error, Eval, Pos, Result, Slot, Value};

impl<'a> Eval<'a> {
    pub fn equal_slots(&self, left: Slot<'a>, right: Slot<'a>, pos: Pos) -> Result<bool> {
        let left_value = self.force_at(left, pos)?;
        let right_value = self.force_at(right, pos)?;
        if same(left, right) {
            return Ok(true);
        }
        self.equal(left_value, right_value, pos)
    }

    pub fn equal(&self, left: Value<'a>, right: Value<'a>, pos: Pos) -> Result<bool> {
        let _depth = self.enter(pos)?;
        Ok(match (left, right) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(left), Value::Bool(right)) => left == right,
            (Value::Int(left), Value::Int(right)) => left == right,
            (Value::Str(left), Value::Str(right)) => left.text == right.text,
            (Value::Path(left), Value::Path(right)) => left.0 == right.0,
            (Value::List(left), Value::List(right)) => {
                if left.0.len() != right.0.len() {
                    return Ok(false);
                }
                for (left, right) in left.0.iter().zip(right.0) {
                    if !self.equal_slots(*left, *right, pos)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::Attrs(left), Value::Attrs(right)) => {
                if self.is_derivation(left)?
                    && self.is_derivation(right)?
                    && let (Some(left), Some(right)) = (
                        left.value(self.known.out_path),
                        right.value(self.known.out_path),
                    )
                {
                    return self.equal_slots(left, right, pos);
                }
                let (left, right) = (self.all(left), self.all(right));
                if left.len() != right.len() {
                    return Ok(false);
                }
                for (left, right) in left.iter().zip(right) {
                    if left.name != right.name || !self.equal_slots(left.value, right.value, pos)? {
                        return Ok(false);
                    }
                }
                true
            }
            _ => match (as_float(left), as_float(right)) {
                (Some(left), Some(right)) => left.partial_cmp(&right) == Some(Ordering::Equal),
                _ => false,
            },
        })
    }

    pub fn less(&self, left: Value<'a>, right: Value<'a>, pos: Pos) -> Result<bool> {
        Ok(match (left, right) {
            (Value::Int(left), Value::Int(right)) => left < right,
            (Value::Str(left), Value::Str(right)) => left.text < right.text,
            (Value::Path(left), Value::Path(right)) => left.0 < right.0,
            (Value::List(left), Value::List(right)) => {
                let mut right = right.0.iter();
                for left in left.0 {
                    let Some(right) = right.next() else {
                        return Ok(false);
                    };
                    if !self.equal_slots(*left, *right, pos)? {
                        let left = self.force_at(*left, pos)?;
                        let right = self.force_at(*right, pos)?;
                        return self.less(left, right, pos);
                    }
                }
                right.next().is_some()
            }
            _ => match (as_float(left), as_float(right)) {
                (Some(left), Some(right)) => left < right,
                _ if left.type_name() == right.type_name() => {
                    return Err(Error::eval(
                        pos,
                        format!(
                            "cannot compare {} with {}; values of that type are incomparable",
                            left.describe(),
                            right.describe()
                        ),
                    ));
                }
                _ => {
                    return Err(Error::eval(
                        pos,
                        format!(
                            "cannot compare {} with {}",
                            left.describe(),
                            right.describe()
                        ),
                    ));
                }
            },
        })
    }
}

pub fn as_float(value: Value<'_>) -> Option<f64> {
    match value {
        #[expect(
            clippy::cast_precision_loss,
            reason = "Nix compares integers with floats this way"
        )]
        Value::Int(int) => Some(int as f64),
        Value::Float(float) => Some(float),
        Value::Null
        | Value::Bool(_)
        | Value::Str(_)
        | Value::Path(_)
        | Value::Attrs(_)
        | Value::List(_)
        | Value::Lambda(_)
        | Value::Prim(_) => None,
    }
}

fn same<'a>(left: Slot<'a>, right: Slot<'a>) -> bool {
    match (left, right) {
        (Slot::Lazy(left), Slot::Lazy(right)) => std::ptr::eq(left, right),
        (Slot::Ready(Value::Lambda(left)), Slot::Ready(Value::Lambda(right))) => {
            std::ptr::eq(left, right)
        }
        (Slot::Ready(Value::Prim(left)), Slot::Ready(Value::Prim(right))) => {
            std::ptr::eq(left, right)
        }
        (Slot::Ready(Value::Attrs(left)), Slot::Ready(Value::Attrs(right))) => {
            std::ptr::eq(left, right)
        }
        (Slot::Ready(Value::List(left)), Slot::Ready(Value::List(right))) => {
            std::ptr::eq(left, right)
        }
        _ => false,
    }
}
