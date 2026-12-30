use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::Path,
    process::{Command, Stdio},
};

use nix_relay_store::{drv::STORE, nar};

use super::{Item, Method, Source, Store, os};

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
                os(self.path).display()
            )));
        }
        Ok(info)
    }

    fn cache(&self, dir: &Path) -> io::Result<()> {
        let path = std::str::from_utf8(self.path).map_err(io::Error::other)?;
        let hash = path
            .strip_prefix(STORE)
            .and_then(|base| base.get(..32))
            .ok_or_else(|| io::Error::other("invalid store path"))?;
        let mut out = BufWriter::new(File::create(dir.join(format!("{hash}.nar")))?);
        let info = self.write_nar(&mut out)?;
        out.flush()?;
        let nar_hash = info.hash.nix32();
        let size = info.size;
        let refs = self
            .references
            .iter()
            .map(|s| s.strip_prefix(STORE).unwrap_or(s))
            .collect::<Vec<_>>()
            .join(" ");
        let kind = match self.method {
            Method::NixArchive => "fixed:r",
            Method::Flat => "fixed",
            Method::Text => "text",
            Method::Git => "fixed:git",
        };
        let content = self.hash.nix32();
        fs::write(
            dir.join(format!("{hash}.narinfo")),
            format!(
                "StorePath: {path}\nURL: {hash}.nar\nCompression: none\nFileHash: sha256:{nar_hash}\nFileSize: {size}\nNarHash: sha256:{nar_hash}\nNarSize: {size}\nReferences: {refs}\nCA: {kind}:sha256:{content}\n"
            ),
        )
    }
}

impl Store<'_> {
    pub fn import(&self) -> io::Result<()> {
        let cache = tempfile::tempdir()?;
        let dir = cache.path();
        fs::write(
            dir.join("nix-cache-info"),
            format!("StoreDir: {}\n", STORE.trim_end_matches('/')),
        )?;
        let mut paths = Vec::new();
        for item in self.items() {
            if fs::symlink_metadata(os(item.path)).is_ok() {
                continue;
            }
            item.cache(dir)?;
            paths.extend_from_slice(item.path);
            paths.push(b'\n');
        }
        if paths.is_empty() {
            return Ok(());
        }
        let mut child = Command::new("nix")
            .args(["copy", "--no-recursive", "--stdin", "--from"])
            .arg(format!("file://{}", dir.display()))
            .stdin(Stdio::piped())
            .spawn()?;
        let sent = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no stdin for nix copy"))?
            .write_all(&paths);
        let status = child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!("nix copy failed with {status}")));
        }
        sent
    }
}
