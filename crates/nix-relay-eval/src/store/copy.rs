use std::{collections::BTreeSet, fs::FileType, io, os::unix::ffi::OsStrExt, path::Path, rc::Rc};

use nix_relay_store::{
    content::fixed_output_path,
    hash::{Algorithm, Digest},
    nar,
};

use super::{
    Item, Method, Source, Store,
    files::{failed, type_name},
    os,
};
use crate::{
    error::{Error, Result},
    eval::Eval,
    path,
    pos::Pos,
    value::Value,
};

#[derive(Hash, PartialEq, Eq)]
pub(super) struct Key {
    path: Vec<u8>,
    method: Method,
    filter: Option<usize>,
}

pub(crate) struct Request<'a> {
    pub name: Vec<u8>,
    pub file: Vec<u8>,
    pub filter: Option<Value<'a>>,
    pub recursive: bool,
    pub expected: Option<Digest>,
    pub references: BTreeSet<String>,
    pub follow: bool,
}

impl Default for Request<'_> {
    fn default() -> Self {
        Self {
            name: Vec::new(),
            file: Vec::new(),
            filter: None,
            recursive: true,
            expected: None,
            references: BTreeSet::new(),
            follow: true,
        }
    }
}

fn filter_id(value: Value<'_>) -> Option<usize> {
    match value {
        Value::Lambda(f) => Some(std::ptr::from_ref(f).addr()),
        Value::Prim(f) => Some(std::ptr::from_ref(f).addr()),
        Value::Attrs(f) => Some(std::ptr::from_ref(f).addr()),
        Value::Int(_)
        | Value::Bool(_)
        | Value::Float(_)
        | Value::Str(_)
        | Value::Path(_)
        | Value::List(_)
        | Value::Null => None,
    }
}

impl<'a> Store<'a> {
    pub fn copy_path(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<&'a [u8]> {
        let file = path::canonical(file);
        if file.ends_with(b".drv") {
            return Err(Error::eval(
                pos,
                "file names are not allowed to end in '.drv'",
            ));
        }
        self.add_source(
            eval,
            Request {
                file,
                follow: false,
                ..Request::default()
            },
            pos,
        )
    }

    pub(crate) fn add_source(
        &self,
        eval: &Eval<'a>,
        request: Request<'a>,
        pos: Pos,
    ) -> Result<&'a [u8]> {
        let Request {
            name,
            file,
            filter,
            recursive,
            expected,
            references,
            follow,
        } = request;
        let name = if name.is_empty() {
            path::base_name(&file)
        } else {
            &name
        };
        let name =
            std::str::from_utf8(name).map_err(|error| Error::eval(pos, error.to_string()))?;
        let method = if recursive {
            Method::NixArchive
        } else {
            Method::Flat
        };
        let store_path = |hash: &Digest| {
            fixed_output_path(name, method, hash, &references)
                .map_err(|error| Error::eval(pos, error.to_string()))
        };
        if let Some(expected) = &expected {
            let path = store_path(expected)?;
            if self.present(path.as_bytes()) {
                return Ok(eval.arena.alloc_slice_copy(path.as_bytes()));
            }
        }
        let (resolved, source) = self.source(eval, &file, follow, pos)?;
        let key = Key {
            path: resolved,
            method,
            filter: filter.and_then(filter_id),
        };
        let cached = self.copies.borrow().get(&key).cloned();
        let (hash, source) = if let Some(item) = cached {
            (item.hash.clone(), item.source.clone())
        } else {
            hash_source(eval, &key, source, filter, pos)
                .map_err(|error| failed(eval, &file, pos, error))?
        };
        if let Some(expected) = expected
            && expected != hash
        {
            return Err(Error::eval(
                pos,
                format!(
                    "store path mismatch in (possibly filtered) path added from '{}'",
                    String::from_utf8_lossy(&file)
                ),
            ));
        }
        let path = store_path(&hash)?;
        let item = self.record(Item {
            path: eval.arena.alloc_slice_copy(path.as_bytes()),
            method,
            hash,
            source,
            references,
        });
        let path = item.path;
        self.copies.borrow_mut().insert(key, item);
        Ok(path)
    }
}

fn hash_source<'a>(
    eval: &Eval<'a>,
    key: &Key,
    source: Source<'a>,
    filter: Option<Value<'a>>,
    pos: Pos,
) -> io::Result<(Digest, Source<'a>)> {
    let (origin, included) = match source {
        Source::Disk { origin, included } => (origin, included),
        Source::FlatFile(ref origin) => {
            let hash = if key.method == Method::Flat {
                nar::flat_hash(origin)?
            } else {
                nar::write_flat(io::sink(), origin, None)?.hash
            };
            return Ok((hash, source));
        }
        Source::Bytes(bytes) => {
            let hash = if key.method == Method::Flat {
                Algorithm::Sha256.digest(bytes)
            } else {
                nar::write_file(io::sink(), bytes, bytes.len() as u64)?.hash
            };
            return Ok((hash, source));
        }
    };
    if key.method == Method::Flat {
        let hash = nar::flat_hash(&origin)?;
        return Ok((hash, Source::FlatFile(origin)));
    }

    let mut accepted = BTreeSet::new();
    let mut keep = |child: &Path, kind: FileType| {
        if included.as_ref().is_some_and(|set| !set.contains(child)) {
            return Ok(false);
        }
        if let Some(filter) = filter {
            let relative = child.strip_prefix(&origin).map_err(io::Error::other)?;
            let name = os(&key.path).join(relative);
            let args = [
                eval.alloc_str(name.as_os_str().as_bytes()).into(),
                eval.alloc_str(type_name(kind)).into(),
            ];
            let result = eval
                .call(filter, &args, pos)
                .and_then(|value| {
                    eval.expect_bool(
                        value,
                        pos,
                        "while evaluating the return value of the path filter function",
                    )
                })
                .map_err(io::Error::other)?;
            if result {
                accepted.insert(child.to_owned());
            }
            return Ok(result);
        }
        Ok(true)
    };
    let hash = if filter.is_none() && included.is_none() {
        nar::write(io::sink(), &origin, None)?
    } else {
        nar::write(io::sink(), &origin, Some(&mut keep))?
    };
    let included = filter.map(|_| Rc::new(accepted)).or(included);
    Ok((hash.hash, Source::Disk { origin, included }))
}
