use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use nix_relay_protocol::{Load, WorkerMessage};

use crate::{
    machine::{STAT, cpu_used, used_memory},
    nix::Outbox,
};

const INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Ledger {
    cpu_micros: AtomicU64,
    memory: AtomicU64,
}

pub struct Tab {
    ledger: Arc<Ledger>,
    memory: u64,
}

impl Tab {
    pub const fn new(ledger: Arc<Ledger>) -> Self {
        Self { ledger, memory: 0 }
    }

    pub fn cpu(&self, used: Duration) {
        let micros = u64::try_from(used.as_micros()).unwrap_or(u64::MAX);
        self.ledger.cpu_micros.fetch_add(micros, Ordering::Relaxed);
    }

    pub fn memory(&mut self, now: u64) {
        self.ledger.memory.fetch_add(now, Ordering::Relaxed);
        self.ledger.memory.fetch_sub(self.memory, Ordering::Relaxed);
        self.memory = now;
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.memory(0);
    }
}

struct Reading {
    at: Instant,
    machine: Duration,
    pool: Duration,
}

impl Reading {
    fn take(stat: &Path, ledger: &Ledger) -> Option<Self> {
        Some(Self {
            at: Instant::now(),
            machine: cpu_used(stat)?,
            pool: Duration::from_micros(ledger.cpu_micros.load(Ordering::Relaxed)),
        })
    }

    fn outside_since(&self, before: &Self) -> Option<u64> {
        let machine = self.machine.saturating_sub(before.machine);
        let pool = self.pool.saturating_sub(before.pool);
        let elapsed = self.at.saturating_duration_since(before.at);
        let outside = machine.saturating_sub(pool).as_nanos() * 1000;
        u64::try_from(outside.checked_div(elapsed.as_nanos())?).ok()
    }
}

pub async fn report(out: Outbox, ledger: Arc<Ledger>, cgroups: bool) {
    let mut before = Reading::take(STAT.as_ref(), &ledger);
    loop {
        tokio::time::sleep(INTERVAL).await;
        let now = Reading::take(STAT.as_ref(), &ledger);
        let outside = (|| {
            Some(Load {
                millicores: now.as_ref()?.outside_since(before.as_ref()?)?,
                memory: used_memory()
                    .ok()?
                    .saturating_sub(ledger.memory.load(Ordering::Relaxed)),
            })
        })();
        before = now;
        let message = WorkerMessage::Load {
            outside: outside.filter(|_| cgroups),
        };
        if out.send(message).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
