use std::cell::RefCell;

use bumpalo::Bump;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(u32);

pub struct Symbols<'a> {
    arena: &'a Bump,
    table: RefCell<Table<'a>>,
}

#[derive(Default)]
struct Table<'a> {
    names: Vec<&'a [u8]>,
    ids: FxHashMap<&'a [u8], Symbol>,
}

macro_rules! well_known {
    ($($field:ident = $name:literal,)*) => {
        #[derive(Debug, Clone, Copy)]
        pub struct WellKnown {
            $(pub $field: Symbol,)*
        }

        impl WellKnown {
            pub fn new(symbols: &Symbols<'_>) -> Self {
                Self {
                    $($field: symbols.intern($name),)*
                }
            }
        }
    };
}

well_known! {
    add = b"__add",
    all_outputs = b"all",
    args = b"args",
    body = b"body",
    builder = b"builder",
    builtins = b"builtins",
    column = b"column",
    content_addressed = b"__contentAddressed",
    div = b"__div",
    drv_path = b"drvPath",
    file = b"file",
    find_file = b"__findFile",
    function_args = b"__functionArgs",
    functor = b"__functor",
    json = b"__json",
    ignore_nulls = b"__ignoreNulls",
    impure = b"__impure",
    less_than = b"__lessThan",
    line = b"line",
    mul = b"__mul",
    name = b"name",
    nix_path = b"__nixPath",
    or = b"or",
    out_path = b"outPath",
    output_hash = b"outputHash",
    output_hash_algo = b"outputHashAlgo",
    output_hash_mode = b"outputHashMode",
    output_name = b"outputName",
    output_specified = b"outputSpecified",
    outputs = b"outputs",
    overrides = b"__overrides",
    path = b"path",
    prefix = b"prefix",
    right = b"right",
    structured_attrs = b"__structuredAttrs",
    sub = b"__sub",
    success = b"success",
    system = b"system",
    to_string = b"__toString",
    r#type = b"type",
    value = b"value",
    wrong = b"wrong",
}

impl<'a> Symbols<'a> {
    pub fn new(arena: &'a Bump) -> Self {
        Self {
            arena,
            table: RefCell::default(),
        }
    }

    pub fn intern(&self, name: &[u8]) -> Symbol {
        let mut table = self.table.borrow_mut();
        if let Some(id) = table.ids.get(name) {
            return *id;
        }
        let name = &*self.arena.alloc_slice_copy(name);
        let id = Symbol(u32::try_from(table.names.len()).unwrap_or(u32::MAX));
        table.names.push(name);
        table.ids.insert(name, id);
        id
    }

    pub fn name(&self, symbol: Symbol) -> &'a [u8] {
        usize::try_from(symbol.0)
            .ok()
            .and_then(|index| self.table.borrow().names.get(index).copied())
            .unwrap_or_default()
    }

    pub fn show(&self, symbol: Symbol) -> String {
        String::from_utf8_lossy(self.name(symbol)).into_owned()
    }
}
