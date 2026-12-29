use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
};

use nix_relay_protocol::{
    BuildId, BuildRequest, BuildResult, ClientEvent, DrvPath, EvalResult, Job, Outcome, Plan,
    PlannedDerivation, PlannedOutput, Realised, RelayMessage, StorePath, WorkerInfo,
};

use self::inputs::{Inputs, Pending};

mod inputs;

pub type WorkerId = u64;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Worker(WorkerId, RelayMessage),
    Client(BuildId, ClientEvent),
}

struct Worker {
    info: WorkerInfo,
    cache_host: bool,
    running: HashSet<DrvPath>,
}

impl Worker {
    fn can_build(&self, drv: &PlannedDerivation) -> bool {
        (drv.system == "builtin" || self.info.systems.contains(&drv.system))
            && drv.features.iter().all(|f| self.info.features.contains(f))
    }

    fn free_slots(&self) -> usize {
        self.info.jobs.max(1).saturating_sub(self.running.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeState {
    Waiting,
    Ready,
    Running(WorkerId),
    Done,
}

struct Node {
    spec: PlannedDerivation,
    state: NodeState,
    known: HashMap<DrvPath, BTreeMap<String, StorePath>>,
    pending: Pending,
    dependents: HashSet<DrvPath>,
    steps_after: usize,
    builds: BTreeSet<BuildId>,
    outputs: BTreeMap<String, StorePath>,
    resolved: Inputs,
}

impl Node {
    fn new(mut spec: PlannedDerivation, build: BuildId) -> Self {
        let mut known: HashMap<DrvPath, BTreeMap<String, StorePath>> = HashMap::new();
        for Realised { drv, output, path } in &spec.known {
            known
                .entry(drv.clone())
                .or_default()
                .insert(output.clone(), path.clone());
        }
        let pending = std::mem::take(&mut spec.inputs)
            .into_iter()
            .map(|(input, wanted)| (input, vec![wanted]))
            .collect();
        Self {
            spec,
            state: NodeState::Waiting,
            known,
            pending,
            dependents: HashSet::new(),
            steps_after: 0,
            builds: BTreeSet::from([build]),
            outputs: BTreeMap::new(),
            resolved: Inputs::default(),
        }
    }

    fn paths(&self) -> impl Iterator<Item = &StorePath> {
        std::iter::once(&self.spec.drv)
            .chain(self.spec.outputs.values())
            .chain(self.outputs.values())
            .chain(self.spec.known.iter().map(|realised| &realised.path))
            .chain(self.resolved.paths())
    }
}

struct Expansion {
    wanted: BTreeSet<String>,
    waiting: BTreeSet<DrvPath>,
    state: ExpansionState,
}

enum ExpansionState {
    Queued,
    Planning(WorkerId),
    Planned(BTreeMap<String, PlannedOutput>),
}

enum Phase {
    Queued,
    Evaluating(WorkerId),
    Building {
        outputs: BTreeMap<String, PlannedOutput>,
        remaining: HashSet<DrvPath>,
    },
}

struct Build {
    request: BuildRequest,
    phase: Phase,
}

pub struct Scheduler {
    cache_url: String,
    cache_host: String,
    workers: BTreeMap<WorkerId, Worker>,
    builds: BTreeMap<BuildId, Build>,
    protected: BTreeMap<BuildId, BTreeSet<StorePath>>,
    expansions: BTreeMap<(BuildId, DrvPath), Expansion>,
    nodes: HashMap<DrvPath, Node>,
    ready: VecDeque<DrvPath>,
}

impl Scheduler {
    pub fn new(cache_url: String, cache_host: String) -> Self {
        Self {
            cache_url,
            cache_host,
            workers: BTreeMap::new(),
            builds: BTreeMap::new(),
            protected: BTreeMap::new(),
            expansions: BTreeMap::new(),
            nodes: HashMap::new(),
            ready: VecDeque::new(),
        }
    }

    pub fn eval_worker(&self, build: BuildId) -> Option<WorkerId> {
        match self.builds.get(&build)?.phase {
            Phase::Evaluating(worker) => Some(worker),
            Phase::Queued | Phase::Building { .. } => None,
        }
    }

    pub fn is_cache_host(&self, machine: &str) -> bool {
        machine == self.cache_host
    }

    pub fn add_worker(&mut self, id: WorkerId, info: WorkerInfo) -> Vec<Action> {
        let mut actions = Vec::new();
        let cache_host = self.is_cache_host(&info.machine);
        if cache_host {
            for (&build, paths) in &self.protected {
                actions.push(Action::Worker(
                    id,
                    RelayMessage::Protect {
                        build,
                        paths: paths.iter().cloned().collect(),
                    },
                ));
            }
        }
        self.workers.insert(
            id,
            Worker {
                info,
                cache_host,
                running: HashSet::new(),
            },
        );
        actions.extend(self.dispatch());
        actions
    }

    pub fn remove_worker(&mut self, id: WorkerId) -> Vec<Action> {
        if self.workers.remove(&id).is_none() {
            return Vec::new();
        }
        for build in self.builds.values_mut() {
            if matches!(build.phase, Phase::Evaluating(worker) if worker == id) {
                build.phase = Phase::Queued;
            }
        }
        for expansion in self.expansions.values_mut() {
            if matches!(expansion.state, ExpansionState::Planning(worker) if worker == id) {
                expansion.state = ExpansionState::Queued;
            }
        }
        let mut requeued: Vec<DrvPath> = self
            .nodes
            .iter_mut()
            .filter(|(_, node)| node.state == NodeState::Running(id))
            .map(|(drv, node)| {
                node.state = NodeState::Ready;
                drv.clone()
            })
            .collect();
        requeued.sort();
        self.ready.extend(requeued);
        self.dispatch()
    }

    pub fn submit(&mut self, build: BuildId, request: BuildRequest) -> Vec<Action> {
        self.builds.insert(
            build,
            Build {
                request,
                phase: Phase::Queued,
            },
        );
        self.dispatch()
    }

    pub fn upload_requested(
        &self,
        worker: WorkerId,
        build: BuildId,
        paths: Vec<String>,
    ) -> Vec<Action> {
        if self.eval_worker(build) == Some(worker) {
            vec![Action::Client(build, ClientEvent::Upload { paths })]
        } else {
            Vec::new()
        }
    }

    pub fn upload_done(&self, build: BuildId) -> Vec<Action> {
        self.eval_worker(build)
            .map(|worker| {
                vec![Action::Worker(
                    worker,
                    RelayMessage::UploadDone { upload: build },
                )]
            })
            .unwrap_or_default()
    }

    pub fn eval_log(&self, worker: WorkerId, build: BuildId, line: String) -> Vec<Action> {
        if self.eval_worker(build) == Some(worker) {
            vec![Action::Client(build, ClientEvent::Log { drv: None, line })]
        } else {
            Vec::new()
        }
    }

    pub fn build_log(&self, drv: &str, line: &str) -> Vec<Action> {
        self.nodes
            .get(drv)
            .map(|node| {
                node.builds
                    .iter()
                    .map(|&build| {
                        Action::Client(
                            build,
                            ClientEvent::Log {
                                drv: Some(drv.to_owned()),
                                line: line.to_owned(),
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn client_gone(&mut self, build: BuildId) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut holders = self.cache_hosts();
        if let Some(removed) = self.builds.remove(&build) {
            if let Phase::Evaluating(worker) = removed.phase {
                actions.push(Action::Worker(
                    worker,
                    RelayMessage::UploadDone { upload: build },
                ));
                holders.insert(worker);
            }
            self.detach(build, &mut actions);
        }
        self.protected.remove(&build);
        for worker in holders {
            actions.push(Action::Worker(worker, RelayMessage::Release { build }));
        }
        actions.extend(self.dispatch());
        actions
    }

    fn cache_hosts(&self) -> BTreeSet<WorkerId> {
        self.workers
            .iter()
            .filter(|(_, w)| w.cache_host)
            .map(|(&id, _)| id)
            .collect()
    }

    fn protect(
        &mut self,
        build: BuildId,
        paths: impl IntoIterator<Item = StorePath>,
        actions: &mut Vec<Action>,
    ) {
        let protected = self.protected.entry(build).or_default();
        let paths: Vec<StorePath> = paths
            .into_iter()
            .filter(|path| protected.insert(path.clone()))
            .collect();
        if paths.is_empty() {
            return;
        }
        for worker in self.cache_hosts() {
            actions.push(Action::Worker(
                worker,
                RelayMessage::Protect {
                    build,
                    paths: paths.clone(),
                },
            ));
        }
    }

    pub fn evaluated(
        &mut self,
        worker: WorkerId,
        build: BuildId,
        result: EvalResult,
    ) -> Vec<Action> {
        if self.eval_worker(build) != Some(worker) {
            return Vec::new();
        }
        let mut actions = Vec::new();
        match result {
            EvalResult::Failed { error } => {
                self.finish(build, Outcome::Failed { error }, &mut actions)
            }
            EvalResult::Planned { plan } => {
                self.protect(build, plan_paths(&plan), &mut actions);
                if let Some(b) = self.builds.get_mut(&build) {
                    b.phase = Phase::Building {
                        outputs: plan.outputs,
                        remaining: HashSet::new(),
                    };
                }
                self.merge(build, plan.derivations, &mut actions);
            }
        }
        actions.extend(self.dispatch());
        actions
    }

    pub fn planned(
        &mut self,
        worker: WorkerId,
        build: BuildId,
        drv: DrvPath,
        result: EvalResult,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        let Some(expansion) = self.expansions.get_mut(&(build, drv.clone())) else {
            return actions;
        };
        if !matches!(expansion.state, ExpansionState::Planning(by) if by == worker) {
            return actions;
        }
        match result {
            EvalResult::Failed { error } => {
                let error = format!("planning {drv} failed:\n{error}");
                self.finish(build, Outcome::Failed { error }, &mut actions);
            }
            EvalResult::Planned { plan } => {
                if !expansion
                    .wanted
                    .iter()
                    .all(|output| plan.outputs.contains_key(output))
                {
                    return actions;
                }
                let waiting = std::mem::take(&mut expansion.waiting);
                let paths = plan_paths(&plan);
                expansion.state = ExpansionState::Planned(plan.outputs);
                self.protect(build, paths, &mut actions);
                self.merge(build, plan.derivations, &mut actions);
                for node in waiting {
                    self.satisfy(&node, &drv, &mut actions);
                }
            }
        }
        actions.extend(self.dispatch());
        actions
    }

    pub fn built(&mut self, worker: WorkerId, drv: &str, result: BuildResult) -> Vec<Action> {
        if let Some(w) = self.workers.get_mut(&worker) {
            w.running.remove(drv);
        }
        let mut actions = Vec::new();
        let Some(node) = self.nodes.get_mut(drv) else {
            return self.dispatch();
        };
        if node.state != NodeState::Running(worker) {
            return self.dispatch();
        }
        match result {
            BuildResult::Succeeded { outputs } => {
                node.state = NodeState::Done;
                node.outputs = outputs.clone();
                let builds: Vec<BuildId> = node.builds.iter().copied().collect();
                let mut dependents: Vec<DrvPath> = node.dependents.iter().cloned().collect();
                dependents.sort();
                for &build in &builds {
                    actions.push(Action::Client(
                        build,
                        ClientEvent::Built {
                            drv: drv.to_owned(),
                        },
                    ));
                    self.protect(build, outputs.values().cloned(), &mut actions);
                    if let Some(Build {
                        phase: Phase::Building { remaining, .. },
                        ..
                    }) = self.builds.get_mut(&build)
                    {
                        remaining.remove(drv);
                    }
                }
                for dependent in dependents {
                    self.satisfy(&dependent, drv, &mut actions);
                }
                for build in builds {
                    self.finish_if_done(build, &mut actions);
                }
            }
            BuildResult::Failed { error } => {
                let name = self
                    .workers
                    .get(&worker)
                    .map_or_else(|| worker.to_string(), |w| w.info.name.clone());
                let error = format!("{drv} failed on {name}:\n{error}");
                let builds: Vec<BuildId> = node.builds.iter().copied().collect();
                for build in builds {
                    self.finish(
                        build,
                        Outcome::Failed {
                            error: error.clone(),
                        },
                        &mut actions,
                    );
                }
            }
        }
        actions.extend(self.dispatch());
        actions
    }

    fn merge(
        &mut self,
        build: BuildId,
        derivations: Vec<PlannedDerivation>,
        actions: &mut Vec<Action>,
    ) {
        let mut added = Vec::new();
        let mut joining = Vec::new();
        for spec in derivations {
            let drv = spec.drv.clone();
            if self.nodes.contains_key(&drv) {
                let available: HashSet<DrvPath> = spec
                    .known
                    .into_iter()
                    .map(|realised| realised.drv)
                    .collect();
                joining.push((drv, available));
            } else {
                self.nodes.insert(drv.clone(), Node::new(spec, build));
                added.push(drv);
            }
        }
        let mut shared: Vec<StorePath> = Vec::new();
        while let Some((drv, available)) = joining.pop() {
            if let Some(node) = self.nodes.get_mut(&drv)
                && node.builds.insert(build)
            {
                shared.extend(node.paths().cloned());
                if node.spec.resolve {
                    joining.extend(
                        node.pending
                            .keys()
                            .filter(|input| !available.contains(*input))
                            .map(|input| (input.clone(), HashSet::new())),
                    );
                }
                added.push(drv);
            }
        }
        self.protect(build, shared, actions);
        added.sort();
        if let Some(Build {
            phase: Phase::Building { remaining, .. },
            ..
        }) = self.builds.get_mut(&build)
        {
            remaining.extend(
                added
                    .iter()
                    .filter(|drv| {
                        self.nodes
                            .get(*drv)
                            .is_some_and(|node| node.state != NodeState::Done)
                    })
                    .cloned(),
            );
        }
        actions.push(Action::Client(
            build,
            ClientEvent::Planned {
                derivations: added.len(),
            },
        ));
        for drv in &added {
            self.advance_all(drv, actions);
        }
        self.finish_if_done(build, actions);
    }

    fn finish_if_done(&mut self, build: BuildId, actions: &mut Vec<Action>) {
        let Some(Build {
            phase: Phase::Building { remaining, outputs },
            ..
        }) = self.builds.get(&build)
        else {
            return;
        };
        if !remaining.is_empty() {
            return;
        }
        let paths: Result<BTreeMap<String, StorePath>, String> = outputs
            .iter()
            .map(|(name, PlannedOutput { drv, path })| {
                let built = self.nodes.get(drv).and_then(|node| node.outputs.get(name));
                match built.or(path.as_ref()) {
                    Some(path) => Ok((name.clone(), path.clone())),
                    None => Err(format!("{drv} did not produce its output {name}")),
                }
            })
            .collect();
        let outcome = match paths {
            Ok(outputs) => Outcome::Succeeded {
                outputs,
                cache: self.cache_url.clone(),
            },
            Err(error) => Outcome::Failed { error },
        };
        self.finish(build, outcome, actions);
    }

    fn finish(&mut self, build: BuildId, outcome: Outcome, actions: &mut Vec<Action>) {
        if self.builds.remove(&build).is_some() {
            self.detach(build, actions);
            actions.push(Action::Client(build, ClientEvent::Finished { outcome }));
        }
    }

    fn detach(&mut self, build: BuildId, actions: &mut Vec<Action>) {
        self.expansions.retain(|&(owner, _), _| owner != build);
        let mut orphaned: Vec<DrvPath> = self
            .nodes
            .iter_mut()
            .filter_map(|(drv, node)| {
                (node.builds.remove(&build) && node.builds.is_empty()).then(|| drv.clone())
            })
            .collect();
        orphaned.sort();
        for drv in orphaned {
            let Some(node) = self.nodes.remove(&drv) else {
                continue;
            };
            let mut dependents: Vec<DrvPath> = node.dependents.into_iter().collect();
            dependents.sort();
            for dependent in dependents {
                self.satisfy(&dependent, &drv, actions);
            }
        }
    }

    fn dispatch(&mut self) -> Vec<Action> {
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
        let name = self
            .workers
            .get(&worker)
            .map(|w| w.info.name.clone())
            .unwrap_or_default();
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
        self.ready.make_contiguous().sort_by_cached_key(|drv| {
            Reverse(self.nodes.get(drv).map_or(0, |node| node.steps_after))
        });
        let mut deferred = VecDeque::new();
        while self.has_free_slot()
            && let Some(drv) = self.ready.pop_front()
        {
            let Some(node) = self.nodes.get(&drv) else {
                continue;
            };
            if node.state != NodeState::Ready {
                continue;
            }
            let Some(worker) = self.pick_worker(node) else {
                deferred.push_back(drv);
                continue;
            };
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
            let name = match self.workers.get_mut(&worker) {
                Some(w) => {
                    w.running.insert(drv.clone());
                    w.info.name.clone()
                }
                None => continue,
            };
            if let Some(node) = self.nodes.get_mut(&drv) {
                node.state = NodeState::Running(worker);
            }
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
        deferred.append(&mut self.ready);
        self.ready = deferred;
    }

    fn has_free_slot(&self) -> bool {
        self.workers.values().any(|w| w.free_slots() > 0)
    }

    fn pick_worker(&self, node: &Node) -> Option<WorkerId> {
        let local_only = node.spec.prefer_local
            && self
                .workers
                .values()
                .any(|w| w.cache_host && w.can_build(&node.spec));
        self.workers
            .iter()
            .filter(|(_, w)| w.can_build(&node.spec) && w.free_slots() > 0)
            .filter(|(_, w)| !local_only || w.cache_host)
            .max_by_key(|(_, w)| w.free_slots())
            .map(|(&id, _)| id)
    }
}

fn plan_paths(plan: &Plan) -> BTreeSet<StorePath> {
    plan.outputs
        .values()
        .filter_map(|output| output.path.as_ref())
        .chain(&plan.available)
        .chain(
            plan.derivations
                .iter()
                .flat_map(|d| std::iter::once(&d.drv).chain(d.outputs.values())),
        )
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
