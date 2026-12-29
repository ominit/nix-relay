use std::{
    fs::File,
    io::{Read, Seek},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::mpsc::{RecvTimeoutError, Sender, channel},
    time::{Duration, Instant},
};

use nix_relay_protocol::Sampled;
use tokio::task::JoinHandle;

const INTERVAL: Duration = Duration::from_millis(50);
const CGROUPS: &str = "/nix/var/nix/cgroups";

pub struct Sampler {
    stop: Sender<()>,
    task: JoinHandle<Option<Sampled>>,
}

impl Sampler {
    pub fn start(target_drv: &str) -> Self {
        let (stop, stopped) = channel();
        let watch = Watch::new(CGROUPS.as_ref(), target_drv);
        let task = tokio::task::spawn_blocking(move || {
            let mut watch = watch?;
            while stopped.recv_timeout(INTERVAL) == Err(RecvTimeoutError::Timeout)
                && watch.sample(Instant::now).is_continue()
            {}
            watch.sampled
        });
        Self { stop, task }
    }

    pub async fn finish(self) -> Option<Sampled> {
        drop(self.stop);
        self.task.await.ok().flatten()
    }
}

struct Watch {
    cgroups: PathBuf,
    prefix: String,
    cgroup: Option<Cgroup>,
    last: Instant,
    last_usage: u64,
    sampled: Option<Sampled>,
}

impl Watch {
    fn new(cgroups: &Path, target_drv: &str) -> Option<Self> {
        let name = target_drv.rsplit('/').next().unwrap_or(target_drv);
        let hash = name.split('-').next().unwrap_or(name);
        let prefix = format!("nix-build@{hash}-");
        if Cgroup::find(cgroups, &prefix).is_some() {
            return None;
        }
        Some(Self {
            cgroups: cgroups.to_owned(),
            prefix,
            cgroup: None,
            last: Instant::now(),
            last_usage: 0,
            sampled: None,
        })
    }

    fn sample(&mut self, now: impl Fn() -> Instant) -> ControlFlow<()> {
        let started = now();
        if self.cgroup.is_none() {
            self.cgroup = Cgroup::find(&self.cgroups, &self.prefix);
        }
        if let Some(cgroup) = &mut self.cgroup {
            let Some(usage) = cgroup.cpu_usage() else {
                return ControlFlow::Break(());
            };
            let used = usage.saturating_sub(self.last_usage);
            let millicores = millicores(used, now().saturating_duration_since(self.last));
            if usage > 0 {
                self.sampled = Some(cgroup.read(millicores, self.sampled));
            }
            self.last_usage = usage;
        }
        self.last = started;
        ControlFlow::Continue(())
    }
}

fn millicores(used_micros: u64, elapsed: Duration) -> u64 {
    let used = u128::from(used_micros) * 1000;
    used.checked_div(elapsed.as_micros())
        .and_then(|millicores| u64::try_from(millicores).ok())
        .unwrap_or(0)
}

struct Cgroup {
    cpu: File,
    memory_peak: Option<File>,
    io: Option<File>,
    cpu_pressure: Option<File>,
    memory_pressure: Option<File>,
    io_pressure: Option<File>,
}

impl Cgroup {
    fn find(cgroups: &Path, prefix: &str) -> Option<Self> {
        std::fs::read_dir(cgroups).ok()?.flatten().find_map(|user| {
            let path = std::fs::read_to_string(user.path()).ok()?;
            let path = Path::new(path.trim_end());
            let name = path.file_name()?.to_str()?;
            name.starts_with(prefix).then(|| Self::open(path))?
        })
    }

    fn open(path: &Path) -> Option<Self> {
        let open = |name| File::open(path.join(name)).ok();
        Some(Self {
            cpu: open("cpu.stat")?,
            memory_peak: open("memory.peak"),
            io: open("io.stat"),
            cpu_pressure: open("cpu.pressure"),
            memory_pressure: open("memory.pressure"),
            io_pressure: open("io.pressure"),
        })
    }

    fn cpu_usage(&mut self) -> Option<u64> {
        contents(&mut self.cpu)?
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec "))?
            .parse()
            .ok()
    }

    fn read(&mut self, millicores: u64, before: Option<Sampled>) -> Sampled {
        let io = self.io.as_mut().and_then(contents);
        let bytes = |key| io.as_ref().map(|io| total(io, key));
        Sampled {
            peak_millicores: before.map_or(0, |b| b.peak_millicores).max(millicores),
            peak_memory: self
                .memory_peak
                .as_mut()
                .and_then(contents)
                .and_then(|peak| peak.trim_end().parse().ok())
                .or(before.and_then(|b| b.peak_memory)),
            read: bytes("rbytes=").or(before.and_then(|b| b.read)),
            written: bytes("wbytes=").or(before.and_then(|b| b.written)),
            cpu_wait: waited(&mut self.cpu_pressure).or(before.and_then(|b| b.cpu_wait)),
            memory_wait: waited(&mut self.memory_pressure).or(before.and_then(|b| b.memory_wait)),
            io_wait: waited(&mut self.io_pressure).or(before.and_then(|b| b.io_wait)),
        }
    }
}

fn contents(file: &mut File) -> Option<String> {
    let mut contents = String::new();
    file.rewind().ok()?;
    file.read_to_string(&mut contents).ok()?;
    Some(contents)
}

fn total(io: &str, key: &str) -> u64 {
    io.split_whitespace()
        .filter_map(|field| field.strip_prefix(key)?.parse::<u64>().ok())
        .sum()
}

fn waited(pressure: &mut Option<File>) -> Option<Duration> {
    contents(pressure.as_mut()?)?
        .lines()
        .find_map(|line| line.strip_prefix("some "))?
        .rsplit_once("total=")?
        .1
        .parse()
        .ok()
        .map(Duration::from_micros)
}

#[cfg(test)]
mod tests;
