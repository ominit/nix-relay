use std::io;

use tokio::{
    io::{AsyncRead, AsyncReadExt},
    task::{JoinHandle, spawn_blocking},
};

pub const CHUNK: usize = 1024 * 1024;
const LEVEL: i32 = 1;

pub struct Compressed<R> {
    source: R,
    pending: Option<JoinHandle<io::Result<Vec<u8>>>>,
}

impl<R: AsyncRead + Unpin + Send> Compressed<R> {
    pub const fn new(source: R) -> Self {
        Self {
            source,
            pending: None,
        }
    }

    pub async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let mut chunk = Vec::with_capacity(CHUNK);
            (&mut self.source)
                .take(CHUNK as u64)
                .read_to_end(&mut chunk)
                .await?;
            let next = (!chunk.is_empty()).then(|| spawn_blocking(move || compress(&chunk)));
            if let Some(ready) = std::mem::replace(&mut self.pending, next) {
                return ready.await?.map(Some);
            }
            if self.pending.is_none() {
                return Ok(None);
            }
        }
    }
}

pub fn compress(chunk: &[u8]) -> io::Result<Vec<u8>> {
    zstd::bulk::compress(chunk, LEVEL)
}

pub fn decompress(chunk: &[u8]) -> io::Result<Vec<u8>> {
    zstd::bulk::decompress(chunk, CHUNK)
}

#[cfg(test)]
mod tests;
