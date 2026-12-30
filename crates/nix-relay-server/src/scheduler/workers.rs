use std::{cmp::Reverse, collections::BTreeMap};

use nix_relay_protocol::{DrvPath, Job, PlannedDerivation, Priority, WorkerInfo};

use super::{Node, NodeState, Scheduler, WorkerId};
use crate::measurements::{Note, Sent};

const FULL_PERCENT: u64 = 150;
const MOST_CORES: usize = 1 << 16;

pub struct Worker {
    pub info: WorkerInfo,
    pub cache_host: bool,
    pub running: BTreeMap<DrvPath, Running>,
}

pub struct Running {
    pub job: Job,
    pub standing: Standing,
    share: Share,
    order: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Wanted,
    Abandoned,
    Stopping,
}

struct Share {
    millicores: u64,
    priority: Priority,
}

impl Running {
    fn competes_with(&self, step: &Share) -> bool {
        self.standing != Standing::Wanted || self.share.priority >= step.priority
    }
}

impl Worker {
    fn can_build(&self, drv: &PlannedDerivation) -> bool {
        (drv.system == "builtin" || self.info.systems.contains(&drv.system))
            && drv.features.iter().all(|f| self.info.features.contains(f))
    }

    fn jobs(&self) -> usize {
        self.info.jobs.max(1)
    }

    fn free_slots(&self) -> usize {
        self.jobs().saturating_sub(self.running.len())
    }

    fn millicores(&self) -> u64 {
        self.info.cores.min(MOST_CORES) as u64 * 1000
    }

    fn share(&self, node: &Node) -> Share {
        Share {
            millicores: node
                .millicores
                .unwrap_or_else(|| self.millicores() / self.jobs() as u64)
                .min(self.millicores()),
            priority: node.priority,
        }
    }

    fn load(&self, counts: impl Fn(&Running) -> bool) -> u64 {
        let counted = self.running.values().filter(|running| counts(running));
        counted.map(|running| running.share.millicores).sum()
    }

    fn is_light(&self, share: &Share) -> bool {
        share.millicores <= self.millicores() / 2
    }

    pub fn kept_for(&self, node: &Node) -> u64 {
        let share = self.share(node);
        if self.is_light(&share) {
            share.millicores
        } else {
            0
        }
    }

    fn has_room(&self, node: &Node, kept: Option<u64>, stays: impl Fn(&Running) -> bool) -> bool {
        let staying = self.running.values().filter(|running| stays(running));
        if staying.count() >= self.jobs() || self.running.get(&node.spec.drv).is_some_and(&stays) {
            return false;
        }
        let half = self.millicores() / 2;
        let full = self.millicores() * FULL_PERCENT / 100;
        let step = self.share(node);
        let competing = |running: &Running| stays(running) && running.competes_with(&step);
        let load = self.load(competing);
        if self.is_light(&step) {
            let lights = self.load(|other| self.is_light(&other.share) && competing(other));
            load + step.millicores <= full
                && kept.is_none_or(|kept| lights + step.millicores + kept <= half)
        } else {
            load <= half
        }
    }

    fn stops_to_fit(&self, node: &Node, kept: Option<u64>) -> Option<Vec<&Running>> {
        let fits_without = |stopped: &[&Running]| {
            self.has_room(node, kept, |running| {
                running.standing != Standing::Stopping
                    && stopped.iter().all(|other| other.order != running.order)
            })
        };
        let mut stopped: Vec<&Running> = self
            .running
            .values()
            .filter(|running| running.standing == Standing::Abandoned)
            .collect();
        if !fits_without(&stopped) {
            return None;
        }
        stopped.sort_by_key(|running| running.order);
        for running in stopped.clone() {
            let mut fewer = stopped.clone();
            fewer.retain(|other| other.order != running.order);
            if fits_without(&fewer) {
                stopped = fewer;
            }
        }
        Some(stopped)
    }

