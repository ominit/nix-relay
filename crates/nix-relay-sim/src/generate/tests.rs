use super::*;

#[test]
fn a_seed_always_gives_the_same_scenario() {
    for seed in 0..50 {
        let text = format!("{:?}", generate(seed, true));
        assert_eq!(text, format!("{:?}", generate(seed, true)));
        assert_ne!(text, format!("{:?}", generate(seed + 1, true)));
    }
}

#[test]
fn trouble_only_adds_trouble() {
    for seed in 0..50 {
        let mut scenario = generate(seed, true);
        scenario.scored.troubles.clear();
        let without = generate(seed, false);
        assert_eq!(format!("{scenario:?}"), format!("{without:?}"));
    }
}

#[test]
fn builds_contain_everything_their_steps_need() {
    for seed in 0..300 {
        let scenario = generate(seed, false);
        for period in [&scenario.warm_up, &scenario.scored] {
            for build in &period.builds {
                assert!(!build.steps.is_empty());
                for &id in &build.steps {
                    let step = &scenario.steps[id];
                    assert_eq!(step.id, id);
                    for input in &step.inputs {
                        assert!(*input < id && build.steps.contains(input));
                    }
                }
            }
        }
        assert!(
            scenario
                .warm_up
                .steps()
                .is_disjoint(&scenario.scored.steps())
        );
    }
}
