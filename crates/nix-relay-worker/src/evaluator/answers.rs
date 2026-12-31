use std::{
    io::{self, Write},
    path::PathBuf,
};

use nix_relay_store::hash::{hex, sha256};
use tempfile::NamedTempFile;

pub struct Answers {
    directory: PathBuf,
}

impl Answers {
    pub const fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn file(&self, question: &str) -> PathBuf {
        self.directory.join(hex(&sha256(question)))
    }

    pub fn get(&self, question: &str) -> Option<String> {
        std::fs::read_to_string(self.file(question)).ok()
    }

    pub fn remember(&self, question: &str, answer: &str) -> io::Result<()> {
        let mut file = NamedTempFile::new_in(&self.directory)?;
        file.write_all(answer.as_bytes())?;
        file.persist(self.file(question))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
