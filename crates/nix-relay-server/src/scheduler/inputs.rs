use std::collections::{BTreeMap, BTreeSet};

use nix_relay_protocol::{BuildId, DrvPath, InputOutputs, Realised, StorePath};

use super::{Action, Expansion, ExpansionState, Node, NodeState, Outcome, Scheduler};

#[derive(Default)]
pub struct Inputs {
    built: Vec<Realised>,
    planned: Vec<Realised>,
}

impl Inputs {
    pub fn fetch(&self) -> Vec<StorePath> {
        self.built
            .iter()
            .map(|realised| realised.path.clone())
            .collect()
    }

    pub fn paths(&self) -> impl Iterator<Item = &StorePath> {
        self.planned
            .iter()
            .chain(&self.built)
            .map(|realised| &realised.path)
    }

    pub fn all(&self, known: &[Realised]) -> Vec<Realised> {
        known
            .iter()
            .chain(&self.planned)
            .chain(&self.built)
            .cloned()
            .collect()
    }
}

pub type Pending = BTreeMap<DrvPath, Vec<InputOutputs>>;

#[derive(Default)]
struct Found {
    inputs: Inputs,
    building: Pending,
    unplanned: Pending,
    error: Option<String>,
}

enum Lookup {
    Path(StorePath),
    Building,
    Unplanned,
    Unneeded,
}

impl Scheduler {
    pub(super) fn satisfy(&mut self, dependent: &str, dependency: &str, actions: &mut Vec<Action>) {
        if let Some(node) = self.nodes.get_mut(dependent)
            && let Some(wanted) = node.pending.remove(dependency)
        {
            let inputs = Pending::from([(dependency.to_owned(), wanted)]);
            self.advance(dependent, &inputs, actions);
        }
    }

    pub(super) fn advance_all(&mut self, drv: &str, actions: &mut Vec<Action>) {
        if let Some(node) = self.nodes.get_mut(drv) {
            let inputs = std::mem::take(&mut node.pending);
            self.advance(drv, &inputs, actions);
        }
    }

    fn advance(&mut self, drv: &str, inputs: &Pending, actions: &mut Vec<Action>) {
        let Some(node) = self.nodes.get(drv) else {
            return;
        };
        if node.state != NodeState::Waiting {
            return;
        }
        let mut found = Found::default();
        for (input, wanted) in inputs {
            for wanted in wanted {
                self.find_input(node, input, wanted, &mut found);
            }
        }
        let builds = node.builds.clone();
        if let Some(error) = found.error {
            for build in builds {
                let error = format!("{drv} can't be built:\n{error}");
                self.finish(build, Outcome::Failed { error }, actions);
            }
            return;
        }
        for input in found.building.keys() {
            if let Some(input) = self.nodes.get_mut(input) {
                input.dependents.insert(drv.to_owned());
            }
        }
        for (input, wanted) in &found.unplanned {
            let outputs: BTreeSet<String> = wanted
                .iter()
                .flat_map(InputOutputs::names)
                .cloned()
                .collect();
            for &build in &builds {
                self.expand(build, input, &outputs, drv);
            }
        }
        for &build in &builds {
            self.protect(build, found.inputs.paths().cloned(), actions);
        }
        if let Some(node) = self.nodes.get_mut(drv) {
            node.resolved.built.extend(found.inputs.built);
            node.resolved.planned.extend(found.inputs.planned);
            for (input, wanted) in found.building.into_iter().chain(found.unplanned) {
                node.pending.entry(input).or_default().extend(wanted);
            }
            if node.pending.is_empty() {
                node.state = NodeState::Ready;
                self.ready.push_back(drv.to_owned());
            }
        }
        self.count_steps_after(drv);
    }

    fn count_steps_after(&mut self, drv: &str) {
        let mut queue = vec![drv.to_owned()];
        while let Some(drv) = queue.pop() {
            let Some(node) = self.nodes.get(&drv) else {
                continue;
            };
            let steps = node.steps_after + 1;
            let inputs: Vec<DrvPath> = node.pending.keys().cloned().collect();
            for input in inputs {
                if let Some(node) = self.nodes.get_mut(&input)
                    && node.steps_after < steps
                {
                    node.steps_after = steps;
                    queue.push(input);
                }
            }
        }
    }

    fn expand(&mut self, build: BuildId, drv: &str, outputs: &BTreeSet<String>, waiting: &str) {
        let expansion = self
            .expansions
            .entry((build, drv.to_owned()))
            .or_insert_with(|| Expansion {
                wanted: BTreeSet::new(),
                waiting: BTreeSet::new(),
                state: ExpansionState::Queued,
            });
        expansion.waiting.insert(waiting.to_owned());
        if !outputs.is_subset(&expansion.wanted) {
            expansion.wanted.extend(outputs.iter().cloned());
            expansion.state = ExpansionState::Queued;
        }
    }

    fn find_input(&self, node: &Node, drv: &str, wanted: &InputOutputs, found: &mut Found) {
        let mut building = InputOutputs::default();
        let mut unplanned = InputOutputs::default();
        for output in wanted.names() {
            let later = match self.find_output(node, drv, output, found) {
                Lookup::Path(path) => {
                    if let Some(inner) = wanted.dynamic.get(output) {
                        self.find_input(node, &path, inner, found);
                    }
                    continue;
                }
                Lookup::Unneeded => continue,
                Lookup::Building => &mut building,
                Lookup::Unplanned => &mut unplanned,
            };
            if wanted.outputs.contains(output) {
                later.outputs.insert(output.clone());
            }
            if let Some(inner) = wanted.dynamic.get(output) {
                later.dynamic.insert(output.clone(), inner.clone());
            }
        }
        for (later, pending) in [
            (building, &mut found.building),
            (unplanned, &mut found.unplanned),
        ] {
            if later != InputOutputs::default() {
                pending.entry(drv.to_owned()).or_default().push(later);
            }
        }
    }

    fn find_output(&self, node: &Node, drv: &str, output: &str, found: &mut Found) -> Lookup {
        let realised = |path: &StorePath| Realised {
            drv: drv.to_owned(),
            output: output.to_owned(),
            path: path.clone(),
        };
        if let Some(path) = node.known.get(drv).and_then(|paths| paths.get(output)) {
            return Lookup::Path(path.clone());
        }
        if let Some(input) = self.nodes.get(drv) {
            if input.state != NodeState::Done {
                return Lookup::Building;
            }
            return match input.outputs.get(output) {
                Some(path) => {
                    found.inputs.built.push(realised(path));
                    Lookup::Path(path.clone())
                }
                None => {
                    found.error = Some(format!("{drv} did not produce its output {output}"));
                    Lookup::Unneeded
                }
            };
        }
        let planned = node.builds.iter().find_map(|&build| {
            match &self.expansions.get(&(build, drv.to_owned()))?.state {
                ExpansionState::Planned(outputs) => outputs.get(output),
                ExpansionState::Queued | ExpansionState::Planning(_) => None,
            }
        });
        match planned.map(|planned| &planned.path) {
            Some(Some(path)) => {
                found.inputs.planned.push(realised(path));
                Lookup::Path(path.clone())
            }
            Some(None) => {
                found.error = Some(format!("nothing builds the output {output} of {drv}"));
                Lookup::Unneeded
            }
            None if node.spec.resolve => Lookup::Unplanned,
            None => Lookup::Unneeded,
        }
    }
}
