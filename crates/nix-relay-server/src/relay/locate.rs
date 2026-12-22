use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use nix_relay_protocol::{BuildId, QueryId, RelayMessage, ShareId, StorePath};

use super::holder::{Holder, Notice};
use crate::scheduler::{Action, WorkerId};

#[cfg(test)]
mod tests;

struct Locate {
    worker: WorkerId,
    query: QueryId,
    wanted: HashSet<StorePath>,
    asked: HashSet<Holder>,
    found: BTreeMap<StorePath, Holder>,
    shares: HashMap<ShareId, (Holder, Vec<StorePath>)>,
    located: Vec<StorePath>,
}

pub struct Locates {
    ids: Arc<AtomicU64>,
    locates: BTreeMap<BuildId, Locate>,
}

impl Locates {
    pub fn new(ids: Arc<AtomicU64>) -> Self {
        Self {
            ids,
            locates: BTreeMap::new(),
        }
    }

    pub fn start(
        &mut self,
        worker: WorkerId,
        build: BuildId,
        query: QueryId,
        holders: Vec<Holder>,
        paths: Vec<StorePath>,
    ) -> Vec<Action> {
        let mut actions: Vec<Action> = holders
            .iter()
            .map(|holder| {
                holder.tell(Notice::Query {
                    query,
                    paths: paths.clone(),
                })
            })
            .collect();
        self.locates.insert(
            build,
            Locate {
                worker,
                query,
                wanted: paths.into_iter().collect(),
                asked: holders.into_iter().collect(),
                found: BTreeMap::new(),
                shares: HashMap::new(),
                located: Vec::new(),
            },
        );
        actions.extend(self.advance(build));
        actions
    }

    pub fn have(&mut self, holder: Holder, query: QueryId, paths: Vec<StorePath>) -> Vec<Action> {
        let Some((&build, locate)) = self
            .locates
            .iter_mut()
            .find(|(_, locate)| locate.query == query)
        else {
            return Vec::new();
        };
        if !locate.asked.remove(&holder) {
            return Vec::new();
        }
        for path in paths {
            if locate.wanted.contains(&path) {
                locate.found.entry(path).or_insert(holder);
            }
        }
        self.advance(build)
    }

    pub fn shared(&mut self, holder: Holder, share: ShareId, error: Option<String>) -> Vec<Action> {
        let Some((&build, locate)) = self.locates.iter_mut().find(|(_, locate)| {
            locate
                .shares
                .get(&share)
                .is_some_and(|(owner, _)| *owner == holder)
        }) else {
            return Vec::new();
        };
        let Some((_, paths)) = locate.shares.remove(&share) else {
            return Vec::new();
        };
        match error {
            None => locate.located.extend(paths),
            Some(error) => tracing::warn!(build, share, %error, "sharing paths failed"),
        }
        self.advance(build)
    }

    pub fn timed_out(&mut self, build: BuildId, query: QueryId) -> Vec<Action> {
        match self.locates.get_mut(&build) {
            Some(locate) if locate.query == query && !locate.asked.is_empty() => {
                tracing::debug!(
                    build,
                    unanswered = locate.asked.len(),
                    "stores did not answer in time"
                );
                locate.asked.clear();
            }
            Some(_) | None => return Vec::new(),
        }
        self.advance(build)
    }

    pub fn worker_left(&mut self, id: WorkerId) -> Vec<Action> {
        self.locates.retain(|_, locate| locate.worker != id);
        self.holder_left(Holder::Worker(id))
    }

    pub fn client_left(&mut self, build: BuildId) {
        self.locates.remove(&build);
    }

    fn holder_left(&mut self, gone: Holder) -> Vec<Action> {
        let mut builds = Vec::new();
        for (&build, locate) in &mut self.locates {
            let asked = locate.asked.remove(&gone);
            let found = locate.found.len();
            locate.found.retain(|_, holder| *holder != gone);
            let shares = locate.shares.len();
            locate.shares.retain(|_, (holder, _)| *holder != gone);
            if asked || found != locate.found.len() || shares != locate.shares.len() {
                builds.push(build);
            }
        }
        builds
            .into_iter()
            .flat_map(|build| self.advance(build))
            .collect()
    }

    fn advance(&mut self, build: BuildId) -> Vec<Action> {
        let Some(locate) = self.locates.get_mut(&build) else {
            return Vec::new();
        };
        if !locate.asked.is_empty() || !locate.shares.is_empty() {
            return Vec::new();
        }
        if locate.found.is_empty() {
            let worker = locate.worker;
            let paths = std::mem::take(&mut locate.located);
            self.locates.remove(&build);
            if !paths.is_empty() {
                tracing::info!(build, paths = paths.len(), "found paths outside the caches");
            }
            return vec![Action::Worker(
                worker,
                RelayMessage::Located { build, paths },
            )];
        }
        let mut by_holder: BTreeMap<Holder, Vec<StorePath>> = BTreeMap::new();
        for (path, holder) in std::mem::take(&mut locate.found) {
            by_holder.entry(holder).or_default().push(path);
        }
        let mut actions = Vec::new();
        for (holder, paths) in by_holder {
            let share = self.ids.fetch_add(1, Ordering::Relaxed);
            locate.shares.insert(share, (holder, paths.clone()));
            actions.push(holder.tell(Notice::Share { share, paths }));
        }
        actions
    }
}
