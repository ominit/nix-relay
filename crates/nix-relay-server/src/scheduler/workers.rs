use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use nix_relay_protocol::{DrvPath, Job, Load, PlannedDerivation, Priority, WorkerInfo};

use super::{Node, NodeState, Scheduler, WorkerId};
use crate::measurements::{Note, Sent};

const FULL_PERCENT: u64 = 150;
const MOST_CORES: usize = 1 << 16;

pub struct Worker {
    pub info: WorkerInfo,
    pub cache_host: bool,
    pub outside: Option<Load>,
    pub running: BTreeMap<DrvPath, Running>,
}

pub struct Running {
    drv: DrvPath,
    pub recipe: String,
    pub standing: Standing,
    share: Share,
    order: u64,
    started: Duration,
    expected: Duration,
}

impl Running {
    fn left(&self, now: Duration) -> Duration {
        if self.standing == Standing::Stopping {
            return Duration::ZERO;
        }
        let elapsed = now.saturating_sub(self.started);
        let left = self.expected.saturating_sub(elapsed);
        if left.is_zero() { elapsed } else { left }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Wanted,
    Abandoned,
    Stopping,
}

struct Share {
    millicores: u64,
    memory: u64,
    priority: Priority,
}

#[derive(Clone, Copy)]
struct Kept {
    millicores: u64,
    memory: u64,
}

impl Kept {
    fn most(before: Option<Self>, kept: Self) -> Self {
        before.map_or(kept, |before| Self {
            millicores: before.millicores.max(kept.millicores),
            memory: before.memory.max(kept.memory),
        })
    }
}

#[derive(Default)]
pub struct Claims {
    kept_when_starting: Option<Kept>,
    kept_when_stopping: Option<Kept>,
    promised: Vec<Promise>,
}

struct Promise {
    share: Share,
    ends: Duration,
    order: u64,
}

impl Claims {
    fn promise(&mut self, share: Share, ends: Duration) {
        let order = u64::MAX - self.promised.len() as u64;
        self.promised.push(Promise { share, ends, order });
    }

