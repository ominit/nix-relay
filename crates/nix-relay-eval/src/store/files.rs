use std::{
    ffi::OsStr,
    fs::{self, FileType},
    io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use nix_relay_store::drv::STORE;

use super::{Source, Store};
use crate::{
    error::{Error, Result},
    eval::Eval,
    path,
    pos::Pos,
};

pub(crate) fn os(path: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(path))
}

pub(crate) fn store_root(file: &[u8]) -> Option<&[u8]> {
    let rest = file.strip_prefix(STORE.as_bytes())?;
    let name = rest.split(|c| *c == b'/').next()?;
    if name.is_empty() {
        return None;
    }
    file.get(..STORE.len() + name.len())
}

pub(crate) fn type_name(kind: FileType) -> &'static [u8] {
    if kind.is_dir() {
        b"directory"
    } else if kind.is_symlink() {
        b"symlink"
    } else if nix_relay_store::nar::regular(kind) {
        b"regular"
    } else {
        b"unknown"
    }
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

pub(super) fn failed(eval: &Eval<'_>, file: &[u8], pos: Pos, error: io::Error) -> Box<Error> {
    if missing(&error) {
        return eval.missing(file, pos);
    }
    let error = match error.downcast::<Box<Error>>() {
        Ok(error) => return error,
        Err(error) => error,
    };
    Error::eval(
        pos,
        format!("reading '{}': {error}", String::from_utf8_lossy(file)),
    )
}

struct Node<'a> {
    path: Vec<u8>,
    source: Source<'a>,
    kind: &'static [u8],
}