    fn pace(&self, node: &Node, speed: f64) -> f64 {
        let wanted = node
            .millicores
            .unwrap_or_else(|| self.share(node).millicores);
        let crowd = (self.load(|_| true) as f64 + wanted as f64) / self.millicores() as f64;
        (speed / crowd.max(1.0) * 10.0).round()
    }
}

impl Scheduler {
    pub(super) fn has_free_slot(&self) -> bool {
        self.workers.values().any(|w| w.free_slots() > 0)
    }

    pub(super) fn has_abandoned_step(&self) -> bool {
        self.workers
            .values()
            .flat_map(|w| w.running.values())
            .any(|running| running.standing == Standing::Abandoned)
    }

    pub(super) fn update_running(&mut self) {
        for (&id, worker) in &mut self.workers {
            for (drv, running) in &mut worker.running {
                if running.standing == Standing::Stopping {
                    continue;
                }
                running.standing = Standing::Abandoned;
                if let Some(node) = self.nodes.get(drv)
                    && [NodeState::Waiting, NodeState::Running(id)].contains(&node.state)
                {
                    running.standing = Standing::Wanted;
                    running.share.priority = node.priority;
                }
            }
        }
    }

    pub(super) fn builders(&self, node: &Node) -> impl Iterator<Item = (WorkerId, &Worker)> {
        self.workers
            .iter()
            .filter(|(_, w)| w.can_build(&node.spec))
            .map(|(&id, w)| (id, w))
    }

    pub(super) fn pick_worker(
        &self,
        node: &Node,
        held: &BTreeMap<WorkerId, u64>,
    ) -> Option<WorkerId> {
        self.builders(node)
            .filter(|(id, w)| w.has_room(node, held.get(id).copied(), |_| true))
            .map(|(id, w)| {
                let pace = w.pace(node, self.history.speed(&w.info.machine));
                (id, pace, w.millicores().saturating_sub(w.load(|_| true)))
            })
            .max_by(|(_, pace, free), (_, other_pace, other_free)| {
                pace.total_cmp(other_pace).then(free.cmp(other_free))
            })
            .map(|(id, ..)| id)
    }

    pub(super) fn make_room(
        &mut self,
        drv: &str,
        held: &BTreeMap<WorkerId, u64>,
    ) -> Option<(WorkerId, Vec<DrvPath>)> {
        let node = self.nodes.get(drv)?;
        let (worker, stopped) = self
            .builders(node)
            .filter_map(|(id, w)| Some((id, w.stops_to_fit(node, held.get(&id).copied())?)))
            .min_by_key(|(_, stopped)| {
                let oldest = stopped.iter().map(|running| running.order).min();
                (stopped.len(), Reverse(oldest))
            })?;
        let stopped: Vec<DrvPath> = stopped.iter().map(|r| r.job.drv.clone()).collect();
        let running = &mut self.workers.get_mut(&worker)?.running;
        for drv in &stopped {
            running.get_mut(drv)?.standing = Standing::Stopping;
        }
        Some((worker, stopped))
    }

    pub(super) fn occupy(&mut self, worker: WorkerId, job: Job) {
        if let Some(node) = self.nodes.get_mut(&job.drv)
            && let Some(w) = self.workers.get_mut(&worker)
        {
            node.state = NodeState::Running(worker);
            let sent = Sent {
                drv: job.drv.clone(),
                builds: node.builds.iter().copied().collect(),
                priority: node.priority,
                time: node.time,
                millicores: node.millicores,
                chain: node.chain,
                running: w.running.keys().cloned().collect(),
            };
            self.notes.push(Note::Sent(worker, sent));
            let share = w.share(node);
            self.started += 1;
            let running = Running {
                job,
                standing: Standing::Wanted,
                share,
                order: self.started,
            };
            w.running.insert(running.job.drv.clone(), running);
        }
    }
}

#[cfg(test)]
mod tests;