    fn promised(&self) -> impl Iterator<Item = &Share> {
        self.promised.iter().map(|promise| &promise.share)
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

    pub fn millicores(&self) -> u64 {
        self.info.cores.clamp(1, MOST_CORES) as u64 * 1000
    }

    fn share(&self, node: &Node) -> Share {
        Share {
            millicores: node
                .estimate
                .millicores
                .unwrap_or_else(|| self.millicores() / self.jobs() as u64)
                .min(self.millicores()),
            memory: node
                .estimate
                .memory
                .unwrap_or_default()
                .min(self.info.memory),
            priority: node.priority,
        }
    }

    pub fn wanted(&self, node: &Node) -> u64 {
        node.estimate.millicores.unwrap_or_else(|| {
            let share = self.share(node).millicores;
            share.max(node.estimate.usual_millicores)
        })
    }

    fn outside_millicores(&self) -> u64 {
        self.outside
            .map_or(0, |load| load.millicores.min(self.millicores()))
    }

    pub fn load(&self) -> u64 {
        let shares = self.running.values().map(|running| &running.share);
        self.outside_millicores() + shares.map(|share| share.millicores).sum::<u64>()
    }

    fn kept(&self, share: &Share) -> Kept {
        Kept {
            millicores: if self.is_light(share) {
                share.millicores
            } else {
                0
            },
            memory: share.memory,
        }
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
        kept: Option<Kept>,
        promised: &[&Share],
        stays: impl Fn(&Running) -> bool,
    ) -> bool {
        if self.running.get(&node.spec.drv).is_some_and(&stays) {
            return false;
        }
        let staying = self.running.values().filter(|running| stays(running));
        let beside: Vec<&Share> = staying
            .map(|running| &running.share)
            .chain(promised.iter().copied())
            .collect();
        let step = self.share(node);
        beside.len() < self.jobs()
            && self.has_memory(&step, &beside, kept)
            && self.has_cores(&step, &beside, kept)
    }

    fn has_memory(&self, step: &Share, beside: &[&Share], kept: Option<Kept>) -> bool {
        let wanted = step.memory + kept.map_or(0, |kept| kept.memory);
        if beside.is_empty() || wanted == 0 {
            return true;
        }
        let outside = self.outside.map_or(0, |load| load.memory);
        let used: u64 = beside.iter().map(|share| share.memory).sum();
        outside.saturating_add(used).saturating_add(wanted) <= self.info.memory
    }

    fn has_cores(&self, step: &Share, beside: &[&Share], kept: Option<Kept>) -> bool {
        let half = self.millicores() / 2;
        let full = self.millicores() * FULL_PERCENT / 100;
        let competing = || {
            let shares = beside.iter();
            shares.filter(|share| share.priority >= step.priority)
        };
        let outside = if competing().next().is_some() {
            self.outside_millicores()
        } else {
            0
        };
        let load = outside + competing().map(|share| share.millicores).sum::<u64>();
        if self.is_light(step) {
            let lights = competing().filter(|share| self.is_light(share));
            let lights = outside + lights.map(|share| share.millicores).sum::<u64>();
            load + step.millicores <= full
                && kept.is_none_or(|kept| lights + step.millicores + kept.millicores <= half)
        } else if kept.is_some() {
            load <= half
        } else {
            load + step.millicores <= full
        }
    }

    pub fn has_room_now(&self, node: &Node, claims: Option<&Claims>) -> bool {
        let kept = claims.and_then(|claims| claims.kept_when_starting);
        self.has_room(node, kept, &[], |_| true)
    }

    pub fn room_later(
        &self,
        node: &Node,
        claims: Option<&Claims>,
        now: Duration,
    ) -> Option<(Duration, u64)> {
        let kept = claims.and_then(|claims| claims.kept_when_stopping);
        let promises = claims.map_or(&[][..], |claims| &claims.promised);
        let running = self.running.values();
        let running = running.map(|running| (running.left(now), running.order));
        let promised = promises.iter().map(|promise| (promise.ends, promise.order));
        let mut ending: Vec<(Duration, u64)> = running.chain(promised).collect();
        ending.sort_unstable();
        ending.iter().find_map(|last| {
            let stays = |order: u64| {
                let mut ended = ending.iter().take_while(|&end| end <= last);
                ended.all(|&(_, other)| other != order)
            };
            let promised: Vec<&Share> = promises
                .iter()
                .filter(|promise| stays(promise.order))
                .map(|promise| &promise.share)
                .collect();
            let runs_on = |running: &Running| stays(running.order);
            self.has_room(node, kept, &promised, runs_on).then(|| {
                let staying = self.running.values().filter(|running| runs_on(running));
                let shares = staying.map(|running| &running.share).chain(promised);
                let load = shares.map(|share| share.millicores).sum::<u64>();
                (last.0, self.outside_millicores() + load)
            })
        })
    }

    fn stops_to_fit(&self, node: &Node, claims: Option<&Claims>) -> Option<Vec<&Running>> {
        let kept = claims.and_then(|claims| claims.kept_when_stopping);
        let promised: Vec<&Share> = claims.into_iter().flat_map(Claims::promised).collect();
        let fits_without = |stopped: &[&Running]| {
            self.has_room(node, kept, &promised, |running| {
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
}

impl Scheduler {
    pub(super) fn open_workers(&self) -> BTreeSet<WorkerId> {
        let open = self.workers.iter().filter(|(_, w)| w.is_open());
        open.map(|(&id, _)| id).collect()
    }

    pub(super) fn update_running(&mut self) {
        for worker in self.workers.values_mut() {
            for (drv, running) in &mut worker.running {
                if running.standing == Standing::Stopping {
                    continue;
                }
                running.standing = Standing::Abandoned;
                if let Some(node) = self.nodes.get(drv)
                    && node.is_wanted()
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
        let stopped: Vec<DrvPath> = stopped.iter().map(|r| r.drv.clone()).collect();
        let running = &mut self.workers.get_mut(&worker)?.running;
        for drv in &stopped {
            running.get_mut(drv)?.standing = Standing::Stopping;
            self.nodes.remove(drv);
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
            let kept = worker.kept(&share);
            let claims = claims.entry(id).or_default();
            claims.kept_when_starting = Some(Kept::most(claims.kept_when_starting, kept));
            if place.is_none() {
                claims.kept_when_stopping = Some(Kept::most(claims.kept_when_stopping, kept));
            } else if place == Some(id) {
                claims.promise(share, worker.time_beside(node, &self.history, 0));
            }
        }
    }

    pub(super) fn hold(
        &self,
        node: &Node,
        worker: WorkerId,
        ends: Duration,
        claims: &mut BTreeMap<WorkerId, Claims>,
    ) {
        if let Some(w) = self.workers.get(&worker) {
            let share = w.share(node);
            let claims = claims.entry(worker).or_default();
            claims.kept_when_starting = Some(Kept::most(claims.kept_when_starting, w.kept(&share)));
            claims.promise(share, ends);
        }
    }

    pub(super) fn occupy(&mut self, worker: WorkerId, job: &Job) {
        if let Some(node) = self.nodes.get_mut(&job.drv)
            && let Some(w) = self.workers.get_mut(&worker)
        {
            node.state = NodeState::Running(worker);
            let expected = w.time_beside(node, &self.history, w.load());
            let sent = Sent {
                drv: job.drv.clone(),
                recipe: node.spec.recipe.clone(),
                builds: node.builds.iter().copied().collect(),
                priority: node.priority,
                time: node.estimate.time,
                expected,
                millicores: node.estimate.millicores,
                outside: w.outside,
                chain: node.chain,
                running: w.running.keys().cloned().collect(),
            };
            self.notes.push(Note::Sent(worker, sent));
            let share = w.share(node);
            self.started += 1;
            let running = Running {
                drv: job.drv.clone(),
                recipe: node.spec.recipe.clone(),
                standing: Standing::Wanted,
                share,
                order: self.started,
                started: self.now,
                expected,
            };
            w.running.insert(job.drv.clone(), running);
        }
    }
}

#[cfg(test)]
mod tests;
