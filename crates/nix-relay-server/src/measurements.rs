use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use nix_relay_protocol::{
    BuildId, BuildResult, ClientEvent, ClientMessage, DrvPath, Outcome, Priority, Usage,
    WorkerInfo, WorkerMessage,
};
use serde::Serialize;

use crate::{
    history::key,
    lines::Lines,
    relay::Event,
    scheduler::{Action, WorkerId},
};

const FILE: &str = "measurements.jsonl";
const LIMIT: u64 = 100 * 1024 * 1024;

pub enum Note {
    Ready(DrvPath),
    Dropped(DrvPath),
    Sent(WorkerId, Sent),
}

#[derive(Serialize)]
pub struct Sent {
    pub drv: DrvPath,
    pub builds: Vec<BuildId>,
    pub priority: Priority,
    pub time: Duration,
    pub millicores: Option<u64>,
    pub chain: Duration,
    pub running: Vec<DrvPath>,
}

pub struct Measurements {
    lines: Lines,
    workers: HashMap<WorkerId, WorkerInfo>,
    ready: HashMap<DrvPath, u64>,
    running: HashMap<(WorkerId, DrvPath), Running>,
    builds: HashMap<BuildId, Build>,
}

struct Running {
    step: Sent,
    ready: Option<u64>,
    sent: u64,
}

#[derive(Serialize)]
struct Build {
    priority: Priority,
    submitted: u64,
    evaluating: Option<u64>,
    evaluated: Option<u64>,
    planned: Option<u64>,
    steps: usize,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record<'a> {
    Step {
        #[serde(flatten)]
        step: &'a Sent,
        key: String,
        machine: &'a str,
        worker: &'a str,
        cores: usize,
        jobs: usize,
        memory: u64,
        ready: Option<u64>,
        sent: u64,
        finished: u64,
        error: Option<&'a str>,
        usage: Option<&'a Usage>,
    },
    Build {
        build: BuildId,
        #[serde(flatten)]
        times: &'a Build,
        finished: u64,
        outcome: &'a str,
    },
}

impl Measurements {
    pub fn open(dir: &Path) -> Option<Self> {
        match Lines::open(dir.join(FILE), Some(LIMIT)) {
            Ok(lines) => Some(Self {
                lines,
                workers: HashMap::new(),
                ready: HashMap::new(),
                running: HashMap::new(),
                builds: HashMap::new(),
            }),
            Err(error) => {
                tracing::warn!(%error, "not saving measurements");
                None
            }
        }
    }

    pub fn before(&mut self, event: &Event, now: u64) {
        if let Event::WorkerJoined { id, info, .. } = event {
            self.workers.insert(*id, info.clone());
        } else if let Event::WorkerLeft { id } = event {
            self.workers.remove(id);
            self.running.retain(|(worker, _), _| worker != id);
        } else if let Event::Worker { id, message } = event {
            if let WorkerMessage::Built { drv, result } = message {
                self.step_finished(*id, drv, result, now);
            } else if let WorkerMessage::Evaluated { build, .. } = message
                && let Some(build) = self.builds.get_mut(build)
            {
                build.evaluated = Some(now);
            }
        } else if let Event::Client { build, message } = event
            && let ClientMessage::Submit { priority, .. } = message
        {
            self.builds.insert(
                *build,
                Build {
                    priority: *priority,
                    submitted: now,
                    evaluating: None,
                    evaluated: None,
                    planned: None,
                    steps: 0,
                },
            );
        } else if let Event::ClientLeft { build } = event {
            self.build_finished(*build, "cancelled", now);
        }
    }

    pub fn after(&mut self, notes: Vec<Note>, actions: &[Action], now: u64) {
        for note in notes {
            match note {
                Note::Ready(drv) => {
                    self.ready.insert(drv, now);
                }
                Note::Dropped(drv) => {
                    self.ready.remove(&drv);
                }
                Note::Sent(worker, step) => {
                    let running = Running {
                        ready: self.ready.remove(&step.drv),
                        sent: now,
                        step,
                    };
                    self.running
                        .insert((worker, running.step.drv.clone()), running);
                }
            }
        }
        for action in actions {
            if let Action::Client(build, event) = action {
                self.client_event(*build, event, now);
            }
        }
    }

    fn client_event(&mut self, id: BuildId, event: &ClientEvent, now: u64) {
        if let ClientEvent::Finished { outcome } = event {
            let outcome = match outcome {
                Outcome::Succeeded { .. } => "succeeded",
                Outcome::Failed { .. } => "failed",
            };
            self.build_finished(id, outcome, now);
        } else if let Some(build) = self.builds.get_mut(&id) {
            if let ClientEvent::Evaluating { .. } = event {
                build.evaluating = Some(now);
            } else if let ClientEvent::Planned { derivations } = event {
                build.planned.get_or_insert(now);
                build.steps += derivations;
            }
        }
    }

    fn step_finished(&mut self, id: WorkerId, drv: &str, result: &BuildResult, now: u64) {
        let Some(Running { step, ready, sent }) = self.running.remove(&(id, drv.to_owned())) else {
            return;
        };
        let Some(worker) = self.workers.get(&id) else {
            return;
        };
        let (usage, error) = match result {
            BuildResult::Succeeded { usage, .. } => (usage.as_deref(), None),
            BuildResult::Failed { error } => (None, Some(error.as_str())),
        };
        self.lines.append(&Record::Step {
            key: key(drv),
            step: &step,
            machine: &worker.machine,
            worker: &worker.name,
            cores: worker.cores,
            jobs: worker.jobs,
            memory: worker.memory,
            ready,
            sent,
            finished: now,
            error,
            usage,
        });
    }

    fn build_finished(&mut self, id: BuildId, outcome: &str, now: u64) {
        if let Some(times) = self.builds.remove(&id) {
            self.lines.append(&Record::Build {
                build: id,
                times: &times,
                finished: now,
                outcome,
            });
        }
    }
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
