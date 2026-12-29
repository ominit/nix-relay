use std::collections::BTreeMap;

use nix_relay_protocol::{BuildId, ClientEvent, Job, RelayMessage};

use super::{Action, ExpansionState, Phase, Scheduler};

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
        if !self.has_free_slot() {
            return;
        }
        self.update_shares();
        let mut ready = std::mem::take(&mut self.ready);
        let mut held = BTreeMap::new();
        let mut started = Vec::new();
        for urgency in &ready {
            if !self.has_free_slot() {
                break;
            }
            let (_, drv) = urgency;
            let Some(node) = self.nodes.get(drv) else {
                continue;
            };
            let Some(worker) = self.pick_worker(node, &held) else {
                for (id, worker) in self.builders(node) {
                    let kept: &mut u64 = held.entry(id).or_default();
                    *kept = worker.kept_for(node).max(*kept);
                }
                continue;
            };
            started.push(urgency.clone());
            let job = Job {
                drv: drv.clone(),
                outputs: node.spec.outputs.clone(),
                fetch: node.resolved.fetch(),
                resolve: node
                    .spec
                    .resolve
                    .then(|| node.resolved.all(&node.spec.known)),
            };
            let builds: Vec<BuildId> = node.builds.iter().copied().collect();
            let name = self.worker_name(worker);
            self.occupy(worker, drv);
            actions.push(Action::Worker(worker, RelayMessage::Build { job }));
            for build in builds {
                actions.push(Action::Client(
                    build,
                    ClientEvent::Started {
                        drv: drv.clone(),
                        worker: name.clone(),
                    },
                ));
            }
        }
        for urgency in &started {
            ready.remove(urgency);
        }
        self.ready = ready;
    }
}
