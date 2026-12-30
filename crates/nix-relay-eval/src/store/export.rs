use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::Path,
};

use nix_relay_store::nar;

use super::{Item, Method, Source, Store};

impl Item<'_> {
    pub fn write_nar(&self, out: impl Write) -> io::Result<nar::Info> {
        let info = match &self.source {
            Source::Bytes(contents) => nar::write_file(out, *contents, contents.len() as u64)?,
            Source::FlatFile(origin) => nar::write_flat(
                out,
                origin,
                (self.method == Method::Flat).then_some(&self.hash),
            )?,
            Source::Disk { origin, included } => {
                let mut keep =
                    |path: &Path, _| Ok(included.as_ref().is_none_or(|set| set.contains(path)));
                nar::write(out, origin, Some(&mut keep))?
            }
        };
        if self.method == Method::NixArchive && info.hash != self.hash {
            return Err(io::Error::other(format!(
                "source for '{}' changed during evaluation",
                String::from_utf8_lossy(self.path)
            )));
        }
        Ok(info)
    }

    fn content_address(&self) -> String {
        let method = match self.method {
            Method::NixArchive => "fixed:r",
            Method::Flat => "fixed",
            Method::Text => "text",
            Method::Git => "fixed:git",
        };
        format!(
            "{method}:{}:{}",
            self.hash.algorithm.name(),
            self.hash.nix32()
        )
    }

    fn export(&self, out: &mut impl Write) -> io::Result<()> {
        let info = self.write_nar(io::sink())?;
        string(out, self.path)?;
        string(out, b"")?;
        string(out, info.hash.base16().as_bytes())?;
        number(out, self.references.len() as u64)?;
        for reference in &self.references {
            string(out, reference.as_bytes())?;
        }
        number(out, 0)?;
        number(out, info.size)?;
        number(out, 0)?;
        number(out, 0)?;
        string(out, self.content_address().as_bytes())?;
        self.write_nar(out)?;
        Ok(())
    }
}

impl Store<'_> {
    pub fn closure(&self, paths: impl IntoIterator<Item = String>) -> BTreeSet<String> {
        let items = self.items.borrow();
        let mut found = BTreeSet::new();
        let mut queue: Vec<String> = paths.into_iter().collect();
        while let Some(path) = queue.pop() {
            if found.contains(&path) {
                continue;
            }
            if let Some(item) = items.get(path.as_bytes()) {
                queue.extend(item.references.iter().cloned());
            }
            found.insert(path);
        }
        found
    }

    pub fn export(&self, paths: &BTreeSet<String>, out: &mut impl Write) -> io::Result<()> {
        let items: Vec<_> = self
            .items()
            .into_iter()
            .filter(|item| str::from_utf8(item.path).is_ok_and(|path| paths.contains(path)))
            .collect();
        if items.len() != paths.len() {
            let unknown = paths
                .iter()
                .find(|path| !items.iter().any(|item| item.path == path.as_bytes()));
            return Err(io::Error::other(format!(
                "path '{}' is not in the store and was not made by this evaluation",
                unknown.map_or("", String::as_str)
            )));
        }
        number(out, items.len() as u64)?;
        for item in items {
            item.export(out)?;
        }
        Ok(())
    }
}

fn number(out: &mut impl Write, value: u64) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn string(out: &mut impl Write, value: &[u8]) -> io::Result<()> {
    number(out, value.len() as u64)?;
    out.write_all(value)?;
    let padding = value.len().next_multiple_of(8) - value.len();
    out.write_all([0; 8].get(..padding).unwrap_or_default())
}
