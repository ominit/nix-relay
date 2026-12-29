use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Result, Write},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
};

use serde::Serialize;

pub struct Lines {
    lines: Sender<Vec<u8>>,
}

struct Output {
    path: PathBuf,
    file: File,
    size: u64,
    limit: Option<u64>,
}

impl Lines {
    pub fn open(path: PathBuf, limit: Option<u64>) -> Result<Self> {
        let file = append_to(&path)?;
        let output = Output {
            size: file.metadata()?.len(),
            path,
            file,
            limit,
        };
        let (lines, received) = channel();
        thread::Builder::new()
            .name("lines".to_owned())
            .spawn(move || output.write_all(&received))?;
        Ok(Self { lines })
    }

    pub fn append(&self, value: &impl Serialize) {
        let sent = line(value).and_then(|line| {
            self.lines
                .send(line)
                .map_err(|_closed| ErrorKind::BrokenPipe.into())
        });
        if let Err(error) = sent {
            tracing::warn!(%error, "could not save a line");
        }
    }
}

impl Output {
    fn write_all(mut self, lines: &Receiver<Vec<u8>>) {
        for line in lines {
            if let Err(error) = self.write(&line) {
                tracing::warn!(%error, path = %self.path.display(), "could not save a line");
            }
        }
    }

    fn write(&mut self, line: &[u8]) -> Result<()> {
        let length = line.len() as u64;
        if self.limit.is_some_and(|limit| self.size + length > limit) {
            match std::fs::rename(&self.path, self.path.with_extension("old.jsonl")) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                Ok(()) | Err(_) => {}
            }
            self.file = append_to(&self.path)?;
            self.size = 0;
        }
        self.size += length;
        self.file.write_all(line)
    }
}

pub fn line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(line)
}

fn append_to(path: &Path) -> Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
mod tests;
