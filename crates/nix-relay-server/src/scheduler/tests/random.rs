use super::*;
use crate::scheduler::{place::Place, workers::Standing};

const STEPS: usize = 60;
const OPERATIONS: usize = 400;

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005) + 1;
        usize::try_from(self.0 >> 33).unwrap() % limit
    }
}

struct World {
    s: Scheduler,
    random: Random,
    steps: BTreeMap<String, PlannedDerivation>,
    made: BTreeMap<String, String>,
    cached: BTreeSet<DrvPath>,
    evals: Vec<(WorkerId, BuildId)>,
    plans: Vec<(WorkerId, BuildId, DrvPath)>,
    running: Vec<(WorkerId, DrvPath)>,
    stopping: Vec<(WorkerId, DrvPath)>,
    unfinished: BTreeSet<BuildId>,
    clients: Vec<BuildId>,
    next: u64,
}

impl World {
    fn new(seed: u64) -> Self {
        let mut random = Random(seed);
        let mut steps = BTreeMap::new();
        let mut made = BTreeMap::new();
        let mut known = History::default();
        for index in 0..STEPS {
            let name = format!("s{index}");
            let mut inputs = BTreeMap::new();
            for _ in 0..index.min(3) {
                let input = random.below(index);
                if index >= 10 && random.below(4) == 0 {
                    let maker = format!("maker{input}");
                    inputs.extend(dynamic("", &maker).inputs);
                    made.insert(path(&maker), path(&format!("s{input}")));
                    steps.insert(path(&maker), floating(&maker, &[]));
                } else {
                    inputs.insert(path(&format!("s{input}")), wanted());
                }
            }
            let mut step = if index < 10 {
                drv(&name, &[])
            } else {
                floating(&name, &[])
            };
            step.inputs = inputs;
            if random.below(6) == 0 {
                step = needs_kvm(step);
            }
            steps.insert(path(&name), step);
        }
        for (drv, step) in &steps {
            if random.below(5) > 0 {
                let time = 1 + random.below(100) as u64;
                let cores = [0, 1, 1, 2, 5, 9][random.below(6)];
                known.record(drv, &step.recipe, "past", &usage(time, time * cores));
            }
        }
        Self {
            s: scheduler_with(known),
            random,
            steps,
            made,
            cached: BTreeSet::new(),
            evals: Vec::new(),
            plans: Vec::new(),
            running: Vec::new(),
            stopping: Vec::new(),
            unfinished: BTreeSet::new(),
            clients: Vec::new(),
            next: 1,
        }
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn pick<T>(&mut self, from: impl Fn(&mut Self) -> &mut Vec<T>) -> Option<T> {
        let count = from(self).len();
        (count > 0).then(|| {
            let index = self.random.below(count);
            from(self).swap_remove(index)
        })
    }

    fn apply(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Worker(worker, RelayMessage::Eval { build, .. }) => {
                    self.evals.push((worker, build));
                }
                Action::Worker(worker, RelayMessage::Plan { build, drv, .. }) => {
                    self.plans.push((worker, build, drv));
                }
                Action::Worker(worker, RelayMessage::Build { job }) => {
                    assert!(self.running.iter().all(|(_, drv)| *drv != job.drv));
                    assert!(!self.stopping.contains(&(worker, job.drv.clone())));
                    self.running.push((worker, job.drv));
                }
                Action::Worker(worker, RelayMessage::Stop { drv }) => {
                    let wanted = self.s.nodes.get(&drv).map(|node| node.state);
                    assert_ne!(wanted, Some(NodeState::Running(worker)));
                    let step = (worker, drv);
                    let count = self.running.len();
                    self.running.retain(|running| *running != step);
                    assert_eq!(self.running.len() + 1, count);
                    self.stopping.push(step);
                }
                Action::Client(build, ClientEvent::Finished { .. }) => {
                    self.unfinished.remove(&build);
                }
                Action::Worker(..) | Action::Client(..) => {}
            }
        }
    }

    fn output(&self, drv: &str) -> String {
        let output = drv.trim_end_matches(".drv");
        self.made.get(drv).map_or(output, String::as_str).to_owned()
    }

    fn plan(&mut self, root: &str) -> EvalResult {
        let cached = if self.random.below(2) == 0 {
            self.cached.clone()
        } else {
            BTreeSet::new()
        };
        let mut derivations = BTreeMap::new();
        let mut queue = vec![root.to_owned()];
        while let Some(drv) = queue.pop() {
            if let Some(step) = self.steps.get(&drv) {
                let mut step = step.clone();
                for input in step.inputs.keys().filter(|input| cached.contains(*input)) {
                    step.known.push(Realised {
                        drv: input.clone(),
                        output: "out".to_owned(),
                        path: self.output(input),
                    });
                }
                step.inputs
                    .retain(|input, wanted| !cached.contains(input) || !wanted.dynamic.is_empty());
                let planned = step.inputs.keys().filter(|input| !cached.contains(*input));
                queue.extend(planned.cloned());
                derivations.insert(drv, step);
            }
        }
        let output = PlannedOutput {
            drv: root.to_owned(),
            path: None,
        };
        EvalResult::Planned {
            plan: Plan {
                outputs: BTreeMap::from([("out".to_owned(), output)]),
                derivations: derivations.into_values().collect(),
                available: Vec::new(),
            },
        }
    }

    fn add_worker(&mut self) {
        let id = self.id();
        let mut info = info(&format!("w{id}"), 1 + self.random.below(8));
        info.cores = 1 + self.random.below(8);
        if self.random.below(2) == 0 {
            info.features.push("kvm".to_owned());
        }
        let actions = self.s.add_worker(id, info);
        self.apply(actions);
    }

    fn remove_worker(&mut self) {
        let ids: Vec<WorkerId> = self.s.workers.keys().copied().collect();
        if ids.len() > 1 {
            let id = ids[self.random.below(ids.len())];
            self.evals.retain(|&(worker, _)| worker != id);
            self.plans.retain(|&(worker, ..)| worker != id);
            self.running.retain(|&(worker, _)| worker != id);
            self.stopping.retain(|&(worker, _)| worker != id);
            let actions = self.s.remove_worker(id);
            self.apply(actions);
        }
    }

    fn submit(&mut self) {
        let build = self.id();
        let priority = [Priority::Background, Priority::OnDemand][self.random.below(2)];
        self.unfinished.insert(build);
        self.clients.push(build);
        let actions = self.s.submit(build, priority, request());
        self.apply(actions);
    }

    fn answer(&mut self, may_fail: bool) {
        let fails = may_fail && self.random.below(20) == 0;
        let error = "broken".to_owned();
        let actions = match self.random.below(7) {
            0 => self.pick(|world| &mut world.evals).map(|(worker, build)| {
                let root = path(&format!("s{}", self.random.below(STEPS)));
                let result = if fails {
                    EvalResult::Failed { error }
                } else {
                    self.plan(&root)
                };
                self.s.evaluated(worker, build, result)
            }),
            1 => self
                .pick(|world| &mut world.plans)
                .map(|(worker, build, drv)| {
                    let result = if fails {
                        EvalResult::Failed { error }
                    } else {
                        self.plan(&drv)
                    };
                    self.s.planned(worker, build, drv, result)
                }),
            2 => self.pick(|world| &mut world.stopping).map(|(worker, drv)| {
                if self.random.below(3) == 0 {
                    self.cached.insert(drv.clone());
                    self.s.built(worker, &drv, built_at(&self.output(&drv)))
                } else {
                    self.s.stopped(worker, &drv)
                }
            }),
            _ => self.pick(|world| &mut world.running).map(|(worker, drv)| {
                let result = if fails {
                    BuildResult::Failed { error }
                } else {
                    self.cached.insert(drv.clone());
                    built_at(&self.output(&drv))
                };
                self.s.built(worker, &drv, result)
            }),
        };
        self.apply(actions.unwrap_or_default());
    }

    fn step(&mut self) {
        match self.random.below(20) {
            0 | 1 if self.clients.len() < 6 => self.submit(),
            2 => {
                if let Some(build) = self.pick(|world| &mut world.clients) {
                    self.unfinished.remove(&build);
                    let actions = self.s.client_gone(build);
                    self.apply(actions);
                }
            }
            3 if self.s.workers.len() < 4 => self.add_worker(),
            4 => self.remove_worker(),
            _ => self.answer(true),
        }
    }

    fn check(&mut self) {
        let mut expected: BTreeMap<&DrvPath, (Priority, Duration)> = self
            .s
            .nodes
            .iter()
            .map(|(drv, node)| {
                let priorities = node.builds.iter().map(|id| self.s.builds[id].priority);
                let priority = priorities.max().unwrap_or(Priority::Background);
                (drv, (priority, node.estimate.time))
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for (drv, node) in &self.s.nodes.iter().collect::<BTreeMap<_, _>>() {
                let (priority, chain) = expected[drv];
                for input in node.pending.keys() {
                    if let Some(before) = expected.get_mut(input) {
                        let time = self.s.nodes[input].estimate.time;
                        let after = (before.0.max(priority), before.1.max(time + chain));
                        changed |= *before != after;
                        *before = after;
                    }
                }
            }
        }
        let mut ready = BTreeSet::new();
        for (drv, expected) in expected {
            let node = &self.s.nodes[drv];
            if node.is_wanted() && node.state != NodeState::Done {
                assert_eq!((node.priority, node.chain), expected, "{drv}");
            }
            if node.state == NodeState::Ready {
                ready.insert(node.urgency());
                for (id, worker) in self.s.builders(node) {
                    let place = self.s.place(node, &BTreeMap::new());
                    assert!(
                        !worker.running.is_empty() || matches!(place, Some(Place::Later(..))),
                        "{drv} waits for idle {id}"
                    );
                    let same = worker.running.get(drv);
                    assert!(same.is_none_or(|running| running.standing == Standing::Stopping));
                }
            }
        }
        assert_eq!(self.s.ready, ready);
        if self.stopping.is_empty() {
            for (_, drv) in &ready {
                let node = &self.s.nodes[drv];
                let place = self.s.place(node, &BTreeMap::new());
                if matches!(place, Some(Place::Later(..))) {
                    continue;
                }
                if self.s.builders(node).count() > 0 {
                    assert!(self.s.make_room(drv, &BTreeMap::new()).is_none(), "{drv}");
                    break;
                }
            }
        }
        for (id, worker) in &self.s.workers {
            assert!(worker.running.len() <= worker.info.jobs);
            for (drv, running) in &worker.running {
                let node = self.s.nodes.get(drv);
                let queued = node.is_some_and(|node| node.state == NodeState::Running(*id));
                let stopping = running.standing == Standing::Stopping;
                assert_eq!(queued, !stopping, "{drv}");
            }
        }
    }
}

#[test]
fn random_runs_keep_the_order_right_leave_nothing_idle_and_finish() {
    for seed in 0..20 {
        let mut world = World::new(seed);
        world.add_worker();
        for _ in 0..OPERATIONS {
            world.step();
            world.check();
        }
        let mut last = info("last", 4);
        last.features.push("kvm".to_owned());
        let actions = world.s.add_worker(0, last);
        world.apply(actions);
        while !(world.evals.is_empty()
            && world.plans.is_empty()
            && world.running.is_empty()
            && world.stopping.is_empty())
        {
            world.answer(false);
            world.check();
        }
        assert!(world.unfinished.is_empty(), "{:?}", world.unfinished);
    }
}
