use std::{
    fs::File,
    io::{Read, Seek},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use nix_relay_protocol::Sampled;
use tokio::task::JoinHandle;

use crate::{
    load::{Ledger, Tab},
    machine::{STAT, cpu_used},
};

const INTERVAL: Duration = Duration::from_millis(50);
const WINDOW: Duration = Duration::from_millis(500);
const CGROUPS: &str = "/nix/var/nix/cgroups";

pub struct Sampler {
    stop: Sender<()>,
    task: JoinHandle<Option<Sampled>>,
}

impl Sampler {
    pub fn start(target_drv: &str, ledger: Arc<Ledger>) -> Self {
        let (stop, stopped) = channel();
        let watch = Watch::new(CGROUPS.as_ref(), STAT.as_ref(), ledger, target_drv);
        let task = tokio::task::spawn_blocking(move || {
            let mut watch = watch?;
            while stopped.recv_timeout(INTERVAL) == Err(RecvTimeoutError::Timeout)
                && watch.sample(Instant::now).is_continue()
            {}
            watch.finish(Instant::now())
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
    stat: PathBuf,
    tab: Tab,
    prefix: String,
    cgroup: Option<Cgroup>,
    last: Instant,
    last_usage: u64,
    sampled: Option<Sampled>,
    window: Option<Window>,
    beside: Beside,
}

struct Window {
    started: Instant,
    machine: Duration,
    usage: Duration,
    waited: Duration,
}

#[derive(Default)]
struct Beside {
    watched: Duration,
    others: Duration,
    slowed: Duration,
}

impl Beside {
    fn add(&mut self, from: &Window, to: &Window) {
        let own = to.usage.saturating_sub(from.usage);
        let all = to.machine.saturating_sub(from.machine).max(own);
        let others = all.saturating_sub(own);
        self.watched += to.started.saturating_duration_since(from.started);
        self.others += others;
        if !all.is_zero() {
            let waited = to.waited.saturating_sub(from.waited);
            self.slowed += waited.mul_f64(others.div_duration_f64(all));
        }
    }

    fn percent(&self) -> Option<u64> {
        let cores = std::thread::available_parallelism().ok()?.get() as u128;
        let available = self.watched.as_nanos() * cores;
        u64::try_from((self.others.as_nanos() * 100).checked_div(available)?).ok()
    }
}

impl Watch {
    fn new(cgroups: &Path, stat: &Path, ledger: Arc<Ledger>, target_drv: &str) -> Option<Self> {
        let name = target_drv.rsplit('/').next().unwrap_or(target_drv);
        let hash = name.split('-').next().unwrap_or(name);
        let prefix = format!("nix-build@{hash}-");
        if Cgroup::find(cgroups, &prefix).is_some() {
            return None;
        }
        Some(Self {
            cgroups: cgroups.to_owned(),
            stat: stat.to_owned(),
            tab: Tab::new(ledger),
            prefix,
            cgroup: None,
            last: Instant::now(),
            last_usage: 0,
            sampled: None,
            window: None,
            beside: Beside::default(),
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
            self.tab.cpu(Duration::from_micros(used));
            let millicores = millicores(used, now().saturating_duration_since(self.last));
            if usage > 0 {
                let memory = cgroup.memory();
                self.tab.memory(memory.unwrap_or_default());
                self.sampled = Some(cgroup.read(millicores, memory, self.sampled));
            }
            self.last_usage = usage;
            if self
                .window
                .as_ref()
                .is_none_or(|window| started.saturating_duration_since(window.started) >= WINDOW)
            {
                self.look_beside(started);
            }
        }
        self.last = started;
        ControlFlow::Continue(())
    }

    fn look_beside(&mut self, now: Instant) {
        let next = cpu_used(&self.stat).map(|machine| Window {
            started: now,
            machine,
            usage: Duration::from_micros(self.last_usage),
            waited: self
                .sampled
                .and_then(|sampled| sampled.cpu_wait)
                .unwrap_or_default(),
        });
        if let (Some(from), Some(to)) = (&self.window, &next) {
            self.beside.add(from, to);
        }
        self.window = next;
    }

    fn finish(mut self, now: Instant) -> Option<Sampled> {
        if self.cgroup.is_some() {
            self.look_beside(now);
        }
        Some(Sampled {
            slowed: Some(self.beside.slowed),
            others_percent: self.beside.percent(),
            ..self.sampled?
        })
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
    memory: Option<File>,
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
            memory: open("memory.stat"),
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

    fn memory(&mut self) -> Option<u64> {
        let stat = contents(self.memory.as_mut()?)?;
        let kind = |name| -> Option<u64> {
            stat.lines()
                .find_map(|line| line.strip_prefix(name))?
                .parse()
                .ok()
        };
        kind("anon ")?.checked_add(kind("shmem ")?)
    }

    fn read(&mut self, millicores: u64, memory: Option<u64>, before: Option<Sampled>) -> Sampled {
        let io = self.io.as_mut().and_then(contents);
        let bytes = |key| io.as_ref().map(|io| total(io, key));
        Sampled {
            peak_millicores: before.map_or(0, |b| b.peak_millicores).max(millicores),
            peak_memory: memory.max(before.and_then(|b| b.peak_memory)),
            read: bytes("rbytes=").or(before.and_then(|b| b.read)),
            written: bytes("wbytes=").or(before.and_then(|b| b.written)),
            cpu_wait: waited(&mut self.cpu_pressure).or(before.and_then(|b| b.cpu_wait)),
            memory_wait: waited(&mut self.memory_pressure).or(before.and_then(|b| b.memory_wait)),
            io_wait: waited(&mut self.io_pressure).or(before.and_then(|b| b.io_wait)),
            slowed: None,
            others_percent: None,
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
