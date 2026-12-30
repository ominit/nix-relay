use std::{marker::PhantomData, os::unix::ffi::OsStrExt, path::Path};

use crate::{
    error::{Error, Result},
    eval::Eval,
    path,
    pos::Pos,
    value::Context,
};

#[derive(Default)]
pub struct Store<'a> {
    marker: PhantomData<&'a ()>,
}

fn os(path: &[u8]) -> &Path {
    Path::new(std::ffi::OsStr::from_bytes(path))
}

impl<'a> Store<'a> {
    pub fn read_file(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<Vec<u8>> {
        std::fs::read(os(file)).map_err(|error| failed(eval, file, pos, &error))
    }

    pub fn is_dir(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<bool> {
        match std::fs::symlink_metadata(os(file)) {
            Ok(metadata) => Ok(metadata.is_dir()),
            Err(error) => Err(failed(eval, file, pos, &error)),
        }
    }

    pub fn resolve(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<Vec<u8>> {
        const MAX_LINKS: usize = 1024;
        let mut file = path::canonical(file);
        for _ in 0..MAX_LINKS {
            let metadata = std::fs::symlink_metadata(os(&file))
                .map_err(|error| failed(eval, &file, pos, &error))?;
            if !metadata.is_symlink() {
                return Ok(file);
            }
            let target =
                std::fs::read_link(os(&file)).map_err(|error| failed(eval, &file, pos, &error))?;
            file = path::join(path::parent(&file), target.as_os_str().as_bytes());
        }
        Err(Error::eval(
            pos,
            format!(
                "too many symbolic links encountered while traversing the path '{}'",
                String::from_utf8_lossy(&file)
            ),
        ))
    }

    pub fn realise(&self, _eval: &Eval<'a>, _contexts: &[Context<'a>], _pos: Pos) -> Result<()> {
        Ok(())
    }

    pub fn add_text(
        &self,
        eval: &Eval<'a>,
        name: &str,
        contents: &[u8],
        references: &std::collections::BTreeSet<String>,
        pos: Pos,
    ) -> Result<&'a [u8]> {
        let digest = nix_relay_store::hash::Algorithm::Sha256.digest(contents);
        nix_relay_store::content::fixed_output_path(
            name,
            nix_relay_store::content::Method::Text,
            &digest,
            references,
        )
        .map(|path| &*eval.arena.alloc_slice_copy(path.as_bytes()))
        .map_err(|error| Error::eval(pos, error.to_string()))
    }

    pub fn copy_path(&self, eval: &Eval<'a>, file: &[u8], pos: Pos) -> Result<&'a [u8]> {
        Err(eval.missing(file, pos))
    }
}

fn failed(eval: &Eval<'_>, file: &[u8], pos: Pos, error: &std::io::Error) -> Box<Error> {
    if error.kind() == std::io::ErrorKind::NotFound {
        return eval.missing(file, pos);
    }
    Error::eval(
        pos,
        format!("reading '{}': {error}", String::from_utf8_lossy(file)),
    )
}
