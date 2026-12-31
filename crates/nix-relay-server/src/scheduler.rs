use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::Duration,
};

use nix_relay_protocol::{
    BuildId, BuildRequest, BuildResult, ClientEvent, DrvPath, EvalResult, Job, Load, Outcome, Plan,
    PlannedDerivation, PlannedOutput, Priority, Realised, RelayMessage, StorePath, WorkerInfo,
    store_path_name,
};

use self::{
    inputs::{Inputs, Pending},
    needs::Needs,
    workers::Worker,
};
use crate::{
    history::{Estimate, History, cpu},
    measurements::Note,
};

mod chains;
mod dispatch;
mod inputs;
mod needs;
mod place;
mod workers;

pub type WorkerId = u64;
type Urgency = (Reverse<(Priority, Duration)>, DrvPath);

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Worker(WorkerId, RelayMessage),
    Client(BuildId, ClientEvent),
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
    estimate: Estimate,
    chain: Duration,
    priority: Priority,
    builds: BTreeSet<BuildId>,
    outputs: BTreeMap<String, StorePath>,
    resolved: Inputs,
}

impl Node {
    fn new(
        mut spec: PlannedDerivation,
        build: BuildId,
        priority: Priority,
        estimate: Estimate,
    ) -> Self {
        let time = estimate.time;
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
            estimate,
            chain: time,
            priority,
            builds: BTreeSet::from([build]),
            outputs: BTreeMap::new(),
            resolved: Inputs::default(),
        }
    }

    fn is_wanted(&self) -> bool {
        !self.builds.is_empty()
    }

    fn urgency(&self) -> Urgency {
        (Reverse((self.priority, self.chain)), self.spec.drv.clone())
    }

    fn job(&self) -> Job {
        Job {
            drv: self.spec.drv.clone(),
            outputs: self.spec.outputs.clone(),
            fetch: self.resolved.fetch(),
            resolve: self
                .spec
                .resolve
                .then(|| self.resolved.all(&self.spec.known)),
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
    priority: Priority,
    phase: Phase,
    needs: Needs,
}

pub struct Scheduler {
    cache_url: String,
    cache_host: String,
    history: History,
    workers: BTreeMap<WorkerId, Worker>,
    builds: BTreeMap<BuildId, Build>,
    protected: BTreeMap<BuildId, BTreeSet<StorePath>>,
    expansions: BTreeMap<(BuildId, DrvPath), Expansion>,
    nodes: HashMap<DrvPath, Node>,
    ready: BTreeSet<Urgency>,
    started: u64,
    now: Duration,
    notes: Vec<Note>,
}

impl Scheduler {
    pub fn new(cache_url: String, cache_host: String, history: History) -> Self {
        Self {
            cache_url,
            cache_host,
            history,
            workers: BTreeMap::new(),
            builds: BTreeMap::new(),
            protected: BTreeMap::new(),
            expansions: BTreeMap::new(),
            nodes: HashMap::new(),
            ready: BTreeSet::new(),
            started: 0,
            now: Duration::ZERO,
            notes: Vec::new(),
        }
    }

    pub const fn set_time(&mut self, now: Duration) {
        self.now = now;
    }

    pub fn loaded(&mut self, worker: WorkerId, outside: Option<Load>) -> Vec<Action> {
        if let Some(worker) = self.workers.get_mut(&worker) {
            worker.outside = outside;
        }
        self.dispatch()
    }

    pub fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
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
                outside: None,
                running: BTreeMap::new(),
            },
        );
        actions.extend(self.dispatch());
        actions
    }

    pub fn remove_worker(&mut self, id: WorkerId) -> Vec<Action> {
        if self.workers.remove(&id).is_none() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let mut interrupted = Vec::new();
        for (&build, state) in &mut self.builds {
            if matches!(state.phase, Phase::Evaluating(worker) if worker == id) {
                state.phase = Phase::Queued;
                state.needs.clear();
                interrupted.push(build);
            }
        }
        for build in interrupted {
            self.detach(build, &mut actions);
        }
        for expansion in self.expansions.values_mut() {
            if matches!(expansion.state, ExpansionState::Planning(worker) if worker == id) {
                expansion.state = ExpansionState::Queued;
            }
        }
        self.nodes
            .retain(|_, node| node.state != NodeState::Running(id) || node.is_wanted());
        let requeued: BTreeSet<Urgency> = self
            .nodes
            .values_mut()
            .filter(|node| node.state == NodeState::Running(id))
            .map(|node| {
                node.state = NodeState::Ready;
                node.urgency()
            })
            .collect();
        for (_, drv) in &requeued {
            self.notes.push(Note::Ready(drv.clone()));
        }
        self.ready.extend(requeued);
        actions.extend(self.dispatch());
        actions
    }

    pub fn submit(
        &mut self,
        build: BuildId,
        priority: Priority,
        request: BuildRequest,
    ) -> Vec<Action> {
        self.builds.insert(
            build,
            Build {
                request,
                priority,
                phase: Phase::Queued,
                needs: Needs::new(),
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

    fn worker_name(&self, id: WorkerId) -> String {
        self.workers
            .get(&id)
            .map_or_else(|| id.to_string(), |w| w.info.name.clone())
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
        let ran = self
            .workers
            .get_mut(&worker)
            .and_then(|w| w.running.remove(drv));
        if let Some(running) = &ran
            && let Some(w) = self.workers.get(&worker)
            && let BuildResult::Succeeded {
                usage: Some(usage), ..
            } = &result
        {
            self.history
                .record(drv, &running.recipe, &w.info.machine, usage);
            tracing::info!(
                name = store_path_name(drv),
                worker = %w.info.name,
                fetch = ?usage.fetch,
                build = ?usage.build,
                push = ?usage.push,
                cpu = ?cpu(usage),
                "built"
            );
        }
        let mut actions = Vec::new();
        let Some(node) = self.nodes.get_mut(drv) else {
            return self.dispatch();
        };
        if node.state == NodeState::Ready
            && matches!(result, BuildResult::Succeeded { .. })
            && ran.is_some()
        {
            self.ready.remove(&node.urgency());
            self.notes.push(Note::Dropped(drv.to_owned()));
            node.state = NodeState::Running(worker);
        }
        if node.state != NodeState::Running(worker) {
            return self.dispatch();
        }
        if !node.is_wanted() {
            self.nodes.remove(drv);
            return self.dispatch();
        }
        node.state = NodeState::Done;
        match result {
            BuildResult::Succeeded { outputs, .. } => {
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
                    self.answer_needs(build, &mut actions);
                    self.finish_if_done(build, &mut actions);
                }
            }
            BuildResult::Failed { error } => {
                let builds: Vec<BuildId> = node.builds.iter().copied().collect();
                let name = self.worker_name(worker);
                let error = format!("{drv} failed on {name}:\n{error}");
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

    pub fn stopped(&mut self, worker: WorkerId, drv: &str) -> Vec<Action> {
        if let Some(w) = self.workers.get_mut(&worker) {
            w.running.remove(drv);
        }
        self.dispatch()
    }

    fn merge(
        &mut self,
        build: BuildId,
        derivations: Vec<PlannedDerivation>,
        actions: &mut Vec<Action>,
    ) {
        let Some(&Build { priority, .. }) = self.builds.get(&build) else {
            return;
        };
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
                let estimate = self.history.estimate(&drv, &spec.recipe);
                self.nodes
                    .insert(drv.clone(), Node::new(spec, build, priority, estimate));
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
                self.raise(&drv, priority, Duration::ZERO);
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
            if let Some(node) = self.nodes.get(drv)
                && let NodeState::Running(worker) = node.state
            {
                actions.push(self.started(worker, drv, build));
            }
            self.advance_all(drv, actions);
        }
        let waiting: Vec<DrvPath> = self
            .expansions
            .iter()
            .filter(|((_, drv), _)| added.binary_search(drv).is_ok())
            .flat_map(|(_, expansion)| expansion.waiting.iter().cloned())
            .collect();
        added.extend(waiting);
        self.extend_chains(&added);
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
        let outcome = match self.made(outputs) {
            Ok(outputs) => Outcome::Succeeded {
                outputs,
                cache: self.cache_url.clone(),
            },
            Err(error) => Outcome::Failed { error },
        };
        self.finish(build, outcome, actions);
    }

    fn finish(&mut self, build: BuildId, outcome: Outcome, actions: &mut Vec<Action>) {
        if let Some(removed) = self.builds.remove(&build) {
            if let Phase::Evaluating(worker) = removed.phase
                && !removed.needs.is_empty()
            {
                actions.push(Action::Worker(worker, RelayMessage::Release { build }));
            }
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
            let Some(node) = self.nodes.get_mut(&drv) else {
                continue;
            };
            let mut dependents: Vec<DrvPath> = node.dependents.drain().collect();
            if node.state == NodeState::Ready {
                self.notes.push(Note::Dropped(drv.clone()));
            }
            if !matches!(node.state, NodeState::Running(_)) {
                self.nodes.remove(&drv);
            }
            dependents.sort();
            for dependent in dependents {
                self.satisfy(&dependent, &drv, actions);
            }
        }
        self.rank_again();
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
