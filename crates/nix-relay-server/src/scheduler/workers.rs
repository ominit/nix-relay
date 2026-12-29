use std::collections::HashMap;

use nix_relay_protocol::{DrvPath, PlannedDerivation, Priority, WorkerInfo};

use super::{Node, NodeState, Scheduler, WorkerId};
use crate::measurements::{Note, Sent};

pub struct Worker {
    pub info: WorkerInfo,
    pub cache_host: bool,
    pub running: HashMap<DrvPath, Share>,
}

pub struct Share {
    millicores: u64,
    beside_claim: bool,
}

pub struct Claim {
    worker: WorkerId,
    millicores: u64,
}

impl Worker {
    fn can_build(&self, drv: &PlannedDerivation) -> bool {
        (drv.system == "builtin" || self.info.systems.contains(&drv.system))
            && drv.features.iter().all(|f| self.info.features.contains(f))
    }

    pub fn free_slots(&self) -> usize {
        self.info.jobs.max(1).saturating_sub(self.running.len())
    }

    fn millicores(&self) -> u64 {
        self.info.cores as u64 * 1000
    }

    fn free_millicores(&self) -> u64 {
        self.millicores()
            .saturating_sub(self.running.values().map(|share| share.millicores).sum())
    }

    fn share(&self, node: &Node) -> u64 {
        node.millicores
            .unwrap_or_else(|| self.millicores() / self.info.jobs.max(1) as u64)
            .min(self.millicores())
    }

    fn needed(&self, node: &Node) -> u64 {
        self.share(node).min(self.millicores() / 2)
    }

    fn has_room(&self, node: &Node) -> bool {
        self.free_slots() > 0 && self.needed(node) <= self.free_millicores()
    }

    fn has_room_beside(&self, claim: &Claim, node: &Node) -> bool {
        let beside = || self.running.values().filter(|share| share.beside_claim);
        let millicores: u64 = beside().map(|share| share.millicores).sum();
        beside().count() + 2 <= self.info.jobs
            && millicores + self.share(node) + claim.millicores <= self.millicores()
    }

    fn blocked_by_others(&self, node: &Node) -> u64 {
        let others = self.running.values().filter(|share| !share.beside_claim);
        let millicores: u64 = others.map(|share| share.millicores).sum();
        (millicores + self.needed(node)).saturating_sub(self.millicores())
    }

    fn pace(&self, node: &Node, speed: f64) -> f64 {
        let share = self.share(node);
        let slowed = share as f64 / node.millicores.unwrap_or(share).max(1) as f64;
        (speed * slowed * 10.0).round()
    }
}

impl Scheduler {
    pub(super) fn has_free_slot(&self) -> bool {
        self.workers.values().any(|w| w.free_slots() > 0)
    }

    pub(super) fn pick_worker(&self, node: &Node, claims: &[Claim]) -> Option<WorkerId> {
        self.workers
            .iter()
            .filter(|&(&id, w)| {
                w.has_room(node)
                    && w.can_build(&node.spec)
                    && respected(node, claims)
                        .all(|claim| claim.worker != id || w.has_room_beside(claim, node))
            })
            .map(|(&id, w)| {
                let pace = w.pace(node, self.history.speed(&w.info.machine));
                (id, pace, w.free_millicores())
            })
            .max_by(|(_, pace, free), (_, other_pace, other_free)| {
                pace.total_cmp(other_pace).then(free.cmp(other_free))
            })
            .map(|(id, ..)| id)
    }

    pub(super) fn claim_worker(&self, node: &Node, claims: &[Claim]) -> Option<Claim> {
        if node.priority == Priority::Background && !claims.is_empty() {
            return None;
        }
        self.workers
            .iter()
            .filter(|(id, w)| {
                w.can_build(&node.spec) && claims.iter().all(|claim| claim.worker != **id)
            })
            .min_by_key(|(_, w)| w.blocked_by_others(node))
            .map(|(&worker, w)| Claim {
                worker,
                millicores: w.needed(node),
            })
    }

    pub(super) fn occupy(&mut self, worker: WorkerId, drv: &str, claims: &[Claim]) {
        if let Some(node) = self.nodes.get_mut(drv)
            && let Some(w) = self.workers.get_mut(&worker)
        {
            node.state = NodeState::Running(worker);
            let share = Share {
                millicores: w.share(node),
                beside_claim: respected(node, claims).any(|claim| claim.worker == worker),
            };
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
            w.running.insert(drv.to_owned(), share);
        }
    }
}

fn respected<'a>(node: &Node, claims: &'a [Claim]) -> impl Iterator<Item = &'a Claim> {
    let count = match node.priority {
        Priority::OnDemand => 1,
        Priority::Background => claims.len(),
    };
    claims.iter().take(count)
}

#[cfg(test)]
mod tests;
