use std::collections::BTreeMap;

use nix_relay_protocol::{BuildId, NeedId, Plan, PlannedOutput, RelayMessage, StorePath};

use super::{Action, NodeState, Outcome, Scheduler, WorkerId, plan_paths};

pub type Needs = BTreeMap<NeedId, BTreeMap<String, PlannedOutput>>;

impl Scheduler {
    pub fn needed(
        &mut self,
        worker: WorkerId,
        build: BuildId,
        need: NeedId,
        plan: Plan,
    ) -> Vec<Action> {
        if self.eval_worker(build) != Some(worker) {
            return Vec::new();
        }
        let mut actions = Vec::new();
        self.protect(build, plan_paths(&plan), &mut actions);
        if let Some(build) = self.builds.get_mut(&build) {
            build.needs.insert(need, plan.outputs);
        }
        self.merge(build, plan.derivations, &mut actions);
        self.answer_needs(build, &mut actions);
        actions.extend(self.dispatch());
        actions
    }

    pub(super) fn answer_needs(&mut self, build: BuildId, actions: &mut Vec<Action>) {
        let Some(worker) = self.eval_worker(build) else {
            return;
        };
        let mut ready = Vec::new();
        for (&need, outputs) in self.builds.get(&build).iter().flat_map(|b| &b.needs) {
            if outputs.values().any(|output| self.is_building(output)) {
                continue;
            }
            match self.made(outputs) {
                Ok(outputs) => ready.push((need, outputs)),
                Err(error) => {
                    self.finish(build, Outcome::Failed { error }, actions);
                    return;
                }
            }
        }
        if let Some(build) = self.builds.get_mut(&build) {
            for (need, outputs) in ready {
                build.needs.remove(&need);
                actions.push(Action::Worker(
                    worker,
                    RelayMessage::Needed { need, outputs },
                ));
            }
        }
    }

    fn is_building(&self, output: &PlannedOutput) -> bool {
        self.nodes
            .get(&output.drv)
            .is_some_and(|node| node.is_wanted() && node.state != NodeState::Done)
    }

    pub(super) fn made(
        &self,
        outputs: &BTreeMap<String, PlannedOutput>,
    ) -> Result<BTreeMap<String, StorePath>, String> {
        outputs
            .iter()
            .map(|(name, PlannedOutput { drv, path })| {
                let built = self.nodes.get(drv).and_then(|node| node.outputs.get(name));
                match built.or(path.as_ref()) {
                    Some(path) => Ok((name.clone(), path.clone())),
                    None => Err(format!("{drv} did not produce its output {name}")),
                }
            })
            .collect()
    }
}
