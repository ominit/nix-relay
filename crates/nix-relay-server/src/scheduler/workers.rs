use std::collections::BTreeMap;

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
    share: Share,
}

struct Share {
    millicores: u64,
    priority: Priority,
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

    fn load(&self, counts: impl Fn(&Share) -> bool) -> u64 {
        let shares = self.running.values().map(|running| &running.share);
        let counted = shares.filter(|share| counts(share));
        counted.map(|share| share.millicores).sum()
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

    fn has_room(&self, node: &Node, kept: Option<u64>) -> bool {
        let half = self.millicores() / 2;
        let full = self.millicores() * FULL_PERCENT / 100;
        let step = self.share(node);
        let competing = |share: &Share| share.priority >= step.priority;
        let load = self.load(competing);
        let fits = if self.is_light(&step) {
            let lights = self.load(|share| self.is_light(share) && competing(share));
            load + step.millicores <= full
                && kept.is_none_or(|kept| lights + step.millicores + kept <= half)
        } else {
            load <= half
        };
        fits && self.free_slots() > 0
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

    pub(super) fn update_shares(&mut self) {
        for worker in self.workers.values_mut() {
            for (drv, running) in &mut worker.running {
                let node = self.nodes.get(drv);
                running.share.priority = node.map_or(Priority::Background, |node| node.priority);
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
            .filter(|(id, w)| w.has_room(node, held.get(id).copied()))
            .map(|(id, w)| {
                let pace = w.pace(node, self.history.speed(&w.info.machine));
                (id, pace, w.millicores().saturating_sub(w.load(|_| true)))
            })
            .max_by(|(_, pace, free), (_, other_pace, other_free)| {
                pace.total_cmp(other_pace).then(free.cmp(other_free))
            })
            .map(|(id, ..)| id)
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
            w.running.insert(job.drv.clone(), Running { job, share });
        }
    }
}

#[cfg(test)]
mod tests;
