use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fs,
    path::PathBuf,
    process::Command,
    rc::Rc,
};

use nix_relay_store::{
    content::{Method, fixed_output_path, store_hash},
    drv::Derivation,
    hash::{Algorithm, Digest},
};

use crate::{
    error::{Error, Result},
    eval::Eval,
    pos::Pos,
    value::{Context, Single},
};

mod copy;
mod export;
mod files;

pub(crate) use copy::Request;
pub(crate) use files::{os, store_root};

#[derive(Clone)]
pub enum Source<'a> {
    Disk {
        origin: PathBuf,
        included: Option<Rc<BTreeSet<PathBuf>>>,
    },
    FlatFile(PathBuf),
    Bytes(&'a [u8]),
}

pub struct Item<'a> {
    pub path: &'a [u8],
    pub method: Method,
    pub hash: Digest,
    pub source: Source<'a>,
    pub references: BTreeSet<String>,
}

pub type Realise<'a> = dyn Fn(&Eval<'a>, &[Context<'a>], Pos) -> Result<()> + 'a;

#[derive(Default)]
pub struct Store<'a> {
    items: RefCell<HashMap<&'a [u8], Rc<Item<'a>>>>,
    order: RefCell<Vec<Rc<Item<'a>>>>,
    copies: RefCell<HashMap<copy::Key, Rc<Item<'a>>>>,
    external_refs: RefCell<HashMap<Vec<u8>, BTreeSet<String>>>,
    realise: Option<Box<Realise<'a>>>,
}

impl<'a> Store<'a> {
    pub fn with_realise(realise: Box<Realise<'a>>) -> Self {
        Self {
            realise: Some(realise),
            ..Self::default()
        }
    }

    pub fn items(&self) -> Vec<Rc<Item<'a>>> {
        self.order.borrow().clone()
    }

    fn record(&self, item: Item<'a>) -> Rc<Item<'a>> {
        let mut items = self.items.borrow_mut();
        if let Some(known) = items.get(item.path) {
            return known.clone();
        }
        let item = Rc::new(item);
        items.insert(item.path, item.clone());
        self.order.borrow_mut().push(item.clone());
        item
    }

    pub fn add_text(
        &self,
        eval: &Eval<'a>,
        name: &str,
        contents: &[u8],
        references: &BTreeSet<String>,
        pos: Pos,
    ) -> Result<&'a [u8]> {
        let hash = Algorithm::Sha256.digest(contents);
        let path = fixed_output_path(name, Method::Text, &hash, references)
            .map_err(|error| Error::eval(pos, error.to_string()))?;
        if let Some(item) = self.items.borrow().get(path.as_bytes()) {
            return Ok(item.path);
        }
        Ok(self
            .record(Item {
                path: eval.arena.alloc_slice_copy(path.as_bytes()),
                method: Method::Text,
                hash,
                source: Source::Bytes(eval.arena.alloc_slice_copy(contents)),
                references: references.clone(),
            })
            .path)
    }

    pub(crate) fn references(&self, file: &[u8]) -> BTreeSet<String> {
        let Some(root) = store_root(file) else {
            return BTreeSet::new();
        };
        if let Some(item) = self.items.borrow().get(root) {
            return item.references.clone();
        }
        if store_hash(root).is_none() {
            return BTreeSet::new();
        }
        if let Some(refs) = self.external_refs.borrow().get(root) {
            return refs.clone();
        }
        let refs = Command::new("nix-store")
            .args(["--query", "--references"])
            .arg(os(root))
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        self.external_refs
            .borrow_mut()
            .insert(root.to_vec(), refs.clone());
        refs
    }

    pub(crate) fn present(&self, path: &[u8]) -> bool {
        self.items.borrow().contains_key(path) || fs::symlink_metadata(os(path)).is_ok()
    }

    fn output_present(&self, eval: &Eval<'a>, drv: &Single<'a>, output: &[u8], pos: Pos) -> bool {
        let Single::Path(path) = drv else {
            return false;
        };
        let Some(drv) = eval.derivations.created(path).or_else(|| {
            let contents = self.read_file(eval, path, pos).ok()?;
            Derivation::parse(&contents).ok().map(Rc::new)
        }) else {
            return false;
        };
        drv.outputs
            .get(String::from_utf8_lossy(output).as_ref())
            .is_some_and(|out| !out.path.is_empty() && self.present(out.path.as_bytes()))
    }

    pub fn realise(&self, eval: &Eval<'a>, contexts: &[Context<'a>], pos: Pos) -> Result<()> {
        let mut missing = Vec::new();
        for &context in contexts {
            match context {
                Context::Path(path) | Context::DrvClosure(path) => {
                    if !self.present(path) {
                        return Err(Error::eval(
                            pos,
                            format!("path '{}' is not valid", String::from_utf8_lossy(path)),
                        ));
                    }
                }
                Context::Output(drv, output) => {
                    if !self.output_present(eval, drv, output, pos) {
                        missing.push(context);
                    }
                }
            }
        }
        let Some(first) = missing.first() else {
            return Ok(());
        };
        if let Some(realise) = &self.realise {
            return realise(eval, &missing, pos);
        }
        Err(Error::eval(
            pos,
            format!(
                "cannot build '{}' during evaluation because the option 'allow-import-from-derivation' is disabled",
                String::from_utf8_lossy(&first.encode())
            ),
        ))
    }
}

#[cfg(test)]
mod tests;
