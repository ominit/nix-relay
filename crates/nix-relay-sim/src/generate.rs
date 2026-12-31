use std::collections::BTreeSet;

use nix_relay_protocol::Priority;

use crate::{
    random::Random,
    scenario::{Build, Machine, Outside, Period, Scenario, Shape, Stage, Step, StepId, Trouble},
};

struct Project {
    name: String,
    templates: Vec<Template>,
    latest: Vec<Option<StepId>>,
}

struct Template {
    inputs: Vec<usize>,
    stages: Vec<Stage>,
    memory: f64,
    download: f64,
    output: f64,
    added_late: bool,
}

pub fn generate(seed: u64, trouble: bool) -> Scenario {
    let random = &mut Random::new(seed);
    let machines = machines(random);
    let shape = random.pick(
        Shape::Crates,
        &[Shape::Tangle, Shape::Chains, Shape::Fan, Shape::Giants],
    );
    let size = random.pick(12, &[25, 50, 100, 160]);
    let count = 1 + random.below(3).min(size / 12);
    let mut projects: Vec<Project> = (0..count)
        .map(|index| project(random, index, shape, size / count))
        .collect();
    let mut scenario = Scenario {
        shape,
        machines,
        steps: Vec::new(),
        warm_up: Period::default(),
        scored: Period::default(),
    };
    warm_up(random, &mut projects, &mut scenario);
    scored(random, &mut projects, &mut scenario);
    if trouble {
        scenario.scored.troubles = troubles(random, &scenario);
    }
    scenario
}

fn machines(random: &mut Random) -> Vec<Machine> {
    let count = random.pick(3, &[1, 2, 2, 3, 4, 5]);
    let alike = random.one_in(4);
    let mut machines: Vec<Machine> = Vec::new();
    for index in 0..count {
        let name = format!("m{index}");
        let machine = match machines.first() {
            Some(first) if alike => Machine {
                name,
                ..first.clone()
            },
            Some(_) | None => {
                let cores = random.pick(12, &[2, 4, 6, 8, 12, 16, 24]);
                Machine {
                    name,
                    cores,
                    speed: random.spread(0.4, 1.2),
                    speed_when_full: random.pick(1.0, &[0.85, 0.7]),
                    memory: cores as f64 * random.pick(2.0, &[1.0, 4.0]),
                    bandwidth: random.spread(20.0, 500.0),
                }
            }
        };
        machines.push(machine);
    }
    machines
}

fn project(random: &mut Random, index: usize, shape: Shape, size: usize) -> Project {
    let scale = random.spread(0.5, 4.0);
    let links = links(random, shape, size);
    let templates: Vec<Template> = links
        .into_iter()
        .map(|inputs| template(random, shape, scale, inputs))
        .collect();
    Project {
        name: format!("p{index}"),
        latest: vec![None; templates.len()],
        templates,
    }
}

fn links(random: &mut Random, shape: Shape, size: usize) -> Vec<Vec<usize>> {
    let any_before = |random: &mut Random, index: usize, most: usize| -> Vec<usize> {
        let picked: BTreeSet<usize> = (0..random.below(most + 1).min(index))
            .map(|_| random.below(index))
            .collect();
        picked.into_iter().collect()
    };
    match shape {
        Shape::Crates => {
            let mut links: Vec<Vec<usize>> = Vec::new();
            let mut crates: Vec<usize> = Vec::new();
            while links.len() < size {
                let own = links.len();
                let uses = any_before(random, crates.len(), 3);
                let uses = uses.into_iter().filter_map(|c| crates.get(c).copied());
                links.push(uses.collect());
                crates.push(own);
                for _ in 0..random.below(3) {
                    links.push(vec![own]);
                }
            }
            links
        }
        Shape::Tangle => (0..size)
            .map(|index| any_before(random, index, 3))
            .collect(),
        Shape::Chains => {
            let chains = 1 + random.below(size / 4);
            let mut ends: Vec<Option<usize>> = vec![None; chains];
            (0..size)
                .map(|index| {
                    let chain = random.below(chains);
                    let end = ends.get_mut(chain);
                    end.and_then(|end| end.replace(index)).into_iter().collect()
                })
                .collect()
        }
        Shape::Fan => {
            let bases = 1 + random.below(3);
            let joined = random.one_in(2);
            (0..size)
                .map(|index| {
                    if index < bases {
                        Vec::new()
                    } else if joined && index + 1 == size {
                        (bases..index).collect()
                    } else {
                        vec![random.below(bases)]
                    }
                })
                .collect()
        }
        Shape::Giants => (0..size)
            .map(|index| {
                if random.one_in(4) {
                    any_before(random, index, 1)
                } else {
                    Vec::new()
                }
            })
            .collect(),
    }
}