impl<'a> Store<'a> {
    fn locate(&self, file: &[u8]) -> io::Result<Source<'a>> {
        if let Some(root) = store_root(file)
            && let Some(item) = self.items.borrow().get(root)
        {
            if root == file {
                return Ok(item.source.clone());
            }
            let Source::Disk { origin, included } = &item.source else {
                return Err(io::ErrorKind::NotADirectory.into());
            };
            let suffix = os(file).strip_prefix(os(root)).map_err(io::Error::other)?;
            let origin = origin.join(suffix);
            if included.as_ref().is_some_and(|set| !set.contains(&origin)) {
                return Err(io::ErrorKind::NotFound.into());
            }
            return Ok(Source::Disk {
                origin,
                included: included.clone(),
            });
        }
        Ok(Source::Disk {
            origin: os(file).to_owned(),
            included: None,
        })
    }

    fn traverse(&self, pure: bool, file: &[u8], follow: bool) -> io::Result<Node<'a>> {
        if file == path::FETCHURL {
            return Ok(Node {
                path: file.to_vec(),
                source: Source::Bytes(include_bytes!("../fetchurl.nix")),
                kind: b"regular",
            });
        }
        if path::is_internal(file) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut file = path::canonical(file);
        'resolve: for _ in 0..1024 {
            if let Some(kind) = self.kinds.borrow().get(&file).copied() {
                return Ok(Node {
                    source: self.locate(&file)?,
                    path: file,
                    kind,
                });
            }
            let (parent, name) = path::split(&file);
            let (mut current, mut parts) = if !name.is_empty()
                && self.kinds.borrow().get(parent).copied() == Some(b"directory")
            {
                (os(parent).to_owned(), os(name).components())
            } else {
                (PathBuf::from("/"), os(&file).components())
            };
            while let Some(part) = parts.next() {
                match part {
                    Component::ParentDir => {
                        current.pop();
                    }
                    Component::RootDir | Component::CurDir => (),
                    Component::Normal(_) | Component::Prefix(_) => current.push(part),
                }
                let prefix = current.as_os_str().as_bytes();
                let rest = parts.as_path().as_os_str().as_bytes();
                let last = rest.is_empty();
                if pure && store_root(prefix).is_none() {
                    if !last && Path::new(STORE).starts_with(&current) {
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "access to absolute path '{}' is forbidden in pure evaluation mode (use '--impure' to override)",
                            String::from_utf8_lossy(&file)
                        ),
                    ));
                }
                let source = self.locate(prefix)?;
                let kind = match &source {
                    Source::Bytes(_) => b"regular".as_slice(),
                    Source::Disk { origin, .. } | Source::FlatFile(origin) => {
                        let metadata = fs::symlink_metadata(origin)?;
                        if metadata.is_symlink() && (!last || follow) {
                            let target = fs::read_link(origin)?;
                            let target = target.as_os_str().as_bytes();
                            let parent = if target.starts_with(b"/") {
                                b"".as_slice()
                            } else {
                                path::parent(prefix)
                            };
                            file = [parent, b"/", target, b"/", rest].concat();
                            continue 'resolve;
                        }
                        type_name(metadata.file_type())
                    }
                };
                if kind != b"symlink" && store_root(prefix).is_some() {
                    self.kinds.borrow_mut().insert(prefix.to_vec(), kind);
                }
                if last {
                    return Ok(Node {
                        path: prefix.to_vec(),
                        source,
                        kind,
                    });
                }
                if kind != b"directory" {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
            }
        }
        Err(io::Error::other(
            "too many symbolic links encountered while traversing the path",
        ))
    }

    pub(super) fn source(
        &self,
        eval: &Eval<'a>,
        file: &[u8],
        follow: bool,
        pos: Pos,
    ) -> Result<(Vec<u8>, Source<'a>)> {
        self.traverse(eval.settings.pure, file, follow)
            .map(|node| (node.path, node.source))
            .map_err(|error| failed(eval, file, pos, error))
    }

    pub fn resolve(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<Vec<u8>> {
        let mut file = path::canonical(file);
        for _ in 0..1024 {
            let fail = |error| failed(eval, &file, pos, error);
            let node = self
                .traverse(eval.settings.pure, &file, false)
                .map_err(fail)?;
            if node.kind != b"symlink" {
                return Ok(file);
            }
            let Source::Disk { origin, .. } = node.source else {
                return Ok(file);
            };
            let target = fs::read_link(origin).map_err(fail)?;
            file = path::join(path::parent(&file), target.as_os_str().as_bytes());
        }
        Err(Error::eval(
            pos,
            "too many symbolic links encountered while traversing the path",
        ))
    }

    pub(crate) fn find(
        &self,
        eval: &Eval<'a>,
        file: &[u8],
        directory: bool,
        follow: bool,
        pos: Pos,
    ) -> Result<Option<Vec<u8>>> {
        match self.traverse(eval.settings.pure, file, follow || directory) {
            Ok(node) if !directory || node.kind == b"directory" => Ok(Some(node.path)),
            Ok(_) => Ok(None),
            Err(error)
                if missing(&error)
                    || (eval.settings.pure && error.kind() == io::ErrorKind::PermissionDenied) =>
            {
                Ok(None)
            }
            Err(error) => Err(failed(eval, file, pos, error)),
        }
    }

    pub(crate) fn file_type(
        &self,
        eval: &Eval<'a>,
        file: &[u8],
        pos: Pos,
    ) -> Result<&'static [u8]> {
        self.traverse(eval.settings.pure, file, false)
            .map(|node| node.kind)
            .map_err(|error| failed(eval, file, pos, error))
    }

    pub fn is_dir(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<bool> {
        Ok(self.file_type(eval, file, pos)? == b"directory")
    }

    pub(crate) fn read_dir(
        &self,
        eval: &Eval<'a>,
        file: &[u8],
        pos: Pos,
    ) -> Result<Vec<(Vec<u8>, &'static [u8])>> {
        let fail = |error| failed(eval, file, pos, error);
        let Source::Disk { origin, included } = self.source(eval, file, true, pos)?.1 else {
            return Err(fail(io::ErrorKind::NotADirectory.into()));
        };
        let mut entries = Vec::new();
        for entry in fs::read_dir(origin).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            if included
                .as_ref()
                .is_some_and(|set| !set.contains(&entry.path()))
            {
                continue;
            }
            entries.push((
                entry.file_name().as_bytes().to_vec(),
                type_name(entry.file_type().map_err(fail)?),
            ));
        }
        Ok(entries)
    }

    pub(crate) fn read_resolved(
        &self,
        eval: &Eval<'a>,
        file: &[u8],
        pos: Pos,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let (path, source) = self.source(eval, file, true, pos)?;
        let contents = match source {
            Source::Bytes(contents) => contents.to_vec(),
            Source::Disk { origin, .. } | Source::FlatFile(origin) => {
                fs::read(origin).map_err(|error| failed(eval, file, pos, error))?
            }
        };
        Ok((path, contents))
    }

    pub fn read_file(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<Vec<u8>> {
        self.read_resolved(eval, file, pos)
            .map(|(_, contents)| contents)
    }
}
