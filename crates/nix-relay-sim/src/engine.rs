use std::collections::BTreeSet;

use nix_relay_protocol::{Load, Priority, Usage};

use crate::{
    machine::{Run, State, bytes, whole},
    scenario::{BuildId, CACHE_HOST, MachineId, Outside, Period, Scenario, StepId, Trouble},
};

const REPORT: f64 = 5.0;
const PATIENCE: f64 = 3600.0;

pub trait Pool {
    const LEARNS: bool;

    fn hear(&mut self, engine: &Engine<'_>, at: f64, event: Event<'_>) -> Vec<Order>;
}

pub enum Event<'a> {
    Submitted {
        build: BuildId,
        priority: Priority,
        steps: &'a BTreeSet<StepId>,
    },
    Built {
        machine: MachineId,
        step: StepId,
        usage: Option<Box<Usage>>,
    },
    Failed {
        machine: MachineId,
        step: StepId,
    },
    Stopped {
        machine: MachineId,
        step: StepId,
    },
    Load {
        machine: MachineId,
        load: Load,
    },
    Left(MachineId),
    Joined(MachineId),
    Cancelled(BuildId),
}

#[derive(Debug, Clone, Copy)]
pub enum Order {
    Start { machine: MachineId, step: StepId },
    Stop { machine: MachineId, step: StepId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Built,
    Failed,
    Stopped,
    Lost,
}

#[derive(Debug, Clone, Copy)]
pub struct Span {
    pub step: StepId,
    pub machine: MachineId,
    pub from: f64,
    pub to: f64,
    pub beside: f64,
    pub end: End,
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub cost: f64,
    pub finished: f64,
    pub on_demand: Vec<f64>,
    pub spans: Vec<Span>,
    pub idle: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stuck {
    pub at: u64,
    pub waiting: usize,
}

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { at, waiting } = self;
        write!(f, "is stuck after {at} s with {waiting} steps ready")
    }
}

#[derive(Clone, Copy)]
enum Happening<'a> {
    Arrives(BuildId),
    Outside(&'a Outside),
    Trouble(&'a Trouble),
}

struct Asked {
    left: usize,
    settled: bool,
}

pub struct Engine<'a> {
    scenario: &'a Scenario,
    machines: Vec<State<'a>>,
    built: Vec<bool>,
    started: Vec<bool>,
    arrived: Vec<bool>,
}

impl<'a> Engine<'a> {
    pub fn new(scenario: &'a Scenario) -> Self {
        let steps = scenario.steps.len();
        let machines = scenario.machines.iter();
        Self {
            scenario,
            machines: machines.map(|m| State::new(m, steps)).collect(),
            built: vec![false; steps],
            started: vec![false; steps],
            arrived: vec![false; steps],
        }
    }

    pub const fn scenario(&self) -> &'a Scenario {
        self.scenario
    }

    pub fn machines(&self) -> impl Iterator<Item = (MachineId, &State<'a>)> {
        let machines = self.machines.iter().enumerate();
        machines.filter(|(_, machine)| machine.present)
    }

    pub fn has_built(&self, step: StepId) -> bool {
        self.built.get(step) == Some(&true)
    }

    pub fn has_started(&self, step: StepId) -> bool {
        self.started.get(step) == Some(&true)
    }

    pub fn has_arrived(&self, step: StepId) -> bool {
        self.arrived.get(step) == Some(&true)
    }

    pub fn is_ready(&self, step: StepId) -> bool {
        self.has_arrived(step)
            && !self.has_started(step)
            && self.scenario.steps.get(step).is_some_and(|step| {
                let mut inputs = step.inputs.iter();
                inputs.all(|&input| self.has_built(input))
            })
    }

    pub fn run<P: Pool>(&mut self, pool: &mut P, period: &'a Period) -> Result<Outcome, Stuck> {
        let mut run = Round {
            engine: self,
            pool,
            period,
            now: 0.0,
            asked: Vec::new(),
            outcome: Outcome::default(),
        };
        run.go()?;
        Ok(run.outcome)
    }

    fn start(&mut self, order: (MachineId, StepId), now: f64) {
        let (machine, step) = order;
        let steps = &self.scenario.steps;
        let (Some(state), Some(step)) = (self.machines.get_mut(machine), steps.get(step)) else {
            return;
        };
        let fetched = step
            .inputs
            .iter()
            .filter(|&&input| state.stored.get(input) != Some(&true));
        let fetched = fetched.filter_map(|&input| steps.get(input));
        let fetched = step.download + fetched.map(|step| step.output).sum::<f64>();
        let (fetch, push) = if machine == CACHE_HOST {
            (0.0, 0.0)
        } else {
            let bandwidth = state.machine.bandwidth;
            (fetched / bandwidth, step.output / bandwidth)
        };
        for &input in &step.inputs {
            set(&mut state.stored, input, true);
        }
        state.start(step, fetch, push, now);
        set(&mut self.started, step.id, true);
    }
}

