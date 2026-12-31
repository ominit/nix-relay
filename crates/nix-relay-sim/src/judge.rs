use crate::{
    engine::{Engine, Outcome, Stuck},
    scenario::Scenario,
    scheduler::Real,
    search::search,
};

pub struct Verdict {
    pub learned: Outcome,
    pub knowing: Outcome,
    pub best: Option<Outcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Estimates,
    Algorithm,
}

impl Verdict {
    pub fn main_fault(&self) -> Fault {
        let algorithm = self.lost(Fault::Algorithm);
        if algorithm.is_some_and(|lost| self.lost(Fault::Estimates) <= Some(lost)) {
            Fault::Algorithm
        } else {
            Fault::Estimates
        }
    }

    pub fn lost(&self, fault: Fault) -> Option<f64> {
        let (took, possible) = match fault {
            Fault::Estimates => (&self.learned, &self.knowing),
            Fault::Algorithm => (&self.knowing, self.best.as_ref()?),
        };
        (possible.cost > 0.0).then_some(took.cost / possible.cost - 1.0)
    }
}

pub fn judge(scenario: &Scenario, tries: usize) -> Result<Verdict, Stuck> {
    let learned = learned(scenario)?;
    let knowing = knowing(scenario)?;
    let best = (tries > 0)
        .then(|| search(scenario, &[&knowing, &learned], tries, 0))
        .flatten();
    Ok(Verdict {
        learned,
        knowing,
        best,
    })
}

pub fn learned(scenario: &Scenario) -> Result<Outcome, Stuck> {
    let mut pool = Real::learning(scenario);
    let mut engine = Engine::new(scenario);
    engine.run(&mut pool, &scenario.warm_up)?;
    pool.rest();
    let outcome = engine.run(&mut pool, &scenario.scored)?;
    answered(&pool, outcome)
}

pub fn knowing(scenario: &Scenario) -> Result<Outcome, Stuck> {
    let mut pool = Real::knowing(scenario);
    let outcome = Engine::new(scenario).run(&mut pool, &scenario.scored)?;
    answered(&pool, outcome)
}

fn answered(pool: &Real, outcome: Outcome) -> Result<Outcome, Stuck> {
    if pool.has_finished_all() {
        Ok(outcome)
    } else {
        Err(Stuck {
            at: crate::machine::whole(outcome.finished),
            waiting: 0,
        })
    }
}

#[cfg(test)]
mod tests;
