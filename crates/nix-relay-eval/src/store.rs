use std::{cell::RefCell, collections::BTreeSet, fs, path::PathBuf, process::Command, rc::Rc};

use nix_relay_store::{
    content::{Method, fixed_output_path, store_hash},
    drv::{Derivation, output_placeholder},
    hash::{Algorithm, Digest},
};
use rustc_hash::FxHashMap;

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

pub type Realise<'a> = dyn Fn(&Eval<'a>, &[Context<'a>], Pos) -> Result<Vec<Vec<u8>>> + 'a;

#[derive(Default)]
pub struct Store<'a> {
    items: RefCell<FxHashMap<&'a [u8], Rc<Item<'a>>>>,
    order: RefCell<Vec<Rc<Item<'a>>>>,
    copies: RefCell<FxHashMap<copy::Key, Rc<Item<'a>>>>,
    external_refs: RefCell<FxHashMap<Vec<u8>, BTreeSet<String>>>,
    realise: Option<Box<Realise<'a>>>,
    realised: RefCell<FxHashMap<Context<'a>, Vec<u8>>>,
    kinds: RefCell<FxHashMap<Vec<u8>, &'static [u8]>>,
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
        self.known_references(root, refs.clone());
        refs
    }

    pub(crate) fn known_references(&self, root: &[u8], references: BTreeSet<String>) {
        self.external_refs
            .borrow_mut()
            .insert(root.to_vec(), references);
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

    pub fn realise(
        &self,
        eval: &Eval<'a>,
        contexts: &[Context<'a>],
        text: Vec<u8>,
        pos: Pos,
    ) -> Result<Vec<u8>> {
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
                    if !self.realised.borrow().contains_key(&context)
                        && !self.output_present(eval, drv, output, pos)
                    {
                        missing.push(context);
                    }
                }
            }
        }
        if let Some(first) = missing.first() {
            let Some(realise) = &self.realise else {
                return Err(Error::eval(
                    pos,
                    format!(
                        "cannot build '{}' during evaluation because the option 'allow-import-from-derivation' is disabled",
                        String::from_utf8_lossy(&first.encode())
                    ),
                ));
            };
            let paths = realise(eval, &missing, pos)?;
            self.realised
                .borrow_mut()
                .extend(missing.into_iter().zip(paths));
        }
        contexts.iter().try_fold(text, |text, context| {
            let realised = self.realised.borrow();
            let Some(path) = realised.get(context) else {
                return Ok(text);
            };
            let Context::Output(Single::Path(drv), output) = context else {
                return Ok(text);
            };
            let drv = String::from_utf8_lossy(drv);
            let output = String::from_utf8_lossy(output);
            let placeholder = output_placeholder(&drv, &[&output])
                .map_err(|error| Error::eval(pos, format!("{error:#}")))?;
            Ok(replace(&text, placeholder.as_bytes(), path))
        })
    }
}

fn replace(text: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut replaced = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((first, tail)) = rest.split_first() {
        if let Some(after) = rest.strip_prefix(from) {
            replaced.extend_from_slice(to);
            rest = after;
        } else {
            replaced.push(*first);
            rest = tail;
        }
    }
    replaced
}

#[cfg(test)]
mod tests;
