use std::{io::ErrorKind, path::Path};

use serde::{Deserialize, Serialize};

use super::Run;
use crate::lines::{Lines, rotated};

const FILE: &str = "history.jsonl";
const LIMIT: u64 = 16 * 1024 * 1024;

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

pub fn open(dir: &Path, mut keep: impl FnMut(String, Run)) -> Option<Journal> {
    let path = dir.join(FILE);
    for path in [&rotated(&path), &path] {
        match std::fs::read(path) {
            Ok(saved) => load(&saved, &mut keep),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read the build history");
            }
        }
    }
    match Lines::open(path, LIMIT) {
        Ok(lines) => Some(Journal(lines)),
        Err(error) => {
            tracing::warn!(%error, "keeping new build times in memory only");
            None
        }
    }
}

fn load(saved: &[u8], keep: &mut impl FnMut(String, Run)) {
    for (number, line) in saved.split(|&byte| byte == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<Line<String, Run>>(line) {
            Ok(Line { name, run }) => keep(name, run),
            Err(error) => {
                tracing::warn!(%error, line = number + 1, "skipping an unreadable line of the build history");
            }
        }
    }
}

#[cfg(test)]
mod tests;
