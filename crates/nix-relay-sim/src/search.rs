use crate::{
    engine::{End, Engine, Event, Order, Outcome, Pool},
    machine::State,
    random::Random,
    scenario::{MachineId, Scenario, StepId},
};

const HOTTEST: f64 = 0.01;
const SLACK: f64 = 1e-6;

#[derive(Debug, Clone, Copy)]
struct Slot {
    step: StepId,
    machine: MachineId,
    beside: f64,
}

type Schedule = Vec<Slot>;

struct Follow<'s> {
    schedule: &'s Schedule,
}

struct Guess<'r> {
    random: &'r mut Random,
    ranks: Vec<f64>,
    crowding: f64,
    doubt: f64,
}

struct Spot<'s> {
    machine: MachineId,
    state: &'s State<'s>,
    load: f64,
    count: usize,
}

pub fn search(scenario: &Scenario, from: &[&Outcome], tries: usize, seed: u64) -> Option<Outcome> {
    let mut random = Random::new(seed);
    let guesses = tries / 4;
    let chains = chains(scenario);
    let mut guessed: Option<Outcome> = None;
    for _ in 0..guesses {
        let outcome = guess(scenario, &chains, &mut random);
        guessed = better(guessed, outcome);
    }
    let starts: Vec<&Outcome> = from.iter().copied().chain(guessed.as_ref()).collect();
    let each = (tries - guesses) / (starts.len() + 1);
    let mut best: Option<Outcome> = None;
    for start in &starts {
        let improved = improve(scenario, start, each, &mut random);
        best = better(best, Some(improved));
    }
    let last = best
        .as_ref()
        .map(|best| improve(scenario, best, each, &mut random));
    better(best, last)
}

fn better(best: Option<Outcome>, other: Option<Outcome>) -> Option<Outcome> {
    match (best, other) {
        (Some(best), Some(other)) if other.cost < best.cost => Some(other),
        (None, other) => other,
        (best, _) => best,
    }
}

fn chains(scenario: &Scenario) -> Vec<f64> {
    let fastest = |step| {
        let machines = scenario.machines.iter();
        let times = machines.map(|machine| machine.building_alone(step));
        times.fold(f64::MAX, f64::min)
    };
    let mut chains: Vec<f64> = scenario.steps.iter().map(fastest).collect();
    for step in scenario.steps.iter().rev() {
        let behind = chains.get(step.id).copied().unwrap_or_default();
        for &input in &step.inputs {
            let time = scenario.steps.get(input).map_or(0.0, fastest);
            if let Some(chain) = chains.get_mut(input) {
                *chain = chain.max(time + behind);
            }
        }
    }
    chains
}

fn guess(scenario: &Scenario, chains: &[f64], random: &mut Random) -> Option<Outcome> {
    let noise = random.spread(0.05, 5.0);
    let mut ranks: Vec<f64> = chains
        .iter()
        .map(|chain| {
            let shift: f64 = random.between(-noise, noise);
            chain * shift.exp()
        })
        .collect();
    if random.one_in(2) {
        for build in &scenario.scored.builds {
            let shift: f64 = random.between(0.0, 4.0);
            for &step in &build.steps {
                if let Some(rank) = ranks.get_mut(step) {
                    *rank *= shift.exp();
                }
            }
        }
    }
    let mut pool = Guess {
        ranks,
        crowding: random.between(0.0, 1.0),
        doubt: random.spread(0.01, 1.0),
        random,
    };
    Engine::new(scenario).run(&mut pool, &scenario.scored).ok()
}

impl Pool for Guess<'_> {
    const LEARNS: bool = false;

    fn hear(&mut self, engine: &Engine<'_>, _: f64, _: Event<'_>) -> Vec<Order> {
        let steps = engine.scenario().steps.iter();
        let mut ready: Vec<(f64, StepId)> = steps
            .filter(|step| engine.is_ready(step.id))
            .map(|step| {
                (
                    self.ranks.get(step.id).copied().unwrap_or_default(),
                    step.id,
                )
            })
            .collect();
        ready.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut spots: Vec<Spot<'_>> = engine
            .machines()
            .map(|(machine, state)| Spot {
                machine,
                state,
                load: state.load(),
                count: state.running.len(),
            })
            .collect();
        let mut orders = Vec::new();
        for (_, id) in ready {
            let Some(step) = engine.scenario().steps.get(id) else {
                continue;
            };
            let mut found: Option<(f64, &mut Spot<'_>)> = None;
            for spot in &mut spots {
                let machine = spot.state.machine;
                let cores = machine.cores as f64;
                if spot.count >= machine.cores || spot.load > cores * self.crowding {
                    continue;
                }
                let width = step.width().min(machine.cores) as f64;
                let crowd = ((spot.load + width) / cores).max(1.0);
                let doubt: f64 = self.random.between(-self.doubt, self.doubt);
                let time = machine.building_alone(step) * crowd * doubt.exp();
                if found.as_ref().is_none_or(|(best, _)| time < *best) {
                    found = Some((time, spot));
                }
            }
            if let Some((_, spot)) = found {
                spot.load += step.width().min(spot.state.machine.cores) as f64;
                spot.count += 1;
                orders.push(Order::Start {
                    machine: spot.machine,
                    step: id,
                });
            }
        }
        orders
    }
}