fn template(random: &mut Random, shape: Shape, scale: f64, inputs: Vec<usize>) -> Template {
    let giant = shape == Shape::Giants && random.one_in(8);
    let seconds = if giant {
        random.spread(100.0, 600.0)
    } else if shape == Shape::Giants {
        random.spread(1.0, 20.0)
    } else {
        random.spread(1.0, 120.0)
    };
    let width = if giant {
        random.pick(8, &[1, 12, 24])
    } else {
        random.pick(1, &[1, 1, 1, 2, 4, 8, 12])
    };
    let seconds = seconds * scale;
    let serial = if width == 1 {
        1.0
    } else {
        random.between(0.05, 0.5)
    };
    let mut stages = vec![Stage {
        work: seconds * serial,
        width: 1,
    }];
    if width > 1 {
        stages.push(Stage {
            work: seconds * (1.0 - serial) * width as f64,
            width,
        });
    }
    Template {
        inputs,
        stages,
        memory: random.spread(0.1, 1.0) * (width as f64).sqrt(),
        download: random.spread(1.0, 200.0),
        output: random.spread(0.5, 300.0),
        added_late: random.one_in(15),
    }
}

impl Project {
    fn change(
        &mut self,
        random: &mut Random,
        steps: &mut Vec<Step>,
        everything: bool,
        late: bool,
    ) -> BTreeSet<StepId> {
        let mut changed = BTreeSet::new();
        let edited = random.below(self.templates.len());
        for (index, template) in self.templates.iter().enumerate() {
            if template.added_late && !late {
                continue;
            }
            let latest = |input: &usize| self.latest.get(*input).copied().flatten();
            let inputs: Vec<StepId> = template.inputs.iter().filter_map(latest).collect();
            let has_changed = everything
                || index == edited
                || latest(&index).is_none()
                || inputs.iter().any(|input| changed.contains(input))
                || random.one_in(20);
            if !has_changed {
                continue;
            }
            let (new, cached): (Vec<StepId>, Vec<StepId>) = inputs
                .into_iter()
                .partition(|input| changed.contains(input));
            let cached = cached.iter().filter_map(|&input| steps.get(input));
            let cached: f64 = cached.map(|step| step.output).sum();
            let drift = random.spread(0.85, 1.18);
            let id = steps.len();
            steps.push(Step {
                id,
                name: format!("{}s{index}", self.name),
                inputs: new,
                stages: template
                    .stages
                    .iter()
                    .map(|stage| Stage {
                        work: stage.work * drift,
                        ..*stage
                    })
                    .collect(),
                memory: template.memory * random.spread(0.95, 1.05),
                download: template.download + cached,
                output: template.output,
            });
            changed.insert(id);
            if let Some(latest) = self.latest.get_mut(index) {
                *latest = Some(id);
            }
        }
        changed
    }
}

fn priority(random: &mut Random) -> Priority {
    random.pick(Priority::Background, &[Priority::OnDemand])
}

