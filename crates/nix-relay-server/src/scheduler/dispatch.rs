use std::collections::BTreeMap;

use nix_relay_protocol::{BuildId, ClientEvent, RelayMessage};

use super::{Action, ExpansionState, Phase, Scheduler, WorkerId, place::Place};

impl Scheduler {
    pub(super) fn dispatch(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        self.dispatch_evals(&mut actions);
        self.dispatch_jobs(&mut actions);
        actions
    }

    fn dispatch_evals(&mut self, actions: &mut Vec<Action>) {
        let Some(worker) = self
            .workers
            .iter()
            .find(|(_, w)| w.cache_host)
            .or_else(|| self.workers.iter().next())
            .map(|(&id, _)| id)
        else {
            return;
        };
        let name = self.worker_name(worker);
        for (&id, build) in &mut self.builds {
            if matches!(build.phase, Phase::Queued) {
                build.phase = Phase::Evaluating(worker);
                actions.push(Action::Worker(
                    worker,
                    RelayMessage::Eval {
                        build: id,
                        request: build.request.clone(),
                    },
                ));
                actions.push(Action::Client(
                    id,
                    ClientEvent::Evaluating {
                        worker: name.clone(),
                    },
                ));
            }
        }
        for ((build, drv), expansion) in &mut self.expansions {
            if matches!(expansion.state, ExpansionState::Queued) {
                expansion.state = ExpansionState::Planning(worker);
                actions.push(Action::Worker(
                    worker,
                    RelayMessage::Plan {
                        build: *build,
                        drv: drv.clone(),
                        outputs: expansion.wanted.clone(),
                    },
                ));
            }
        }
    }

    fn dispatch_jobs(&mut self, actions: &mut Vec<Action>) {
        self.update_running();
        let mut ready = std::mem::take(&mut self.ready);
        let mut claims = BTreeMap::new();
        let mut started = Vec::new();
        let mut open = self.open_workers();
        for urgency in &ready {
            if open.is_empty() {
                break;
            }
            let (_, drv) = urgency;
            let Some(node) = self.nodes.get(drv) else {
                continue;
            };
            if !self.builders(node).any(|(id, _)| open.contains(&id)) {
                continue;
            }
            let worker = match self.place(node, &claims) {
                Some(Place::Now(worker)) => worker,
                Some(Place::Later(worker, ends)) => {
                    self.hold(node, worker, ends, &mut claims);
                    continue;
                }
                None => {
                    let place = self.make_room(drv, &claims).map(|(worker, stopped)| {
                        let stop = |drv| Action::Worker(worker, RelayMessage::Stop { drv });
                        actions.extend(stopped.into_iter().map(stop));
                        worker
                    });
                    if let Some(node) = self.nodes.get(drv) {
                        self.claim(node, place, &mut claims);
                    }
                    if place.is_some() {
                        open = self.open_workers();
                    }
                    continue;
                }
            };
            started.push(urgency.clone());
            let job = node.job();
            self.occupy(worker, &job);
            actions.push(Action::Worker(worker, RelayMessage::Build { job }));
            self.announce(worker, drv, actions);
            open = self.open_workers();
        }
        for urgency in &started {
            ready.remove(urgency);
        }
        self.ready = ready;
    }

    fn announce(&self, worker: WorkerId, drv: &str, actions: &mut Vec<Action>) {
        if let Some(node) = self.nodes.get(drv) {
            let started = |&build| self.started(worker, drv, build);
            actions.extend(node.builds.iter().map(started));
        }
    }

    pub(super) fn started(&self, worker: WorkerId, drv: &str, build: BuildId) -> Action {
        Action::Client(
            build,
            ClientEvent::Started {
                drv: drv.to_owned(),
                worker: self.worker_name(worker),
            },
        )
    }
}
