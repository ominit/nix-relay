use std::collections::{BTreeSet, HashMap};

use nix_relay_protocol::{DrvPath, PlannedDerivation, Priority, WorkerInfo};

use super::{Node, NodeState, Scheduler, WorkerId};
use crate::measurements::{Note, Sent};

const FULL_PERCENT: u64 = 150;
const MOST_CORES: usize = 1 << 16;

pub struct Worker {
    pub info: WorkerInfo,
    pub cache_host: bool,
    pub running: HashMap<DrvPath, Share>,
}

#[derive(Clone, Copy)]
pub struct Share {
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
        let counted = self.running.values().filter(|share| counts(share));
        counted.map(|share| share.millicores).sum()
    }

    fn has_room(&self, node: &Node, held: bool) -> bool {
        let half = self.millicores() / 2;
        let full = self.millicores() * FULL_PERCENT / 100;
        let light = |share: &Share| share.millicores < half;
        let step = self.share(node);
        let competing = |share: &Share| share.priority >= step.priority;
        let load = self.load(competing);
        let fits = if light(&step) {
            let lights = self.load(|share| light(share) && competing(share));
            load + step.millicores <= full && (!held || lights + step.millicores <= half)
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

    pub(super) fn builders(&self, node: &Node) -> impl Iterator<Item = (WorkerId, &Worker)> {
        self.workers
            .iter()
            .filter(|(_, w)| w.can_build(&node.spec))
            .map(|(&id, w)| (id, w))
    }

    pub(super) fn pick_worker(&self, node: &Node, held: &BTreeSet<WorkerId>) -> Option<WorkerId> {
        self.builders(node)
            .filter(|(id, w)| w.has_room(node, held.contains(id)))
            .map(|(id, w)| {
                let pace = w.pace(node, self.history.speed(&w.info.machine));
                (id, pace, w.millicores().saturating_sub(w.load(|_| true)))
            })
            .max_by(|(_, pace, free), (_, other_pace, other_free)| {
                pace.total_cmp(other_pace).then(free.cmp(other_free))
            })
            .map(|(id, ..)| id)
    }

    pub(super) fn occupy(&mut self, worker: WorkerId, drv: &str) {
        if let Some(node) = self.nodes.get_mut(drv)
            && let Some(w) = self.workers.get_mut(&worker)
        {
            node.state = NodeState::Running(worker);
            let mut running: Vec<DrvPath> = w.running.keys().cloned().collect();
            running.sort();
            let sent = Sent {
                drv: drv.to_owned(),
                builds: node.builds.iter().copied().collect(),
                priority: node.priority,
                time: node.time,
                millicores: node.millicores,
                chain: node.chain,
                running,
            };
            self.notes.push(Note::Sent(worker, sent));
            w.running.insert(drv.to_owned(), w.share(node));
        }
    }
}

#[cfg(test)]
mod tests;
