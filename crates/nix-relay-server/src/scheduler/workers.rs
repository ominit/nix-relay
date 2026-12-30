use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use nix_relay_protocol::{DrvPath, Job, PlannedDerivation, Priority, Realised, WorkerInfo};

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

#[derive(Default)]
pub struct Claims {
    kept_when_starting: Option<u64>,
    kept_when_stopping: Option<u64>,
    promised: Vec<Share>,
}

impl Running {
    pub fn does_the_work_of(&self, node: &Node) -> bool {
        let resolve = |job: &Job| -> Option<BTreeSet<Realised>> {
            Some(job.resolve.as_ref()?.iter().cloned().collect())
        };
        let job = node.job();
        self.job.outputs == job.outputs && resolve(&self.job) == resolve(&job)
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

    fn load(&self) -> u64 {
        let shares = self.running.values().map(|running| &running.share);
        shares.map(|share| share.millicores).sum()
    }

    fn is_light(&self, share: &Share) -> bool {
        share.millicores <= self.millicores() / 2
    }

    pub fn is_open(&self) -> bool {
        self.free_slots() > 0
            || self
                .running
                .values()
                .any(|running| running.standing == Standing::Abandoned)
    }

    fn has_room(
        &self,
        node: &Node,
        kept: Option<u64>,
        promised: &[Share],
        stays: impl Fn(&Running) -> bool,
    ) -> bool {
        let staying = self.running.values().filter(|running| stays(running));
        if staying.count() + promised.len() >= self.jobs()
            || self.running.get(&node.spec.drv).is_some_and(&stays)
        {
            return false;
        }
        let half = self.millicores() / 2;
        let full = self.millicores() * FULL_PERCENT / 100;
        let step = self.share(node);
        let competing: Vec<&Share> = self
            .running
            .values()
            .filter(|running| stays(running) && running.share.priority >= step.priority)
            .map(|running| &running.share)
            .chain(promised)
            .collect();
        let load: u64 = competing.iter().map(|share| share.millicores).sum();
        if self.is_light(&step) {
            let lights = competing.iter().filter(|share| self.is_light(share));
            let lights: u64 = lights.map(|share| share.millicores).sum();
            load + step.millicores <= full
                && kept.is_none_or(|kept| lights + step.millicores + kept <= half)
        } else {
            load <= half
        }
    }

    fn stops_to_fit(&self, node: &Node, claims: Option<&Claims>) -> Option<Vec<&Running>> {
        let kept = claims.and_then(|claims| claims.kept_when_stopping);
        let promised = claims.map_or(&[][..], |claims| &claims.promised);
        let fits_without = |stopped: &[&Running]| {
            self.has_room(node, kept, promised, |running| {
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
        let crowd = (self.load() as f64 + wanted as f64) / self.millicores() as f64;
        (speed / crowd.max(1.0) * 10.0).round()
    }
}

impl Scheduler {
    pub(super) fn open_workers(&self) -> BTreeSet<WorkerId> {
        let open = self.workers.iter().filter(|(_, w)| w.is_open());
        open.map(|(&id, _)| id).collect()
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
        claims: &BTreeMap<WorkerId, Claims>,
    ) -> Option<WorkerId> {
        self.builders(node)
            .filter(|(id, w)| {
                let kept = claims.get(id).and_then(|claims| claims.kept_when_starting);
                w.has_room(node, kept, &[], |_| true)
            })
            .map(|(id, w)| {
                let pace = w.pace(node, self.history.speed(&w.info.machine));
                (id, pace, w.millicores().saturating_sub(w.load()))
            })
            .max_by(|(_, pace, free), (_, other_pace, other_free)| {
                pace.total_cmp(other_pace).then(free.cmp(other_free))
            })
            .map(|(id, ..)| id)
    }

    pub(super) fn make_room(
        &mut self,
        drv: &str,
        claims: &BTreeMap<WorkerId, Claims>,
    ) -> Option<(WorkerId, Vec<DrvPath>)> {
        let node = self.nodes.get(drv)?;
        let (worker, stopped) = self
            .builders(node)
            .filter_map(|(id, w)| Some((id, w.stops_to_fit(node, claims.get(&id))?)))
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

    pub(super) fn claim(
        &self,
        node: &Node,
        place: Option<WorkerId>,
        claims: &mut BTreeMap<WorkerId, Claims>,
    ) {
        for (id, worker) in self.builders(node) {
            let share = worker.share(node);
            let kept = Some(if worker.is_light(&share) {
                share.millicores
            } else {
                0
            });
            let claims = claims.entry(id).or_default();
            claims.kept_when_starting = claims.kept_when_starting.max(kept);
            if place.is_none() {
                claims.kept_when_stopping = claims.kept_when_stopping.max(kept);
            } else if place == Some(id) {
                claims.promised.push(share);
            }
        }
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
