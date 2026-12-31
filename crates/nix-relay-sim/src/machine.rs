use std::time::Duration;

use nix_relay_protocol::{Sampled, Usage};

use crate::scenario::{Machine, Stage, Step};

const SWAPPING: f64 = 0.2;
const STOPPING: f64 = 0.5;
const GIB: f64 = (1_u64 << 30) as f64;
const DONE: f64 = 1e-7;

pub struct State<'a> {
    pub machine: &'a Machine,
    pub present: bool,
    pub running: Vec<Run<'a>>,
    pub stored: Vec<bool>,
    pub outside_cores: f64,
    pub outside_memory: f64,
    pub outside_used: f64,
}

pub struct Run<'a> {
    pub step: &'a Step,
    pub since: f64,
    pub beside: f64,
    doing: Doing,
    left: f64,
    push: f64,
    measured: Measured,
}

#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Fetching,
    Building(usize, Stage),
    Pushing,
    Stopping,
    Finished,
}

#[derive(Default)]
struct Measured {
    fetch: f64,
    build: f64,
    push: f64,
    cpu: f64,
    slowed: f64,
    others: f64,
    peak: f64,
}

#[derive(Clone, Copy)]
struct Pace {
    used: f64,
    share: f64,
    clock: f64,
}

impl<'a> State<'a> {
    pub fn new(machine: &'a Machine, steps: usize) -> Self {
        Self {
            machine,
            present: true,
            running: Vec::new(),
            stored: vec![false; steps],
            outside_cores: 0.0,
            outside_memory: 0.0,
            outside_used: 0.0,
        }
    }

    pub fn load(&self) -> f64 {
        let widths = self.running.iter().map(|run| run.step.width());
        widths
            .map(|width| width.min(self.machine.cores) as f64)
            .sum()
    }

    pub fn start(&mut self, step: &'a Step, fetch: f64, push: f64, now: f64) {
        let mut run = Run {
            step,
            since: now,
            beside: self.load(),
            doing: Doing::Fetching,
            left: fetch,
            push,
            measured: Measured::default(),
        };
        run.skip_empty();
        self.running.push(run);
    }

    fn pace(&self) -> Pace {
        let cores = self.machine.cores as f64;
        let widths = self.running.iter().map(|run| run.width(self.machine));
        let wanted = self.outside_cores + widths.sum::<f64>();
        let used = wanted.min(cores);
        let memory = self.running.iter().map(|run| run.step.memory);
        let memory = self.outside_memory + memory.sum::<f64>();
        let swapping = if memory > self.machine.memory && self.running.len() > 1 {
            SWAPPING
        } else {
            1.0
        };
        Pace {
            used,
            share: if wanted > cores { cores / wanted } else { 1.0 },
            clock: self.machine.clock(used) * swapping,
        }
    }

    pub fn next(&self) -> f64 {
        let pace = self.pace();
        let ends = self.running.iter().map(|run| run.ends(self.machine, pace));
        ends.fold(f64::INFINITY, f64::min)
    }

    pub fn advance(&mut self, time: f64) {
        let pace = self.pace();
        self.outside_used += self.outside_cores * pace.share * time;
        for run in &mut self.running {
            run.advance(self.machine, pace, time);
        }
    }

    pub fn take_finished(&mut self) -> Option<Run<'a>> {
        let done = |run: &Run<'_>| run.doing == Doing::Finished;
        let index = self.running.iter().position(done)?;
        Some(self.running.remove(index))
    }

    pub fn take_stopped(&mut self) -> Option<Run<'a>> {
        let done = |run: &Run<'_>| run.doing == Doing::Stopping && run.left <= DONE;
        let index = self.running.iter().position(done)?;
        Some(self.running.remove(index))
    }

    pub fn stop(&mut self, step: usize) {
        for run in &mut self.running {
            if run.step.id == step {
                run.doing = Doing::Stopping;
                run.left = STOPPING;
            }
        }
    }
}

impl Run<'_> {
    fn width(&self, machine: &Machine) -> f64 {
        match &self.doing {
            Doing::Building(_, stage) => machine.width(stage),
            Doing::Fetching | Doing::Pushing | Doing::Stopping | Doing::Finished => 0.0,
        }
    }

    fn rate(&self, machine: &Machine, pace: Pace) -> f64 {
        match &self.doing {
            Doing::Building(_, stage) => machine.width(stage) * pace.share * pace.clock,
            Doing::Fetching | Doing::Pushing | Doing::Stopping | Doing::Finished => 1.0,
        }
    }

    fn ends(&self, machine: &Machine, pace: Pace) -> f64 {
        self.left / self.rate(machine, pace)
    }

    fn advance(&mut self, machine: &Machine, pace: Pace, time: f64) {
        let rate = self.rate(machine, pace);
        match self.doing {
            Doing::Fetching => self.measured.fetch += time,
            Doing::Pushing => self.measured.push += time,
            Doing::Building(_, stage) => {
                let width = machine.width(&stage);
                let own = width * pace.share;
                let others = (pace.used - own).max(0.0);
                let waiting = 1.0 - pace.share.powf(width);
                let measured = &mut self.measured;
                measured.build += time;
                measured.cpu += own * time;
                measured.others += others * time;
                measured.slowed += time * waiting * others / pace.used;
                measured.peak = measured.peak.max(own);
            }
            Doing::Stopping | Doing::Finished => {}
        }
        self.left -= time * rate;
        if self.left / rate <= DONE {
            self.left = 0.0;
            self.skip_empty();
        }
    }

    fn skip_empty(&mut self) {
        while self.left <= DONE {
            let stage = |index: usize| {
                let stage = self.step.stages.get(index);
                stage.map(|&stage| (Doing::Building(index, stage), stage.work))
            };
            let after = match self.doing {
                Doing::Fetching => stage(0),
                Doing::Building(index, _) => stage(index + 1),
                Doing::Pushing => Some((Doing::Finished, 0.0)),
                Doing::Stopping | Doing::Finished => return,
            };
            (self.doing, self.left) = after.unwrap_or((Doing::Pushing, self.push));
        }
    }

    pub fn usage(&self, machine: &Machine) -> Usage {
        let measured = &self.measured;
        let available = measured.build * machine.cores as f64;
        Usage {
            fetch: seconds(measured.fetch),
            build: seconds(measured.build),
            push: seconds(measured.push),
            output_size: None,
            cpu_user: Some(seconds(measured.cpu)),
            cpu_system: Some(Duration::ZERO),
            sampled: Some(Sampled {
                peak_millicores: whole(measured.peak * 1000.0),
                peak_memory: Some(bytes(self.step.memory)),
                read: None,
                written: None,
                cpu_wait: None,
                memory_wait: None,
                io_wait: None,
                slowed: Some(seconds(measured.slowed)),
                others_percent: Some(whole(100.0 * measured.others / available)),
            }),
        }
    }
}

pub fn undisturbed<'a>(machine: &'a Machine, step: &'a Step, fetch: f64, push: f64) -> Usage {
    let mut state = State::new(machine, 0);
    state.start(step, fetch, push, 0.0);
    loop {
        if let Some(run) = state.take_finished() {
            return run.usage(machine);
        }
        state.advance(state.next());
    }
}

pub fn seconds(time: f64) -> Duration {
    Duration::try_from_secs_f64(time).unwrap_or(Duration::ZERO)
}

pub fn bytes(gib: f64) -> u64 {
    whole(gib * GIB)
}

pub fn whole(value: f64) -> u64 {
    Duration::try_from_secs_f64(value).map_or(0, |value| value.as_secs())
}

#[cfg(test)]
mod tests;
