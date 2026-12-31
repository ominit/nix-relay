use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use nix_relay_protocol::{
    BuildRequest, BuildResult, ClientEvent, DrvPath, EvalResult, InputOutputs, Plan,
    PlannedDerivation, PlannedOutput, RelayMessage, WorkerInfo,
};
use nix_relay_server::{
    history::History,
    scheduler::{Action, Scheduler, WorkerId},
};

use crate::{
    engine::{Engine, Event, Order, Pool},
    machine::{bytes, seconds, undisturbed},
    random::mix,
    scenario::{BuildId, CACHE_HOST, Machine, MachineId, Scenario, Step, StepId},
};

const SYSTEM: &str = "x86_64-linux";
const PAUSE: f64 = 60.0;

pub struct Real {
    scheduler: Scheduler,
    names: Vec<String>,
    steps: HashMap<DrvPath, StepId>,
    asked: BTreeMap<u64, BTreeSet<StepId>>,
    finished: BTreeSet<u64>,
    first_build: u64,
    base: f64,
    now: f64,
}

impl Real {
    pub fn learning(scenario: &Scenario) -> Self {
        let name = |step: &Step| format!("{}-1.{}", step.name, step.id);
        let names = scenario.steps.iter().map(|step| named(step, &name(step)));
        Self::new(scenario, names.collect(), History::default())
    }

    pub fn knowing(scenario: &Scenario) -> Self {
        let name = |step: &Step| format!("{}x{}", step.name, step.id);
        let names = scenario.steps.iter().map(|step| named(step, &name(step)));
        let names: Vec<String> = names.collect();
        let mut history = History::default();
        for id in scenario.scored.steps() {
            let (Some(step), Some(name)) = (scenario.steps.get(id), names.get(id)) else {
                continue;
            };
            let inputs = step.inputs.iter();
            let inputs = inputs.filter_map(|&input| scenario.steps.get(input));
            let fetched = step.download + inputs.map(|input| input.output).sum::<f64>();
            for (index, machine) in scenario.machines.iter().enumerate() {
                let (fetch, push) = if index == CACHE_HOST {
                    (0.0, 0.0)
                } else {
                    (fetched / machine.bandwidth, step.output / machine.bandwidth)
                };
                let usage = undisturbed(machine, step, fetch, push);
                history.record(&drv(name), name, &machine.name, &usage);
            }
        }
        Self::new(scenario, names, history)
    }

    fn new(scenario: &Scenario, names: Vec<String>, history: History) -> Self {
        let host = scenario.machines.get(CACHE_HOST);
        let host = host.map(|machine| machine.name.clone());
        let mut scheduler =
            Scheduler::new("http://cache".to_owned(), host.unwrap_or_default(), history);
        for (id, machine) in scenario.machines.iter().enumerate() {
            scheduler.add_worker(worker(id), info(machine));
        }
        Self {
            scheduler,
            steps: (0..)
                .zip(&names)
                .map(|(id, name)| (drv(name), id))
                .collect(),
            names,
            asked: BTreeMap::new(),
            finished: BTreeSet::new(),
            first_build: 0,
            base: 0.0,
            now: 0.0,
        }
    }

    pub fn rest(&mut self) {
        self.base += self.now + PAUSE;
        self.first_build = self.asked.keys().max().map_or(0, |last| last + 1);
    }

    pub fn has_finished_all(&self) -> bool {
        self.asked.keys().all(|build| self.finished.contains(build))
    }

    fn build(&self, id: BuildId) -> u64 {
        self.first_build + id as u64
    }

    fn drv(&self, step: StepId) -> DrvPath {
        self.names
            .get(step)
            .map(|name| drv(name))
            .unwrap_or_default()
    }

    fn outputs(&self, step: StepId) -> BTreeMap<String, String> {
        let name = self.names.get(step);
        let path = name.map(|name| format!("/nix/store/{name}"));
        path.map(|path| ("out".to_owned(), path))
            .into_iter()
            .collect()
    }

    fn plan(&self, engine: &Engine<'_>, steps: &BTreeSet<StepId>) -> EvalResult {
        let wanted = InputOutputs {
            outputs: BTreeSet::from(["out".to_owned()]),
            dynamic: BTreeMap::new(),
        };
        let missing = steps.iter().filter(|&&step| !engine.has_built(step));
        let missing = missing.filter_map(|&step| engine.scenario().steps.get(step));
        let derivations = missing.map(|step| {
            let inputs = step.inputs.iter();
            let inputs = inputs.filter(|&&input| !engine.has_built(input));
            PlannedDerivation {
                drv: self.drv(step.id),
                recipe: self.names.get(step.id).cloned().unwrap_or_default(),
                system: SYSTEM.to_owned(),
                features: Vec::new(),
                outputs: self.outputs(step.id),
                inputs: inputs
                    .map(|&input| (self.drv(input), wanted.clone()))
                    .collect(),
                known: Vec::new(),
                resolve: false,
            }
        });
        let root = steps.last().map(|&step| PlannedOutput {
            drv: self.drv(step),
            path: self.outputs(step).into_values().next(),
        });
        EvalResult::Planned {
            plan: Plan {
                outputs: root
                    .map(|root| ("out".to_owned(), root))
                    .into_iter()
                    .collect(),
                derivations: derivations.collect(),
                available: Vec::new(),
            },
        }
    }

