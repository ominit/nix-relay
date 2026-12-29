use std::collections::BTreeMap;

use crate::scheduler::tests::{
    built_at, drv, dynamic, evaluating, floating, history, info, jobs, path, planned,
    scheduler_with, succeeded,
};

#[test]
fn the_slowest_chain_goes_first_even_when_it_has_fewer_steps() {
    let mut s = scheduler_with(history(&[
        ("a", 10, 10),
        ("b", 10, 10),
        ("c", 10, 10),
        ("slow", 100, 100),
    ]));
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![
        drv("a", &[]),
        drv("b", &["a"]),
        drv("c", &["b"]),
        drv("slow", &[]),
    ];
    let actions = s.evaluated(w, 1, planned(derivations));
    assert_eq!(jobs(&actions), vec![(1, path("slow"))]);
}

#[test]
fn a_ready_step_moves_ahead_when_another_build_adds_a_chain_behind_it() {
    let mut s = scheduler_with(history(&[
        ("a", 50, 50),
        ("b", 40, 40),
        ("c", 30, 30),
        ("slow", 100, 100),
    ]));
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![drv("a", &[]), drv("b", &[]), drv("c", &[])];
    let actions = s.evaluated(w, 1, planned(derivations));
    assert_eq!(jobs(&actions), vec![(1, path("a"))]);

    let w = evaluating(&mut s, 2);
    s.evaluated(w, 2, planned(vec![drv("c", &[]), drv("slow", &["c"])]));
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), vec![(1, path("c"))]);
}

#[test]
fn every_chain_is_the_longest_one_when_builds_overlap() {
    let mut random = 1_u64;
    let mut next = |below: u64| {
        random = random.wrapping_mul(6_364_136_223_846_793_005) + 1;
        (random >> 33) % below
    };
    let names: Vec<String> = (0..300).map(|_| format!("n{}", next(1 << 30))).collect();
    let runs: Vec<(&str, u64, u64)> = names
        .iter()
        .map(|name| (name.as_str(), 1 + next(1000), 1))
        .collect();
    let mut inputs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for index in 1..names.len() {
        let chosen = (0..4).map(|_| {
            let input = usize::try_from(next(index as u64)).unwrap();
            names[input].as_str()
        });
        inputs.insert(&names[index], chosen.collect());
    }

    let mut s = scheduler_with(history(&runs));
    s.add_worker(1, info("cache", 1));
    let plan = |names: &[String]| {
        let derivations = names.iter().map(|name| {
            let inputs = inputs.get(name.as_str()).cloned().unwrap_or_default();
            drv(name, &inputs)
        });
        planned(derivations.collect())
    };
    for (build, count) in [(1, 150), (2, 300)] {
        let w = evaluating(&mut s, build);
        s.evaluated(w, build, plan(&names[..count]));
    }

    let mut expected: BTreeMap<&str, u64> = BTreeMap::new();
    for &(name, time, _) in runs.iter().rev() {
        let chain = expected.get(name).copied().unwrap_or_default() + time;
        expected.insert(name, chain);
        for &input in inputs.get(name).into_iter().flatten() {
            let behind = expected.entry(input).or_default();
            *behind = chain.max(*behind);
        }
    }
    for (name, chain) in expected {
        assert_eq!(s.nodes[&path(name)].chain.as_secs(), chain, "{name}");
    }
}

#[test]
fn a_planned_step_inherits_from_one_that_already_waits_for_it() {
    let mut s = scheduler_with(history(&[
        ("top", 1000, 1000),
        ("maker", 1000, 1000),
        ("busy", 500, 500),
        ("long", 100, 100),
        ("made", 1, 1),
    ]));
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![
        dynamic("top", "maker"),
        floating("maker", &[]),
        drv("busy", &[]),
    ];
    s.evaluated(w, 1, planned(derivations));
    let actions = s.built(1, &path("maker"), built_at(&path("made")));
    assert_eq!(jobs(&actions), vec![(1, path("busy"))]);

    let w = evaluating(&mut s, 2);
    s.evaluated(w, 2, planned(vec![floating("made", &[]), drv("long", &[])]));
    let actions = s.built(1, &path("busy"), succeeded("busy"));
    assert_eq!(jobs(&actions), vec![(1, path("made"))]);
}
