use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    time::Duration,
};

use nix_relay_protocol::{Usage, store_path_name};
use serde::{Deserialize, Serialize};

use self::{journal::Journal, speed::speeds};

mod journal;
mod speed;

const KEPT_RUNS: usize = 10;
const UNKNOWN_TIME: Duration = Duration::from_secs(10);
const AVERAGE_SPEED: f64 = 1.0;

type Runs = BTreeMap<String, VecDeque<Run>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Run {
    machine: String,
    transfer: Duration,
    build: Duration,
    cpu: Option<Duration>,
}

#[derive(Default)]
pub struct History {
    runs: Runs,
    speeds: BTreeMap<String, f64>,
    average: Option<Duration>,
    learned: usize,
    new: usize,
    journal: Option<Journal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    pub time: Duration,
    pub millicores: Option<u64>,
}

impl History {
    pub fn open(dir: Option<&Path>) -> Self {
        let mut history = Self::default();
        if let Some(dir) = dir {
            history.journal = journal::open(dir, &mut history.runs);
        }
        history.learn();
        history
    }

    pub fn record(&mut self, drv: &str, machine: &str, usage: &Usage) {
        let name = key(drv);
        let run = Run {
            machine: machine.to_owned(),
            transfer: usage.fetch.saturating_add(usage.push),
            build: usage.build,
            cpu: cpu(usage),
        };
        if let Some(journal) = &self.journal {
            journal.append(&name, &run);
        }
        keep(&mut self.runs, name, run);
        self.new += 1;
        if self.new >= self.learned / 20 {
            self.learn();
        }
    }

    fn learn(&mut self) {
        self.speeds = speeds(&self.runs);
        self.average = self.mean_time(self.runs.values().flatten());
        self.learned = self.runs.values().map(VecDeque::len).sum();
        self.new = 0;
    }

    pub fn speed(&self, machine: &str) -> f64 {
        self.speeds.get(machine).copied().unwrap_or(AVERAGE_SPEED)
    }

    pub fn estimate(&self, drv: &str) -> Estimate {
        let runs = self.runs.get(&key(drv));
        Estimate {
            time: runs
                .and_then(|runs| self.mean_time(runs))
                .or(self.average)
                .unwrap_or(UNKNOWN_TIME),
            millicores: runs.and_then(|runs| runs.iter().filter_map(Run::millicores).max()),
        }
    }

    fn mean_time<'a>(&self, runs: impl IntoIterator<Item = &'a Run>) -> Option<Duration> {
        let mut total = 0.0;
        let mut count = 0.0;
        for run in runs {
            total +=
                run.transfer.as_secs_f64() + run.build.as_secs_f64() * self.speed(&run.machine);
            count += 1.0;
        }
        Duration::try_from_secs_f64(total / count).ok()
    }
}

impl Run {
    fn millicores(&self) -> Option<u64> {
        let millicores = (self.cpu?.as_nanos() * 1000).checked_div(self.build.as_nanos())?;
        u64::try_from(millicores).ok()
    }
}

pub fn cpu(usage: &Usage) -> Option<Duration> {
    usage.cpu_user?.checked_add(usage.cpu_system?)
}

fn keep(runs: &mut Runs, name: String, run: Run) {
    let runs = runs.entry(name).or_default();
    if runs.len() == KEPT_RUNS {
        runs.pop_front();
    }
    runs.push_back(run);
}

pub fn key(drv: &str) -> String {
    let mut parts = store_path_name(drv).split('-');
    let mut key = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if part.starts_with(|c: char| c.is_ascii_digit()) {
            key.push_str(extension(part));
        } else {
            key.push('-');
            key.push_str(part);
        }
    }
    key
}

fn extension(version: &str) -> &str {
    version
        .match_indices('.')
        .map(|(dot, _)| version.split_at(dot).1)
        .find(|rest| rest.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
