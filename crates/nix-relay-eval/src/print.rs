use std::fmt::Write as _;

use rustc_hash::FxHashSet;

use crate::{
    error::Result,
    eval::Eval,
    value::{Slot, State, Value},
};

const SHOWN_DEPTH: usize = 10;
const SHOWN_ITEMS: usize = 10;
const SHOWN_TEXT: usize = 1024;

struct Printer<'e, 'a> {
    eval: &'e Eval<'a>,
    out: String,
    seen: FxHashSet<*const ()>,
    force: bool,
    limited: bool,
}

impl<'a> Eval<'a> {
    pub fn show(&self, value: Value<'a>) -> String {
        let mut printer = Printer::new(self, false, true);
        match printer.value(value, 0, None) {
            Ok(()) => printer.out,
            Err(error) => format!("«error: {error}»"),
        }
    }

    pub fn print(&self, value: Value<'a>, strict: bool) -> Result<String> {
        let mut printer = Printer::new(self, strict, false);
        printer.value(value, 0, None)?;
        Ok(printer.out)
    }
}

impl<'e, 'a> Printer<'e, 'a> {
    fn new(eval: &'e Eval<'a>, force: bool, limited: bool) -> Self {
        Self {
            eval,
            out: String::new(),
            seen: FxHashSet::default(),
            force,
            limited,
        }
    }

    fn slot(&mut self, slot: Slot<'a>, depth: usize) -> Result<()> {
        let identity = match slot {
            Slot::Lazy(thunk) => Some(std::ptr::from_ref(thunk).cast()),
            Slot::Ready(_) => None,
        };
        if self.force {
            let value = self.eval.force(slot)?;
            return self.value(value, depth, identity);
        }
        let value = match slot {
            Slot::Ready(value) => value,
            Slot::Lazy(thunk) => match thunk.get() {
                State::Done(value) => value,
                State::Busy => {
                    self.out.push_str("«potential infinite recursion»");
                    return Ok(());
                }
                State::Expr(..) | State::Call(_) | State::Map(..) | State::MapAttr(..) => {
                    self.out
                        .push_str(if self.limited { "«thunk»" } else { "<CODE>" });
                    return Ok(());
                }
            },
        };
        self.value(value, depth, identity)
    }

    fn repeated(&mut self, pointer: *const ()) -> bool {
        let repeated = !self.seen.insert(pointer);
        if repeated {
            self.out.push_str("«repeated»");
        }
        repeated
    }

    fn cut(&self, total: usize) -> usize {
        if self.limited {
            total.min(SHOWN_ITEMS)
        } else {
            total
        }
    }

    fn value(&mut self, value: Value<'a>, depth: usize, identity: Option<*const ()>) -> Result<()> {
        if self.limited && depth > SHOWN_DEPTH {
            self.out.push('…');
            return Ok(());
        }
        match value {
            Value::Null => self.out.push_str("null"),
            Value::Bool(bool) => self.out.push_str(if bool { "true" } else { "false" }),
            Value::Int(int) => self.out.push_str(&int.to_string()),
            Value::Float(float) => self.out.push_str(&general(float)),
            Value::Str(str) => self.string(str.text),
            Value::Path(path) => self.out.push_str(&String::from_utf8_lossy(path.0)),
            Value::Attrs(attrs) => {
                let all = self.eval.sorted(attrs);
                if !all.is_empty() && self.repeated(std::ptr::from_ref(attrs).cast()) {
                    return Ok(());
                }
                self.out.push_str("{ ");
                let shown = self.cut(all.len());
                for attr in all.iter().take(shown) {
                    let name = self.eval.symbols.name(attr.name);
                    if is_identifier(name) {
                        self.out.push_str(&String::from_utf8_lossy(name));
                    } else {
                        self.string(name);
                    }
                    self.out.push_str(" = ");
                    self.slot(attr.value, depth + 1)?;
                    self.out.push_str("; ");
                }
                self.elided(all.len() - shown, "attribute");
                self.out.push('}');
            }
            Value::List(list) => {
                if !list.0.is_empty()
                    && depth > 0
                    && self.repeated(identity.unwrap_or_else(|| std::ptr::from_ref(list).cast()))
                {
                    return Ok(());
                }
                self.out.push_str("[ ");
                let shown = self.cut(list.0.len());
                for item in list.0.iter().take(shown) {
                    self.slot(*item, depth + 1)?;
                    self.out.push(' ');
                }
                self.elided(list.0.len() - shown, "item");
                self.out.push(']');
            }
            Value::Lambda(closure) if self.limited => {
                let at = self
                    .eval
                    .sources
                    .locate(closure.lambda.pos)
                    .map(|location| format!(" @ {location}"))
                    .unwrap_or_default();
                let _ = write!(self.out, "«lambda{at}»");
            }
            Value::Prim(prim) if self.limited => {
                let kind = if prim.args.is_empty() {
                    "primop"
                } else {
                    "partially applied primop"
                };
                let _ = write!(self.out, "«{kind} {}»", prim.def.name);
            }
            Value::Lambda(_) => self.out.push_str("<LAMBDA>"),
            Value::Prim(prim) if prim.args.is_empty() => self.out.push_str("<PRIMOP>"),
            Value::Prim(_) => self.out.push_str("<PRIMOP-APP>"),
        }
        Ok(())
    }

    fn elided(&mut self, count: usize, what: &str) {
        if count > 0 {
            let plural = if count == 1 { "" } else { "s" };
            let _ = write!(self.out, "«{count} {what}{plural} elided» ");
        }
    }

    fn string(&mut self, text: &[u8]) {
        let limit = if self.limited { SHOWN_TEXT } else { usize::MAX };
        let cut = text.get(..limit.min(text.len())).unwrap_or_default();
        self.out.push('"');
        let shown = String::from_utf8_lossy(cut);
        let mut chars = shown.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                '$' if chars.peek() == Some(&'{') => self.out.push_str("\\$"),
                c => self.out.push(c),
            }
        }
        self.out.push('"');
        if cut.len() < text.len() {
            let _ = write!(self.out, " «{} bytes elided»", text.len() - cut.len());
        }
    }
}

pub fn is_identifier(name: &[u8]) -> bool {
    const KEYWORDS: [&[u8]; 9] = [
        b"if", b"then", b"else", b"assert", b"with", b"let", b"in", b"rec", b"inherit",
    ];
    name.first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && name
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\'' | b'-'))
        && !KEYWORDS.contains(&name)
}

pub fn general(float: f64) -> String {
    const DIGITS: i32 = 6;
    if !float.is_finite() {
        return if float.is_nan() {
            if float.is_sign_negative() {
                "-nan"
            } else {
                "nan"
            }
            .to_owned()
        } else {
            if float < 0.0 { "-inf" } else { "inf" }.to_owned()
        };
    }
    if float == 0.0 {
        return if float.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }
    let scientific = format!("{float:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or_default();
    let trim = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text.to_owned()
        }
    };
    if (-4..DIGITS).contains(&exponent) {
        let decimals = usize::try_from(DIGITS - 1 - exponent).unwrap_or_default();
        trim(&format!("{float:.decimals$}"))
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exponent.abs())
    }
}