impl Pool for Follow<'_> {
    const LEARNS: bool = false;

    fn hear(&mut self, engine: &Engine<'_>, _: f64, _: Event<'_>) -> Vec<Order> {
        let mut machines: Vec<(MachineId, f64, usize)> = engine
            .machines()
            .map(|(id, state)| (id, state.load(), state.running.len()))
            .collect();
        let mut orders = Vec::new();
        for slot in self.schedule {
            if engine.has_started(slot.step) || !engine.has_arrived(slot.step) {
                continue;
            }
            let Some(index) = machines.iter().position(|(id, ..)| *id == slot.machine) else {
                continue;
            };
            let starts = engine.is_ready(slot.step)
                && machines
                    .get(index)
                    .is_some_and(|&(_, load, count)| count == 0 || load <= slot.beside + SLACK);
            if !starts {
                machines.swap_remove(index);
                if machines.is_empty() {
                    break;
                }
                continue;
            }
            let step = engine.scenario().steps.get(slot.step);
            let machine = engine.scenario().machines.get(slot.machine);
            if let (Some(step), Some(machine), Some((_, load, count))) =
                (step, machine, machines.get_mut(index))
            {
                *load += step.width().min(machine.cores) as f64;
                *count += 1;
            }
            orders.push(Order::Start {
                machine: slot.machine,
                step: slot.step,
            });
        }
        orders
    }
}

fn schedule(outcome: &Outcome) -> Schedule {
    let mut spans: Vec<_> = outcome
        .spans
        .iter()
        .filter(|span| span.end == End::Built)
        .collect();
    spans.sort_by(|a, b| {
        a.from
            .total_cmp(&b.from)
            .then(a.beside.total_cmp(&b.beside))
    });
    spans
        .into_iter()
        .map(|span| Slot {
            step: span.step,
            machine: span.machine,
            beside: span.beside,
        })
        .collect()
}

fn improve(scenario: &Scenario, start: &Outcome, tries: usize, random: &mut Random) -> Outcome {
    let mut current = schedule(start);
    let mut cost = start.cost;
    let mut best = start.clone();
    for attempt in 0..tries {
        let heat = HOTTEST * (1.0 - attempt as f64 / tries as f64);
        let mut changed = current.clone();
        for _ in 0..=random.below(3) {
            change(scenario, &mut changed, random);
        }
        let mut pool = Follow { schedule: &changed };
        let Ok(outcome) = Engine::new(scenario).run(&mut pool, &scenario.scored) else {
            continue;
        };
        let worse = (outcome.cost - cost) / cost;
        if worse <= 0.0 || random.between(0.0, 1.0) < (-worse / heat).exp() {
            current = changed;
            cost = outcome.cost;
            if cost < best.cost {
                best = outcome;
            }
        }
    }
    best
}

fn change(scenario: &Scenario, schedule: &mut Schedule, random: &mut Random) {
    let builds = &scenario.scored.builds;
    if builds.len() > 1 && random.one_in(50) {
        if let Some(build) = builds.get(random.below(builds.len())) {
            schedule.sort_by_key(|slot| !build.steps.contains(&slot.step));
        }
        return;
    }
    let from = random.below(schedule.len());
    let Some(mut slot) = schedule.get(from).copied() else {
        return;
    };
    let what = random.below(4);
    if what == 0 || what == 1 {
        slot.machine = random.below(scenario.machines.len());
    }
    if what == 1 || what == 2 {
        let cores = scenario.machines.get(slot.machine);
        let cores = cores.map_or(1.0, |machine| machine.cores as f64);
        slot.beside = cores * random.pick(0.0, &[0.25, 0.5, 0.75, 1.0, 1.5]);
    }
    let to = if what == 2 {
        from
    } else {
        let (low, high) = bounds(scenario, schedule, from, slot.step);
        low + random.below(high - low + 1)
    };
    schedule.remove(from);
    schedule.insert(to, slot);
}

fn bounds(scenario: &Scenario, schedule: &Schedule, from: usize, step: StepId) -> (usize, usize) {
    let inputs = |id: StepId| scenario.steps.get(id).map_or(&[][..], |step| &step.inputs);
    let before = schedule.iter().take(from).enumerate();
    let mut before = before.rev();
    let low = before.find(|(_, slot)| inputs(step).contains(&slot.step));
    let mut after = schedule.iter().enumerate().skip(from + 1);
    let high = after.find(|(_, slot)| inputs(slot.step).contains(&step));
    (
        low.map_or(0, |(index, _)| index + 1),
        high.map_or(schedule.len().saturating_sub(1), |(index, _)| {
            index.saturating_sub(1)
        }),
    )
}

#[cfg(test)]
mod tests;
