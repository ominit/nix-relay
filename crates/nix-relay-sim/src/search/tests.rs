use super::*;
use crate::{
    generate::generate,
    judge::knowing,
    scenario::{Build, Machine, Period, Shape, Stage, Step},
};
use nix_relay_protocol::Priority;

fn scenario(speeds: &[f64], steps: &[(f64, usize, &[StepId])]) -> Scenario {
    let machines = speeds.iter().enumerate().map(|(index, &speed)| Machine {
        name: format!("m{index}"),
        cores: 4,
        speed,
        speed_when_full: 1.0,
        memory: 8.0,
        bandwidth: 100.0,
    });
    let steps = steps.iter().enumerate();
    let steps: Vec<Step> = steps
        .map(|(id, &(work, width, inputs))| Step {
            id,
            name: format!("s{id}"),
            inputs: inputs.to_vec(),
            stages: vec![Stage { work, width }],
            memory: 0.0,
            download: 0.0,
            output: 0.0,
        })
        .collect();
    Scenario {
        shape: Shape::Tangle,
        machines: machines.collect(),
        warm_up: Period::default(),
        scored: Period {
            builds: vec![Build {
                at: 0.0,
                priority: Priority::Background,
                steps: (0..steps.len()).collect(),
            }],
            ..Period::default()
        },
        steps,
    }
}

fn best(scenario: &Scenario) -> f64 {
    search(scenario, &[], 2000, 0).unwrap().finished
}

#[test]
fn finds_the_best_schedule_of_small_builds() {
    let packing = scenario(
        &[1.0, 1.0],
        &[
            (28.0, 4, &[]),
            (24.0, 4, &[]),
            (20.0, 4, &[]),
            (16.0, 4, &[]),
            (12.0, 4, &[]),
        ],
    );
    assert!((best(&packing) - 13.0).abs() < 0.01);
    let unequal = scenario(&[1.0, 0.5], &[(40.0, 4, &[]), (40.0, 4, &[])]);
    assert!((best(&unequal) - 20.0).abs() < 0.01);
    let chain = scenario(
        &[1.0, 0.5],
        &[(8.0, 1, &[]), (8.0, 1, &[0]), (40.0, 4, &[1])],
    );
    assert!((best(&chain) - 26.0).abs() < 0.01);
}

#[test]
fn never_beats_what_is_possible_and_never_loses_to_where_it_started() {
    for seed in 0..15 {
        let mut scenario = generate(seed, false);
        for build in &mut scenario.scored.builds {
            build.priority = Priority::Background;
        }
        let start = knowing(&scenario).unwrap();
        let found = search(&scenario, &[&start], 40, seed).unwrap();
        let least = scenario.least_possible(&scenario.scored.steps());
        assert!(found.finished >= least * 0.999, "seed {seed}");
        assert!(found.cost <= start.cost, "seed {seed}");
    }
}
