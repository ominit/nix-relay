use std::collections::BTreeSet;

use nix_relay_protocol::Priority;

pub type MachineId = usize;
pub type StepId = usize;
pub type BuildId = usize;

pub const CACHE_HOST: MachineId = 0;

#[derive(Debug, Clone)]
pub struct Scenario {
    pub shape: Shape,
    pub machines: Vec<Machine>,
    pub steps: Vec<Step>,
    pub warm_up: Period,
    pub scored: Period,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    Crates,
    Tangle,
    Chains,
    Fan,
    Giants,
}

#[derive(Debug, Clone)]
pub struct Machine {
    pub name: String,
    pub cores: usize,
    pub speed: f64,
    pub speed_when_full: f64,
    pub memory: f64,
    pub bandwidth: f64,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub id: StepId,
    pub name: String,
    pub inputs: Vec<StepId>,
    pub stages: Vec<Stage>,
    pub memory: f64,
    pub download: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    pub work: f64,
    pub width: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Period {
    pub builds: Vec<Build>,
    pub outside: Vec<Outside>,
    pub troubles: Vec<Trouble>,
}

#[derive(Debug, Clone)]
pub struct Build {
    pub at: f64,
    pub priority: Priority,
    pub steps: BTreeSet<StepId>,
}

#[derive(Debug, Clone, Copy)]
pub struct Outside {
    pub at: f64,
    pub machine: MachineId,
    pub cores: f64,
    pub memory: f64,
}

#[derive(Debug, Clone, Copy)]
pub enum Trouble {
    Leaves { at: f64, machine: MachineId },
    Joins { at: f64, machine: MachineId },
    Cancelled { at: f64, build: BuildId },
    Fails { step: StepId },
}

impl Shape {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Crates => "crates",
            Self::Tangle => "tangle",
            Self::Chains => "chains",
            Self::Fan => "fan",
            Self::Giants => "giants",
        }
    }
}

impl Machine {
    pub fn clock(&self, busy: f64) -> f64 {
        let crowding = 2.0f64
            .mul_add(busy / self.cores as f64, -1.0)
            .clamp(0.0, 1.0);
        self.speed * (1.0 - self.speed_when_full).mul_add(-crowding, 1.0)
    }

    pub fn width(&self, stage: &Stage) -> f64 {
        stage.width.min(self.cores) as f64
    }

    pub fn power(&self) -> f64 {
        self.cores as f64 * self.speed * self.speed_when_full
    }

    pub fn building_alone(&self, step: &Step) -> f64 {
        let time = |stage| {
            let width = self.width(stage);
            stage.work / (width * self.clock(width))
        };
        step.stages.iter().map(time).sum()
    }
}

impl Step {
    pub fn work(&self) -> f64 {
        self.stages.iter().map(|stage| stage.work).sum()
    }

    pub fn width(&self) -> usize {
        self.stages
            .iter()
            .map(|stage| stage.width)
            .max()
            .unwrap_or(1)
    }
}

impl Period {
    pub fn steps(&self) -> BTreeSet<StepId> {
        let steps = self.builds.iter().flat_map(|build| &build.steps);
        steps.copied().collect()
    }
}

impl Scenario {
    pub fn least_possible(&self, steps: &BTreeSet<StepId>) -> f64 {
        let mut ends = vec![0.0_f64; self.steps.len()];
        let mut work = 0.0;
        for &id in steps {
            let Some(step) = self.steps.get(id) else {
                continue;
            };
            let ready = step.inputs.iter().filter_map(|&input| ends.get(input));
            let ready = ready.copied().fold(0.0, f64::max);
            let alone = self.machines.iter().map(|m| m.building_alone(step));
            let end = ready + alone.fold(f64::MAX, f64::min);
            if let Some(slot) = ends.get_mut(id) {
                *slot = end;
            }
            work += step.work();
        }
        let power: f64 = self.machines.iter().map(Machine::power).sum();
        ends.into_iter().fold(work / power, f64::max)
    }
}
