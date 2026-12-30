use std::{collections::BTreeMap, time::Duration};

use super::{
    Node, Scheduler, WorkerId,
    workers::{Claims, Worker},
};
use crate::history::{History, Took};

const CLOSE: f64 = 1.1;

pub enum Place {
    Now(WorkerId),
    Later(WorkerId),
}

impl Worker {
    pub fn time_beside(&self, node: &Node, history: &History, load: u64) -> Duration {
        let cores = self.millicores() as f64;
        let wanted = self.wanted(node) as f64;
        let machine = &self.info.machine;
        let alone = node.estimate.on(machine).unwrap_or_else(|| {
            let average = node.estimate.on_average();
            Took {
                transfer: if self.cache_host {
                    0.0
                } else {
                    average.transfer
                },
                build: average.build / history.speed(machine) * (wanted / cores).max(1.0),
            }
        });
        let crowd = ((load as f64 + wanted) / cores.max(wanted)).max(1.0);
        Duration::try_from_secs_f64(crowd.mul_add(alone.build, alone.transfer))
            .unwrap_or(Duration::MAX)
    }
}

impl Scheduler {
    pub(super) fn place(&self, node: &Node, claims: &BTreeMap<WorkerId, Claims>) -> Option<Place> {
        let (open, full): (Vec<_>, Vec<_>) = self
            .builders(node)
            .partition(|(id, w)| w.has_room_now(node, claims.get(id)));
        let times: Vec<(WorkerId, &Worker, Duration)> = open
            .into_iter()
            .map(|(id, w)| (id, w, w.time_beside(node, &self.history, w.load())))
            .collect();
        let soonest = times.iter().map(|&(.., time)| time).min()?;
        if node.estimate.is_known()
            && let Some((later, id)) = full
                .into_iter()
                .filter_map(|(id, w)| {
                    let (wait, load) = w.room_later(node, claims.get(&id), self.now)?;
                    let time = w.time_beside(node, &self.history, load);
                    Some((wait.saturating_add(time), id))
                })
                .min()
            && is_clearly_sooner(later, soonest)
        {
            return Some(Place::Later(id));
        }
        times
            .into_iter()
            .filter(|&(.., time)| !is_clearly_sooner(soonest, time))
            .max_by_key(|(_, w, _)| w.millicores().saturating_sub(w.load()))
            .map(|(id, ..)| Place::Now(id))
    }
}

fn is_clearly_sooner(time: Duration, other: Duration) -> bool {
    time.as_secs_f64() * CLOSE < other.as_secs_f64()
}

#[cfg(test)]
mod tests;