fn warm_up(random: &mut Random, projects: &mut [Project], scenario: &mut Scenario) {
    let updates = 2 + random.below(8);
    let mut at = 0.0;
    for round in 0..=updates {
        for project in &mut *projects {
            let everything = round == 0 || random.one_in(4);
            let steps = project.change(random, &mut scenario.steps, everything, false);
            if steps.is_empty() {
                continue;
            }
            let time = scenario.least_possible(&steps);
            scenario.warm_up.builds.push(Build {
                at,
                priority: priority(random),
                steps,
            });
            at += time * random.between(0.2, 2.5);
        }
    }
    scenario.warm_up.outside = outside(random, &scenario.machines, at);
}

fn scored(random: &mut Random, projects: &mut [Project], scenario: &mut Scenario) {
    let mut asked: Vec<BTreeSet<StepId>> = Vec::new();
    for project in projects {
        let everything = !random.one_in(4);
        let steps = project.change(random, &mut scenario.steps, everything, true);
        if random.one_in(3) {
            asked.push(part(random, &scenario.steps, &steps));
        }
        asked.push(steps);
    }
    let all = asked.iter().flatten().copied().collect();
    let time = scenario.least_possible(&all);
    let together = !random.one_in(3);
    for steps in asked {
        let at = if together {
            0.0
        } else {
            random.between(0.0, time * 0.7)
        };
        scenario.scored.builds.push(Build {
            at,
            priority: priority(random),
            steps,
        });
    }
    scenario.scored.outside = outside(random, &scenario.machines, time * 4.0);
}

fn part(random: &mut Random, steps: &[Step], from: &BTreeSet<StepId>) -> BTreeSet<StepId> {
    let mut wanted = BTreeSet::new();
    for &id in from.iter().rev() {
        let picked = random.one_in(4) || wanted.is_empty();
        if (picked || wanted.contains(&id))
            && let Some(step) = steps.get(id)
        {
            wanted.insert(id);
            wanted.extend(step.inputs.iter().copied());
        }
    }
    wanted
}

fn outside(random: &mut Random, machines: &[Machine], until: f64) -> Vec<Outside> {
    let mut outside = Vec::new();
    if !random.one_in(3) {
        return outside;
    }
    for (machine, state) in machines.iter().enumerate() {
        if random.one_in(2) {
            continue;
        }
        let mut at = 0.0;
        let mut busy = random.one_in(2);
        while at < until {
            let share = if busy { random.between(0.1, 0.9) } else { 0.0 };
            outside.push(Outside {
                at,
                machine,
                cores: state.cores as f64 * share,
                memory: state.memory * share * 0.3,
            });
            at += until * random.between(0.05, 0.6);
            busy = !busy;
        }
        outside.push(Outside {
            at,
            machine,
            cores: 0.0,
            memory: 0.0,
        });
    }
    outside.sort_by(|a, b| a.at.total_cmp(&b.at));
    outside
}

fn troubles(random: &mut Random, scenario: &Scenario) -> Vec<Trouble> {
    let steps: Vec<StepId> = scenario.scored.steps().into_iter().collect();
    let time = scenario.least_possible(&scenario.scored.steps());
    let mut troubles = Vec::new();
    let leaving = random.below(scenario.machines.len());
    if leaving > 0 {
        let at = random.between(0.0, time);
        troubles.push(Trouble::Leaves {
            at,
            machine: leaving,
        });
        troubles.push(Trouble::Joins {
            at: at + random.between(5.0, 20.0 + time),
            machine: leaving,
        });
    }
    if scenario.scored.builds.len() > 1 {
        let build = random.below(scenario.scored.builds.len());
        if random.one_in(2) {
            let arrived = scenario.scored.builds.get(build).map_or(0.0, |b| b.at);
            troubles.push(Trouble::Cancelled {
                at: arrived + random.between(0.0, time),
                build,
            });
        } else if let Some(&step) = steps.get(random.below(steps.len())) {
            troubles.push(Trouble::Fails { step });
        }
    }
    troubles
}

#[cfg(test)]
mod tests;
