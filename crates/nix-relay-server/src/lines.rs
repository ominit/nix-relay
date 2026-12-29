use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Result, Seek, SeekFrom, Write},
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
    limit: u64,
    torn: bool,
}

impl Lines {
    pub fn open(path: PathBuf, limit: u64) -> Result<Self> {
        let file = append_to(&path)?;
        let output = Output {
            size: file.metadata()?.len(),
            path,
            file,
            limit,
            torn: true,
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
        if self.size + length > self.limit {
            match std::fs::rename(&self.path, rotated(&self.path)) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                Ok(()) | Err(_) => {}
            }
            self.file = append_to(&self.path)?;
            self.size = 0;
        }
        if self.torn {
            end_torn_line(&mut self.file)?;
        }
        self.size += length;
        let written = self.file.write_all(line);
        self.torn = written.is_err();
        written
    }
}

fn line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(line)
}

pub fn rotated(path: &Path) -> PathBuf {
    path.with_extension("old.jsonl")
}

fn append_to(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(path)
}

fn end_torn_line(file: &mut File) -> Result<()> {
    if file.metadata()?.len() == 0 {
        return Ok(());
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last != *b"\n" {
        file.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