fn set(flags: &mut [bool], index: usize, value: bool) {
    if let Some(flag) = flags.get_mut(index) {
        *flag = value;
    }
}

struct Round<'r, 'a, P> {
    engine: &'r mut Engine<'a>,
    pool: &'r mut P,
    period: &'a Period,
    now: f64,
    asked: Vec<Asked>,
    outcome: Outcome,
}

impl<'a, P: Pool> Round<'_, 'a, P> {
    fn happenings(&self) -> Vec<(f64, Happening<'a>)> {
        let builds = self.period.builds.iter().enumerate();
        let outside = self.period.outside.iter();
        let troubles = self.period.troubles.iter();
        let mut happenings: Vec<(f64, Happening<'a>)> = outside
            .map(|outside| (outside.at, Happening::Outside(outside)))
            .chain(builds.map(|(id, build)| (build.at, Happening::Arrives(id))))
            .chain(troubles.map(|trouble| {
                let at = match trouble {
                    Trouble::Leaves { at, .. }
                    | Trouble::Joins { at, .. }
                    | Trouble::Cancelled { at, .. } => *at,
                    Trouble::Fails { .. } => 0.0,
                };
                (at, Happening::Trouble(trouble))
            }))
            .collect();
        happenings.sort_by(|a, b| a.0.total_cmp(&b.0));
        happenings
    }

    fn go(&mut self) -> Result<(), Stuck> {
        let builds = self.period.builds.iter();
        self.asked = builds
            .map(|build| Asked {
                left: build.steps.len(),
                settled: false,
            })
            .collect();
        let happenings = self.happenings();
        let mut happenings = happenings.iter().peekable();
        let mut report = 0.0;
        let mut quiet = 0.0;
        loop {
            while let Some(&&(_, happening)) = happenings.peek().filter(|(at, _)| *at <= self.now) {
                happenings.next();
                self.happen(happening);
            }
            if P::LEARNS && report <= self.now {
                self.report(if report > 0.0 { REPORT } else { 0.0 });
                report = self.now + REPORT;
            }
            if self.asked.iter().all(|asked| asked.settled) {
                self.outcome.cost =
                    self.outcome.finished + self.outcome.on_demand.iter().sum::<f64>();
                return Ok(());
            }
            let machines = self.engine.machines.iter();
            let ends = machines.map(State::next).fold(f64::INFINITY, f64::min);
            let next = happenings.peek().map_or(f64::INFINITY, |(at, _)| *at);
            let mut time = ends.min(next - self.now);
            if P::LEARNS {
                time = time.min(report - self.now);
            }
            quiet = if ends.is_finite() || !self.is_asked() {
                0.0
            } else {
                quiet + time
            };
            if !time.is_finite() || quiet > PATIENCE {
                return Err(self.stuck());
            }
            self.pass(time);
        }
    }

    fn is_asked(&self) -> bool {
        let builds = self.period.builds.iter().zip(&self.asked);
        let mut arrived = builds.filter(|(build, _)| build.at <= self.now);
        arrived.any(|(_, asked)| !asked.settled)
    }

    fn stuck(&self) -> Stuck {
        let steps = self.engine.scenario.steps.iter();
        Stuck {
            at: whole(self.now),
            waiting: steps.filter(|step| self.engine.is_ready(step.id)).count(),
        }
    }

    fn pass(&mut self, time: f64) {
        if P::LEARNS {
            let steps = 0..self.engine.scenario.steps.len();
            let waiting = steps.filter(|&step| self.engine.is_ready(step)).count();
            let machines = self.engine.machines.iter();
            let idle = machines.filter(|state| state.present && state.running.is_empty());
            self.outcome.idle += time * idle.count().min(waiting) as f64;
        }
        self.now += time;
        for state in &mut self.engine.machines {
            state.advance(time);
        }
        for machine in 0..self.engine.machines.len() {
            let take = |engine: &mut Engine<'a>, from: fn(&mut State<'a>) -> Option<Run<'a>>| {
                engine.machines.get_mut(machine).and_then(from)
            };
            while let Some(run) = take(self.engine, State::take_finished) {
                self.finish(machine, &run);
            }
            while let Some(run) = take(self.engine, State::take_stopped) {
                self.record(machine, &run, End::Stopped);
                let step = run.step.id;
                self.tell(Event::Stopped { machine, step });
            }
        }
    }

    fn record(&mut self, machine: MachineId, run: &Run<'_>, end: End) {
        self.outcome.spans.push(Span {
            step: run.step.id,
            machine,
            from: run.since,
            to: self.now,
            beside: run.beside,
            end,
        });
    }

    fn tell(&mut self, event: Event<'_>) {
        for order in self.pool.hear(self.engine, self.now, event) {
            match order {
                Order::Start { machine, step } => self.engine.start((machine, step), self.now),
                Order::Stop { machine, step } => {
                    set(&mut self.engine.started, step, false);
                    if let Some(state) = self.engine.machines.get_mut(machine) {
                        state.stop(step);
                    }
                }
            }
        }
    }

    fn report(&mut self, elapsed: f64) {
        for machine in 0..self.engine.machines.len() {
            if let Some(state) = self.engine.machines.get_mut(machine) {
                let cores = if elapsed > 0.0 {
                    state.outside_used / elapsed
                } else {
                    state.outside_cores
                };
                state.outside_used = 0.0;
                let load = Load {
                    millicores: whole(cores * 1000.0),
                    memory: bytes(state.outside_memory),
                };
                if state.present {
                    self.tell(Event::Load { machine, load });
                }
            }
        }
    }

    fn happen(&mut self, happening: Happening<'a>) {
        match happening {
            Happening::Outside(outside) => {
                if let Some(state) = self.engine.machines.get_mut(outside.machine) {
                    state.outside_cores = outside.cores;
                    state.outside_memory = outside.memory;
                }
            }
            Happening::Arrives(id) => self.arrive(id),
            Happening::Trouble(trouble) => self.trouble(*trouble),
        }
    }

    fn arrive(&mut self, id: BuildId) {
        let Some(build) = self.period.builds.get(id) else {
            return;
        };
        for &step in &build.steps {
            set(&mut self.engine.arrived, step, true);
        }
        let steps = build.steps.iter();
        let left = steps.filter(|&&step| !self.engine.has_built(step)).count();
        if let Some(asked) = self.asked.get_mut(id) {
            asked.left = left;
        }
        self.tell(Event::Submitted {
            build: id,
            priority: build.priority,
            steps: &build.steps,
        });
        if left == 0 {
            self.settle(id, true);
        }
    }

    fn settle(&mut self, id: BuildId, succeeded: bool) {
        if let (Some(asked), Some(build)) = (self.asked.get_mut(id), self.period.builds.get(id))
            && !asked.settled
        {
            asked.settled = true;
            if succeeded {
                self.outcome.finished = self.outcome.finished.max(self.now);
                if build.priority == Priority::OnDemand {
                    self.outcome.on_demand.push(self.now - build.at);
                }
            }
        }
    }

    fn finish(&mut self, machine: MachineId, run: &Run<'_>) {
        let step = run.step.id;
        let mut troubles = self.period.troubles.iter();
        if troubles
            .any(|trouble| matches!(trouble, Trouble::Fails { step: fails } if *fails == step))
        {
            self.record(machine, run, End::Failed);
            self.tell(Event::Failed { machine, step });
            for id in self.builds_with(step) {
                self.settle(id, false);
            }
            return;
        }
        self.record(machine, run, End::Built);
        set(&mut self.engine.built, step, true);
        set(&mut self.engine.started, step, true);
        for holder in [machine, CACHE_HOST] {
            if let Some(state) = self.engine.machines.get_mut(holder) {
                set(&mut state.stored, step, true);
            }
        }
        for id in self.builds_with(step) {
            if let Some(asked) = self.asked.get_mut(id) {
                asked.left = asked.left.saturating_sub(1);
                if asked.left == 0 {
                    self.settle(id, true);
                }
            }
        }
        let machines = &self.engine.scenario.machines;
        let usage = machines.get(machine).filter(|_| P::LEARNS);
        let usage = usage.map(|machine| Box::new(run.usage(machine)));
        self.tell(Event::Built {
            machine,
            step,
            usage,
        });
    }

    fn builds_with(&self, step: StepId) -> Vec<BuildId> {
        let builds = self.period.builds.iter().enumerate();
        builds
            .filter(|(_, build)| build.at <= self.now && build.steps.contains(&step))
            .map(|(id, _)| id)
            .collect()
    }

    fn trouble(&mut self, trouble: Trouble) {
        match trouble {
            Trouble::Fails { .. } => {}
            Trouble::Cancelled { build, .. } => {
                if self.asked.get(build).is_some_and(|asked| !asked.settled) {
                    self.settle(build, false);
                    self.tell(Event::Cancelled(build));
                }
            }
            Trouble::Leaves { machine, .. } => {
                let state = self.engine.machines.get_mut(machine);
                let lost = state.map(|state| {
                    state.present = false;
                    std::mem::take(&mut state.running)
                });
                for run in lost.unwrap_or_default() {
                    self.record(machine, &run, End::Lost);
                    set(&mut self.engine.started, run.step.id, false);
                }
                self.tell(Event::Left(machine));
            }
            Trouble::Joins { machine, .. } => {
                if let Some(state) = self.engine.machines.get_mut(machine) {
                    state.present = true;
                }
                self.tell(Event::Joined(machine));
            }
        }
    }
}

#[cfg(test)]
mod tests;
