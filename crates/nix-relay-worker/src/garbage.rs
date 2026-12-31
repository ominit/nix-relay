use std::{fs::File, path::Path, time::Duration};

use color_eyre::eyre::{Result, WrapErr};
use rustix::fs::statvfs;

use crate::nix;

const STORE: &str = "/nix/store";
const LOCK: &str = "/nix/var/nix/gc.lock";
const INTERVAL: Duration = Duration::from_secs(5);

struct Limits {
    least: u64,
    enough: u64,
}

impl Limits {
    async fn read() -> Result<Self> {
        Ok(Self {
            least: size("min-free").await?,
            enough: size("max-free").await?,
        })
    }

    const fn to_free(&self, free: u64, left: u64) -> Option<u64> {
        let still_as_left = free > left - left / 32;
        if free >= self.least || free >= self.enough || still_as_left {
            None
        } else {
            Some(self.enough - free)
        }
    }
}

async fn size(setting: &str) -> Result<u64> {
    let size = nix::config(setting).await?;
    size.parse()
        .wrap_err_with(|| format!("reading {setting} from {size}"))
}

pub async fn collect() {
    let limits = match Limits::read().await {
        Ok(limits) => limits,
        Err(error) => {
            tracing::warn!("not collecting garbage: {error:#}");
            return;
        }
    };
    let mut left = u64::MAX;
    loop {
        tokio::time::sleep(INTERVAL).await;
        let Some(free) = free() else { continue };
        let Some(bytes) = limits.to_free(free, left) else {
            continue;
        };
        if is_running(Path::new(LOCK)) {
            continue;
        }
        tracing::info!(free, bytes, "collecting garbage");
        let mut command = nix::command("nix");
        command.args(["store", "gc", "--quiet", "--max", &bytes.to_string()]);
        if let Err(error) = nix::output(command).await {
            tracing::warn!("collecting garbage failed: {error:#}");
        }
        left = self::free().unwrap_or(u64::MAX);
    }
}

fn free() -> Option<u64> {
    let store = statvfs(STORE).ok()?;
    store.f_bavail.checked_mul(store.f_frsize)
}

fn is_running(lock: &Path) -> bool {
    File::open(lock).is_ok_and(|lock| lock.try_lock_shared().is_err())
}

#[cfg(test)]
mod tests;
