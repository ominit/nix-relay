use super::*;
use crate::generate::generate;

#[test]
fn a_smaller_scenario_keeps_most_of_the_problem() {
    let tries = 100;
    let scenario = generate(58, false);
    let lost = |scenario: &_| {
        judge(scenario, tries)
            .unwrap()
            .lost(Fault::Algorithm)
            .unwrap()
    };
    let smaller = shrink(&scenario, Fault::Algorithm, tries);
    assert!(smaller.scored.steps().len() < scenario.scored.steps().len());
    assert!(lost(&smaller) >= lost(&scenario) * KEPT);
}
