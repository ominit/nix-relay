use std::{
    fs::File,
    io::{BufWriter, ErrorKind, Result, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{Run, Runs, keep};
use crate::lines::{Lines, line};

const FILE: &str = "history.jsonl";
const COMPACTED: &str = "history.jsonl.new";

#[derive(Serialize, Deserialize)]
struct Line<Name, Run> {
    name: Name,
    #[serde(flatten)]
    run: Run,
}

pub struct Journal(Lines);

impl Journal {
    pub fn append(&self, name: &str, run: &Run) {
        self.0.append(&Line { name, run });
    }
}

pub fn open(dir: &Path, runs: &mut Runs) -> Option<Journal> {
    let path = dir.join(FILE);
    match std::fs::read(&path) {
        Ok(saved) => {
            load(&saved, runs);
            if let Err(error) = compact(dir, runs) {
                tracing::warn!(%error, "could not compact the build history");
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not read the build history")
        }
    }
    match Lines::open(path, None) {
        Ok(lines) => Some(Journal(lines)),
        Err(error) => {
            tracing::warn!(%error, "keeping new build times in memory only");
            None
        }
    }
}

fn load(saved: &[u8], runs: &mut Runs) {
    for (number, line) in saved.split(|&byte| byte == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<Line<String, Run>>(line) {
            Ok(Line { name, run }) => keep(runs, name, run),
            Err(error) => {
                tracing::warn!(%error, line = number + 1, "skipping an unreadable line of the build history");
            }
        }
    }
}

fn compact(dir: &Path, runs: &Runs) -> Result<()> {
    let compacted = dir.join(COMPACTED);
    let mut file = BufWriter::new(File::create(&compacted)?);
    for (name, runs) in runs {
        for run in runs {
            file.write_all(&line(&Line { name, run })?)?;
        }
    }
    file.into_inner()?.sync_all()?;
    std::fs::rename(compacted, dir.join(FILE))
}

#[cfg(test)]
mod tests;
