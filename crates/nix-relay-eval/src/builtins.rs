use crate::{
    bind::Globals,
    error::Result,
    eval::Eval,
    pos::Pos,
    value::{Prim, Slot, State, Thunk, Value},
};

mod attrs;
mod context;
mod control;
mod derivations;
mod fetch;
mod files;
mod hashes;
mod json;
mod lists;
mod math;
pub(crate) mod regex;
mod strings;
mod toml;
mod types;
mod versions;
mod xml;

pub type Run = for<'a> fn(&Eval<'a>, &[Slot<'a>], Pos) -> Result<Value<'a>>;

pub struct PrimDef {
    pub name: &'static str,
    pub arity: usize,
    pub run: Run,
}

const GLOBAL: &[&str] = &[
    "abort",
    "baseNameOf",
    "break",
    "builtins",
    "derivation",
    "derivationStrict",
    "dirOf",
    "false",
    "fetchGit",
    "fetchMercurial",
    "fetchTarball",
    "fetchTree",
    "fromTOML",
    "import",
    "isNull",
    "map",
    "null",
    "placeholder",
    "removeAttrs",
    "scopedImport",
    "throw",
    "toString",
    "true",
];

pub fn globals<'a>(eval: &Eval<'a>, derivation: Option<Value<'a>>) -> Globals<'a> {
    let mut entries = constants(eval);
    entries.extend(derivation.map(|derivation| ("derivation", derivation)));
    for def in [
        attrs::PRIMS,
        context::PRIMS,
        control::PRIMS,
        derivations::PRIMS,
        fetch::PRIMS,
        files::PRIMS,
        hashes::PRIMS,
        json::PRIMS,
        lists::PRIMS,
        math::PRIMS,
        regex::PRIMS,
        strings::PRIMS,
        toml::PRIMS,
        types::PRIMS,
        versions::PRIMS,
        xml::PRIMS,
    ]
    .into_iter()
    .flatten()
    {
        entries.push((def.name, prim(eval, def)));
    }

    let self_ref = &*eval.arena.alloc(Thunk::new(State::Busy));
    let builtins = eval.attrs_of(
        entries
            .iter()
            .map(|(name, value)| (eval.symbols.intern(name.as_bytes()), Slot::Ready(*value)))
            .chain([(eval.known.builtins, Slot::Lazy(self_ref))]),
    );
    self_ref.set(State::Done(builtins));
    entries.push(("builtins", builtins));
    let mut globals = Globals::default();
    for (name, value) in entries {
        let shown = if GLOBAL.contains(&name) {
            name.to_owned()
        } else {
            format!("__{name}")
        };
        globals.insert(eval.symbols.intern(shown.as_bytes()), value);
    }
    globals
}

fn prim<'a>(eval: &Eval<'a>, def: &'static PrimDef) -> Value<'a> {
    Value::Prim(eval.arena.alloc(Prim { def, args: &[] }))
}

fn constants<'a>(eval: &Eval<'a>) -> Vec<(&'static str, Value<'a>)> {
    let search_path = eval.settings.search_path.iter().map(|(prefix, path)| {
        Slot::Ready(eval.attrs_of([
            (eval.known.prefix, eval.alloc_str(prefix).into()),
            (eval.known.path, eval.alloc_str(path).into()),
        ]))
    });
    let mut constants = vec![
        ("true", Value::Bool(true)),
        ("false", Value::Bool(false)),
        ("null", Value::Null),
        ("langVersion", Value::Int(6)),
        ("nixVersion", eval.alloc_str(b"2.37.0")),
        ("storeDir", eval.alloc_str(b"/nix/store")),
        ("nixPath", eval.alloc_list(search_path)),
    ];
    if !eval.settings.pure {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        constants.push((
            "currentTime",
            Value::Int(i64::try_from(seconds).unwrap_or(i64::MAX)),
        ));
        constants.push((
            "currentSystem",
            eval.alloc_str(eval.settings.system.as_bytes()),
        ));
    }
    constants
}

pub struct Args<'e, 'a> {
    pub eval: &'e Eval<'a>,
    pub slots: &'e [Slot<'a>],
    pub pos: Pos,
}

impl<'a> Args<'_, 'a> {
    pub fn slot(&self, index: usize) -> Slot<'a> {
        self.slots
            .get(index)
            .copied()
            .unwrap_or(Slot::Ready(Value::Null))
    }

    pub fn value(&self, index: usize) -> Result<Value<'a>> {
        self.eval.force_at(self.slot(index), self.pos)
    }

    pub fn list(&self, index: usize, doing: &str) -> Result<&'a [Slot<'a>]> {
        let value = self.value(index)?;
        self.eval.expect_list(value, self.pos, doing)
    }

    pub fn attrs(&self, index: usize, doing: &str) -> Result<&'a crate::attrs::Attrs<'a>> {
        let value = self.value(index)?;
        self.eval.expect_attrs(value, self.pos, doing)
    }

    pub fn str(&self, index: usize, doing: &str) -> Result<&'a crate::value::Str<'a>> {
        let value = self.value(index)?;
        self.eval.expect_str(value, self.pos, doing)
    }

    pub fn plain_str(&self, index: usize, doing: &str) -> Result<&'a [u8]> {
        let value = self.value(index)?;
        self.eval.expect_plain_str(value, self.pos, doing)
    }

    pub fn int(&self, index: usize, doing: &str) -> Result<i64> {
        let value = self.value(index)?;
        self.eval.expect_int(value, self.pos, doing)
    }

    pub fn function(&self, index: usize, doing: &str) -> Result<Value<'a>> {
        let value = self.value(index)?;
        self.eval.expect_function(value, self.pos, doing)
    }
}

macro_rules! prims {
    ($($name:literal / $arity:literal => $run:expr,)*) => {
        pub const PRIMS: &[$crate::builtins::PrimDef] = &[
            $($crate::builtins::PrimDef {
                name: $name,
                arity: $arity,
                run: |eval, slots, pos| $run(&$crate::builtins::Args { eval, slots, pos }),
            },)*
        ];
    };
}
use prims;

fn without_null(text: &str, pos: Pos) -> Result<&[u8]> {
    if text.contains('\0') {
        let shown = text.replace('\0', "␀");
        return Err(crate::error::Error::eval(
            pos,
            format!(
                "input string '{shown}' cannot be represented as Nix string because it contains null bytes"
            ),
        ));
    }
    Ok(text.as_bytes())
}