    fn follow(&mut self, engine: &Engine<'_>, actions: Vec<Action>) -> Vec<Order> {
        self.scheduler.take_notes();
        let mut actions = VecDeque::from(actions);
        let mut orders = Vec::new();
        while let Some(action) = actions.pop_front() {
            match action {
                Action::Worker(worker, RelayMessage::Eval { build, .. }) => {
                    if let Some(steps) = self.asked.get(&build) {
                        let plan = self.plan(engine, steps);
                        actions.extend(self.scheduler.evaluated(worker, build, plan));
                    }
                }
                Action::Worker(worker, RelayMessage::Build { job }) => {
                    let step = self.steps.get(&job.drv);
                    orders.extend(step.map(|&step| Order::Start {
                        machine: machine(worker),
                        step,
                    }));
                }
                Action::Worker(worker, RelayMessage::Stop { drv }) => {
                    let step = self.steps.get(&drv);
                    orders.extend(step.map(|&step| Order::Stop {
                        machine: machine(worker),
                        step,
                    }));
                }
                Action::Client(build, ClientEvent::Finished { .. }) => {
                    self.finished.insert(build);
                    actions.extend(self.scheduler.client_gone(build));
                }
                Action::Worker(..) | Action::Client(..) => {}
            }
        }
        orders
    }
}

impl Pool for Real {
    const LEARNS: bool = true;

    fn hear(&mut self, engine: &Engine<'_>, at: f64, event: Event<'_>) -> Vec<Order> {
        self.now = at;
        self.scheduler.set_time(seconds(self.base + at));
        let actions = match event {
            Event::Submitted {
                build,
                priority,
                steps,
            } => {
                let build = self.build(build);
                self.asked.insert(build, steps.clone());
                self.scheduler.submit(build, priority, request())
            }
            Event::Built {
                machine,
                step,
                usage,
            } => {
                let result = BuildResult::Succeeded {
                    outputs: self.outputs(step),
                    usage,
                };
                let drv = self.drv(step);
                self.scheduler.built(worker(machine), &drv, result)
            }
            Event::Failed { machine, step } => {
                let error = "broken".to_owned();
                let drv = self.drv(step);
                let result = BuildResult::Failed { error };
                self.scheduler.built(worker(machine), &drv, result)
            }
            Event::Stopped { machine, step } => {
                let drv = self.drv(step);
                self.scheduler.stopped(worker(machine), &drv)
            }
            Event::Load { machine, load } => self.scheduler.loaded(worker(machine), Some(load)),
            Event::Left(machine) => self.scheduler.remove_worker(worker(machine)),
            Event::Joined(machine) => {
                let info = engine.scenario().machines.get(machine).map(info);
                info.map(|info| self.scheduler.add_worker(worker(machine), info))
                    .unwrap_or_default()
            }
            Event::Cancelled(build) => {
                let build = self.build(build);
                self.finished.insert(build);
                self.scheduler.client_gone(build)
            }
        };
        self.follow(engine, actions)
    }
}

const fn worker(machine: MachineId) -> WorkerId {
    machine as u64
}

fn machine(worker: WorkerId) -> MachineId {
    usize::try_from(worker).unwrap_or(usize::MAX)
}

fn info(machine: &Machine) -> WorkerInfo {
    WorkerInfo {
        name: machine.name.clone(),
        machine: machine.name.clone(),
        systems: vec![SYSTEM.to_owned()],
        features: Vec::new(),
        jobs: machine.cores,
        cores: machine.cores,
        memory: bytes(machine.memory),
    }
}

fn named(step: &Step, name: &str) -> String {
    format!("{:032x}-{name}", mix(step.id as u64 + 1))
}

fn drv(name: &str) -> DrvPath {
    format!("/nix/store/{name}.drv")
}

fn request() -> BuildRequest {
    BuildRequest::Flake {
        source: "/nix/store/source".to_owned(),
        source_info: serde_json::Map::new(),
        subdir: String::new(),
        attributes: Vec::new(),
        outputs: None,
        sources: Vec::new(),
    }
}
