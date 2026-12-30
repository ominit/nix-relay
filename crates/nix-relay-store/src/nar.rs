use std::{
    fs::{self, File, FileType},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, PermissionsExt},
    },
    path::Path,
};

use crate::hash::{Algorithm, Digest, Hasher};

pub fn flat_hash(path: &Path) -> io::Result<Digest> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }
    let mut file = File::open(path)?;
    let mut sink = Algorithm::Sha256.hasher();
    io::copy(&mut file, &mut sink)?;
    Ok(sink.finish())
}

pub fn regular(kind: FileType) -> bool {
    !(kind.is_dir()
        || kind.is_symlink()
        || kind.is_block_device()
        || kind.is_char_device()
        || kind.is_fifo()
        || kind.is_socket())
}

pub type Filter<'a> = dyn FnMut(&Path, FileType) -> io::Result<bool> + 'a;

pub struct Info {
    pub hash: Digest,
    pub size: u64,
}

struct Archive<W> {
    out: W,
    hash: Hasher,
    size: u64,
}

impl<W: Write> Write for Archive<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out.write_all(buf)?;
        self.hash.update(buf);
        self.size += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl<W: Write> Archive<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            hash: Algorithm::Sha256.hasher(),
            size: 0,
        }
    }

    fn start(out: W) -> io::Result<Self> {
        let mut archive = Self::new(out);
        archive.string(b"nix-archive-1")?;
        Ok(archive)
    }

    fn finish(self) -> Info {
        Info {
            hash: self.hash.finish(),
            size: self.size,
        }
    }

    fn pad(&mut self, size: u64) -> io::Result<()> {
        let padding = size.wrapping_neg() & 7;
        self.write_all(
            [0; 8]
                .get(..usize::try_from(padding).map_err(io::Error::other)?)
                .unwrap_or_default(),
        )
    }

    fn string(&mut self, bytes: &[u8]) -> io::Result<()> {
        let size = bytes.len() as u64;
        self.write_all(&size.to_le_bytes())?;
        self.write_all(bytes)?;
        self.pad(size)
    }

    fn words(&mut self, words: &[&str]) -> io::Result<()> {
        for word in words {
            self.string(word.as_bytes())?;
        }
        Ok(())
    }

    fn regular(
        &mut self,
        file: impl Read,
        size: u64,
        executable: bool,
        expected: Option<&Digest>,
    ) -> io::Result<()> {
        self.words(&["(", "type", "regular"])?;
        if executable {
            self.words(&["executable", ""])?;
        }
        self.string(b"contents")?;
        self.write_all(&size.to_le_bytes())?;
        if let Some(expected) = expected {
            let mut checked = Archive::new(&mut *self);
            if io::copy(&mut file.take(size), &mut checked)? != size
                || &checked.finish().hash != expected
            {
                return Err(io::Error::other("flat source changed during evaluation"));
            }
        } else if io::copy(&mut file.take(size), self)? != size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source file shrank while archiving",
            ));
        }
        self.pad(size)?;
        self.string(b")")
    }

    fn node(
        &mut self,
        path: &Path,
        kind: FileType,
        filter: &mut Option<&mut Filter<'_>>,
        depth: usize,
    ) -> io::Result<()> {
        if depth >= 64 {
            return Err(io::Error::other(format!(
                "path '{}' exceeds maximum NAR directory depth of 64",
                path.display()
            )));
        }
        if regular(kind) {
            let file = File::open(path)?;
            let metadata = file.metadata()?;
            return self.regular(
                file,
                metadata.len(),
                metadata.permissions().mode() & 0o100 != 0,
                None,
            );
        }
        if kind.is_dir() {
            self.words(&["(", "type", "directory"])?;
            let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            entries.sort_by_cached_key(|entry| entry.file_name());
            for entry in entries {
                let child = entry.path();
                let kind = entry.file_type()?;
                if let Some(keep) = filter
                    && !keep(&child, kind)?
                {
                    continue;
                }
                self.words(&["entry", "(", "name"])?;
                self.string(entry.file_name().as_bytes())?;
                self.string(b"node")?;
                self.node(&child, kind, filter, depth + 1)?;
                self.string(b")")?;
            }
        } else if kind.is_symlink() {
            self.words(&["(", "type", "symlink", "target"])?;
            self.string(fs::read_link(path)?.as_os_str().as_bytes())?;
        } else {
            return Err(io::Error::other(format!(
                "file '{}' has an unsupported type",
                path.display()
            )));
        }
        self.string(b")")
    }
}

pub fn write(
    out: impl Write,
    path: &Path,
    mut filter: Option<&mut Filter<'_>>,
) -> io::Result<Info> {
    let mut archive = Archive::start(out)?;
    archive.node(
        path,
        fs::symlink_metadata(path)?.file_type(),
        &mut filter,
        0,
    )?;
    Ok(archive.finish())
}

pub fn write_file(out: impl Write, file: impl Read, size: u64) -> io::Result<Info> {
    let mut archive = Archive::start(out)?;
    archive.regular(file, size, false, None)?;
    Ok(archive.finish())
}

pub fn write_flat(out: impl Write, origin: &Path, expected: Option<&Digest>) -> io::Result<Info> {
    let mut archive = Archive::start(out)?;
    let file = File::open(origin)?;
    let size = file.metadata()?.len();
    archive.regular(file, size, false, expected)?;
    Ok(archive.finish())
}

#[cfg(test)]
mod tests;
