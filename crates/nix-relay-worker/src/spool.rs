use std::path::Path;

use color_eyre::eyre::{Result, WrapErr};
use nix_relay_protocol::transfer::decompress;
use tempfile::NamedTempFile;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
    task::spawn_blocking,
};

const READ_SIZE: usize = 256 * 1024;

pub async fn forward(
    mut chunks: mpsc::Receiver<Vec<u8>>,
    dir: &Path,
    sink: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    let file = NamedTempFile::new_in(dir).wrap_err("creating a file for the received data")?;
    let mut reader = BufReader::with_capacity(READ_SIZE, File::from_std(file.reopen()?));
    let mut writer = File::from_std(file.into_file());
    let (written, mut available) = watch::channel(0);

    let fill = async move {
        while let Some(chunk) = chunks.recv().await {
            let chunk = spawn_blocking(move || decompress(&chunk)).await??;
            writer.write_all(&chunk).await?;
            writer.flush().await?;
            written.send_modify(|written| *written += chunk.len() as u64);
        }
        Ok(())
    };
    let drain = async {
        let mut sent = 0;
        while available.changed().await.is_ok() {
            let end = *available.borrow_and_update();
            tokio::io::copy_buf(&mut (&mut reader).take(end - sent), sink).await?;
            sent = end;
        }
        sink.shutdown().await?;
        Ok(())
    };
    tokio::try_join!(fill, drain).map(|((), ())| ())
}

#[cfg(test)]
mod tests;
