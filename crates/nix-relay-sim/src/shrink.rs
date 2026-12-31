use std::collections::BTreeSet;

use crate::{
    judge::{Fault, judge},
    scenario::{MachineId, Period, Scenario, StepId},
};

const KEPT: f64 = 0.7;

pub fn shrink(scenario: &Scenario, fault: Fault, tries: usize) -> Scenario {
    let lost = |scenario: &Scenario| {
        let verdict = judge(scenario, tries).ok()?;
        verdict.lost(fault)
    };
    let Some(target) = lost(scenario).map(|lost| lost * KEPT) else {
        return scenario.clone();
    };
    let mut smallest = scenario.clone();
    let mut keep = |smaller: Scenario, smallest: &mut Scenario| {
        let kept =
            !smaller.scored.steps().is_empty() && lost(&smaller).is_some_and(|lost| lost >= target);
        if kept {
            *smallest = smaller;
        }
        kept
    };
    loop {
        let mut changed = false;
        for build in (0..smallest.scored.builds.len()).rev() {
            let mut smaller = smallest.clone();
            remove_build(&mut smaller.scored, build);
            changed |= keep(smaller, &mut smallest);
        }
        if fault == Fault::Algorithm && !smallest.warm_up.builds.is_empty() {
            let mut smaller = smallest.clone();
            smaller.warm_up = Period::default();
            changed |= keep(smaller, &mut smallest);
        }
        for machine in (0..smallest.machines.len()).rev() {
            if machine < smallest.machines.len() && smallest.machines.len() > 1 {
                let mut smaller = smallest.clone();
                remove_machine(&mut smaller, machine);
                changed |= keep(smaller, &mut smallest);
            }
        }
        if smallest.scored.builds.iter().any(|build| build.at > 0.0) {
            let mut smaller = smallest.clone();
            for build in &mut smaller.scored.builds {
                build.at = 0.0;
            }
            changed |= keep(smaller, &mut smallest);
        }
        if !smallest.scored.outside.is_empty() {
            let mut smaller = smallest.clone();
            smaller.scored.outside.clear();
            changed |= keep(smaller, &mut smallest);
        }
        let mut size = smallest.scored.steps().len().div_ceil(2);
        while size > 0 {
            let steps: Vec<StepId> = smallest.scored.steps().into_iter().collect();
            for some in steps.chunks(size) {
                let mut smaller = smallest.clone();
                remove_steps(&mut smaller, &some.iter().copied().collect());
                changed |= keep(smaller, &mut smallest);
            }
            size /= 2;
        }
        changed |= keep_simpler(&mut smallest, &mut keep);
        if !changed {
            return smallest;
        }
    }
}

fn keep_simpler(
    smallest: &mut Scenario,
    keep: &mut impl FnMut(Scenario, &mut Scenario) -> bool,
) -> bool {
    let mut changed = false;
    for id in smallest.scored.steps() {
        let count = smallest.steps.get(id).map_or(0, |step| step.inputs.len());
        for input in (0..count).rev() {
            let mut smaller = smallest.clone();
            if let Some(step) = smaller.steps.get_mut(id) {
                step.inputs.remove(input);
            }
            changed |= keep(smaller, smallest);
        }
    }
    if smallest.machines.iter().any(|m| m.speed_when_full < 1.0) {
        let mut smaller = smallest.clone();
        for machine in &mut smaller.machines {
            machine.speed_when_full = 1.0;
        }
        changed |= keep(smaller, smallest);
    }
    if smallest.steps.iter().any(|step| step.memory > 0.0) {
        let mut smaller = smallest.clone();
        for step in &mut smaller.steps {
            step.memory = 0.0;
        }
        changed |= keep(smaller, smallest);
    }
    if smallest.steps.iter().any(|step| step.download > 0.0) {
        let mut smaller = smallest.clone();
        for step in &mut smaller.steps {
            step.download = 0.0;
            step.output = 0.0;
        }
        changed |= keep(smaller, smallest);
    }
    changed
}

fn remove_build(period: &mut Period, build: usize) {
    if build < period.builds.len() {
        period.builds.remove(build);
    }
}

fn remove_machine(scenario: &mut Scenario, machine: MachineId) {
    scenario.machines.remove(machine);
    for period in [&mut scenario.warm_up, &mut scenario.scored] {
        period.outside.retain(|outside| outside.machine != machine);
        for outside in &mut period.outside {
            if outside.machine > machine {
                outside.machine -= 1;
            }
        }
    }
}

fn remove_steps(scenario: &mut Scenario, steps: &BTreeSet<StepId>) {
    for build in &mut scenario.scored.builds {
        build.steps.retain(|step| !steps.contains(step));
    }
    scenario
        .scored
        .builds
        .retain(|build| !build.steps.is_empty());
    for step in &mut scenario.steps {
        step.inputs.retain(|input| !steps.contains(input));
    }
}

#[cfg(test)]
mod tests;
