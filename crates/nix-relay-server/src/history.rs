use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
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
const MOST_SLOWED: f64 = 0.9;
const QUIET_PERCENT: u64 = 25;

type Runs = BTreeMap<String, VecDeque<Run>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Run {
    recipe: String,
    machine: String,
    transfer: Duration,
    build: Duration,
    cpu: Option<Duration>,
    slowed: Option<Duration>,
    others_percent: Option<u64>,
    memory: Option<u64>,
}

#[derive(Default)]
pub struct History {
    runs: Runs,
    recipes: Runs,
    speeds: BTreeMap<String, f64>,
    average: Option<Duration>,
    usual_millicores: u64,
    learned: usize,
    new: usize,
    journal: Option<Journal>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    pub time: Duration,
    pub millicores: Option<u64>,
    pub usual_millicores: u64,
    pub memory: Option<u64>,
    average: Option<Took>,
    machines: BTreeMap<String, Took>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Took {
    pub transfer: f64,
    pub build: f64,
}

impl Estimate {
    pub fn on(&self, machine: &str) -> Option<Took> {
        self.machines.get(machine).copied()
    }

    pub fn on_average(&self) -> Took {
        self.average.unwrap_or(Took {
            transfer: 0.0,
            build: self.time.as_secs_f64(),
        })
    }
}

impl History {
    pub fn open(dir: Option<&Path>) -> Self {
        let mut history = Self::default();
        if let Some(dir) = dir {
            history.journal = journal::open(dir, |name, run| history.keep(name, run));
        }
        history.learn();
        history
    }

    pub fn record(&mut self, drv: &str, recipe: &str, machine: &str, usage: &Usage) {
        let name = key(drv);
        let run = Run {
            recipe: recipe.to_owned(),
            machine: machine.to_owned(),
            transfer: usage.fetch.saturating_add(usage.push),
            build: usage.build,
            cpu: cpu(usage),
            slowed: usage.sampled.and_then(|sampled| sampled.slowed),
            others_percent: usage.sampled.and_then(|sampled| sampled.others_percent),
            memory: usage.sampled.and_then(|sampled| sampled.peak_memory),
        };
        if let Some(journal) = &self.journal {
            journal.append(&name, &run);
        }
        self.keep(name, run);
        self.new += 1;
        if self.new >= self.learned / 20 {
            self.learn();
        }
    }

    fn keep(&mut self, name: String, run: Run) {
        keep(&mut self.recipes, run.recipe.clone(), run.clone());
        keep(&mut self.runs, name, run);
    }

    fn learn(&mut self) {
        self.speeds = speeds(&self.recipes);
        self.average = self
            .mean(self.runs.values().flatten())
            .and_then(|took| took.total());
        self.usual_millicores = usual_millicores(self.runs.values().flatten());
        self.learned = self.runs.values().map(VecDeque::len).sum();
        self.new = 0;
    }

    pub fn speed(&self, machine: &str) -> f64 {
        self.speeds.get(machine).copied().unwrap_or(AVERAGE_SPEED)
    }

    pub fn estimate(&self, drv: &str, recipe: &str) -> Estimate {
        let runs = self.recipes.get(recipe);
        let runs = runs.or_else(|| self.runs.get(&key(drv)));
        let runs = || runs.into_iter().flatten();
        let average = self.mean(runs());
        let machines: BTreeSet<&String> = runs().map(|run| &run.machine).collect();
        Estimate {
            time: average
                .and_then(|took| took.total())
                .or(self.average)
                .unwrap_or(UNKNOWN_TIME),
            millicores: runs().filter_map(Run::millicores).max(),
            usual_millicores: self.usual_millicores,
            memory: runs().filter_map(|run| run.memory).max(),
            average,
            machines: machines
                .into_iter()
                .filter_map(|machine| {
                    let took = mean(runs().filter(|run| run.machine == *machine), |_| 1.0)?;
                    Some((machine.clone(), took))
                })
                .collect(),
        }
    }

    fn mean<'a>(&self, runs: impl IntoIterator<Item = &'a Run>) -> Option<Took> {
        mean(runs, |run| self.speed(&run.machine))
    }
}

fn mean<'a>(runs: impl IntoIterator<Item = &'a Run>, speed: impl Fn(&Run) -> f64) -> Option<Took> {
    let (mut transfer, mut build, mut count) = (0.0, 0.0, 0.0);
    for run in runs {
        transfer += run.transfer.as_secs_f64();
        build += run.undisturbed().as_secs_f64() * speed(run);
        count += 1.0;
    }
    (count > 0.0).then_some(Took {
        transfer: transfer / count,
        build: build / count,
    })
}

fn usual_millicores<'a>(runs: impl Iterator<Item = &'a Run>) -> u64 {
    let (mut cpu, mut time) = (Duration::ZERO, Duration::ZERO);
    for run in runs {
        if let Some(used) = run.cpu {
            cpu = cpu.saturating_add(used);
            time = time.saturating_add(run.undisturbed());
        }
    }
    millicores(cpu, time).unwrap_or_default()
}

fn millicores(cpu: Duration, time: Duration) -> Option<u64> {
    let millicores = (cpu.as_nanos() * 1000).checked_div(time.as_nanos())?;
    u64::try_from(millicores).ok()
}

impl Took {
    fn total(self) -> Option<Duration> {
        Duration::try_from_secs_f64(self.transfer + self.build).ok()
    }
}

impl Run {
    fn undisturbed(&self) -> Duration {
        let slowed = self.slowed.unwrap_or_default();
        self.build
            .saturating_sub(slowed.min(self.build.mul_f64(MOST_SLOWED)))
    }

    fn is_quiet(&self) -> bool {
        self.others_percent
            .is_some_and(|percent| percent <= QUIET_PERCENT)
    }

    fn millicores(&self) -> Option<u64> {
        millicores(self.cpu?, self.undisturbed())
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
