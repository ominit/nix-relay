use super::*;
use crate::{generate::generate, judge};

#[test]
fn the_scheduler_builds_each_step_once_and_after_its_inputs() {
    for seed in 0..20 {
        let scenario = generate(seed, false);
        let outcome = judge::learned(&scenario).unwrap();
        let mut spans = outcome.spans;
        spans.sort_by_key(|span| span.step);
        let steps: Vec<StepId> = spans.iter().map(|span| span.step).collect();
        let wanted: Vec<StepId> = scenario.scored.steps().into_iter().collect();
        assert_eq!(steps, wanted, "seed {seed}");
        for span in &spans {
            for input in &scenario.steps[span.step].inputs {
                let input = &spans[steps.binary_search(input).unwrap()];
                assert!(input.to <= span.from, "seed {seed}");
            }
        }
    }
}

#[test]
fn the_scheduler_finishes_every_build_when_there_is_trouble() {
    let mut ends = Vec::new();
    for seed in 0..15 {
        let scenario = generate(seed, true);
        for outcome in [judge::learned(&scenario), judge::knowing(&scenario)] {
            let outcome = outcome.unwrap_or_else(|stuck| panic!("seed {seed} {stuck}"));
            ends.extend(outcome.spans.iter().map(|span| span.end));
        }
    }
    for end in [End::Built, End::Failed, End::Stopped, End::Lost] {
        assert!(ends.contains(&end), "{end:?}");
    }
}
