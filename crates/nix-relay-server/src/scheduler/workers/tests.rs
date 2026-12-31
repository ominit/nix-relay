use std::collections::VecDeque;

use super::*;
use crate::scheduler::tests::{
    drv, evaluating, history, info, jobs, needs_kvm, path, planned, scheduler, scheduler_with,
    succeeded, usage,
};

fn sized(name: &str, jobs: usize, cores: usize) -> WorkerInfo {
    WorkerInfo {
        cores,
        ..info(name, jobs)
    }
}

fn plan(s: &mut Scheduler, build: u64, names: &[&str]) -> Vec<(WorkerId, DrvPath)> {
    let w = evaluating(s, build);
    let derivations = names.iter().map(|name| drv(name, &[])).collect();
    jobs(&s.evaluated(w, build, planned(derivations)))
}

#[test]
fn light_builds_run_next_to_a_heavy_one() {
    let mut s = scheduler_with(history(&[
        ("heavy1", 100, 700),
        ("heavy2", 100, 700),
        ("light1", 10, 5),
        ("light2", 10, 5),
    ]));
    s.add_worker(1, sized("cache", 8, 8));
    let started = plan(&mut s, 1, &["heavy1", "heavy2", "light1", "light2"]);
    assert_eq!(
        started,
        ["heavy1", "light1", "light2"].map(|name| (1, path(name)))
    );
}

#[test]
fn light_builds_cannot_hold_up_a_heavy_one_forever() {
    for machines in [1, 2] {
        let lights: Vec<String> = (0..100).map(|index| format!("light{index}")).collect();
        let mut runs: Vec<(&str, u64, u64)> =
            lights.iter().map(|name| (name.as_str(), 10, 10)).collect();
        runs.push(("heavy", 1000, 8000));
        let mut s = scheduler_with(history(&runs));
        s.add_worker(1, sized("cache", 8, 8));
        if machines == 2 {
            s.add_worker(2, sized("other", 8, 8));
        }
        let names: Vec<&str> = lights.iter().map(String::as_str).collect();
        let mut running = VecDeque::from(plan(&mut s, 1, &names));
        assert_eq!(plan(&mut s, 2, &["heavy"]), []);

        let mut finished = 0;
        while !running.iter().any(|(_, drv)| *drv == path("heavy")) {
            let (worker, drv) = running.pop_front().unwrap();
            running.extend(jobs(&s.built(worker, &drv, succeeded("x"))));
            finished += 1;
        }
        assert!(finished <= 8 * machines, "{finished} builds went ahead");
        assert!(running.len() > 1);
    }
}

#[test]
fn light_builds_run_beside_one_that_fills_the_machine_but_heavy_ones_do_not() {
    let mut s = scheduler_with(history(&[
        ("huge", 100, 6400),
        ("heavy", 50, 250),
        ("light", 10, 1),
    ]));
    s.add_worker(1, sized("cache", 8, 8));
    let started = plan(&mut s, 1, &["huge", "heavy", "light"]);
    assert_eq!(started, ["huge", "light"].map(|name| (1, path(name))));
}

#[test]
fn a_new_step_runs_beside_one_that_fills_a_machine_with_two_jobs() {
    let mut s = scheduler_with(history(&[("huge", 100, 6400)]));
    s.add_worker(1, sized("cache", 2, 8));
    assert_eq!(plan(&mut s, 1, &["huge"]).len(), 1);
    assert_eq!(plan(&mut s, 2, &["new"]), [(1, path("new"))]);
}

#[test]
fn a_waiting_light_step_is_not_overtaken_by_smaller_ones() {
    let tiny: Vec<String> = (0..50).map(|index| format!("tiny{index}")).collect();
    let mut runs: Vec<(&str, u64, u64)> = tiny.iter().map(|name| (name.as_str(), 10, 10)).collect();
    runs.extend([("huge", 7200, 57600), ("middle", 3600, 10800)]);
    let mut s = scheduler_with(history(&runs));
    s.add_worker(1, sized("cache", 8, 8));
    plan(&mut s, 1, &["huge"]);
    let names: Vec<&str> = tiny.iter().map(String::as_str).collect();
    let running = plan(&mut s, 2, &names);
    assert_eq!(running.len(), 4);
    assert!(plan(&mut s, 3, &["middle"]).is_empty());
    let mut next = Vec::new();
    for (worker, drv) in running {
        next.extend(jobs(&s.built(worker, &drv, succeeded("x"))));
        if !next.is_empty() {
            break;
        }
    }
    assert_eq!(next, [(1, path("middle"))]);
}

#[test]
fn a_machine_is_full_at_one_and_a_half_times_its_cores() {
    let lights: Vec<String> = (0..30).map(|index| format!("light{index}")).collect();
    let mut runs: Vec<(&str, u64, u64)> =
        lights.iter().map(|name| (name.as_str(), 10, 10)).collect();
    runs.push(("heavy", 1000, 8000));
    let mut s = scheduler_with(history(&runs));
    s.add_worker(1, sized("cache", 40, 8));
    let names: Vec<&str> = runs.iter().map(|&(name, ..)| name).collect();
    assert_eq!(plan(&mut s, 1, &names).len(), 5);
}

#[test]
fn a_heavy_build_starts_where_a_slot_frees_first() {
    let lights: Vec<String> = (0..100).map(|index| format!("light{index}")).collect();
    let mut runs: Vec<(&str, u64, u64)> =
        lights.iter().map(|name| (name.as_str(), 10, 10)).collect();
    runs.extend([
        ("heavy", 1000, 8000),
        ("tiny1", 1000, 1),
        ("tiny2", 1000, 1),
    ]);
    let mut s = scheduler_with(history(&runs));
    let mut slots_full = sized("cache", 2, 8);
    slots_full.features.push("kvm".to_owned());
    s.add_worker(1, slots_full);
    s.add_worker(2, sized("other", 8, 8));
    let tiny = ["tiny1", "tiny2"].map(|name| needs_kvm(drv(name, &[])));
    let w = evaluating(&mut s, 1);
    let started = jobs(&s.evaluated(w, 1, planned(tiny.to_vec())));
    assert_eq!(started.len(), 2);

    let names: Vec<&str> = lights.iter().map(String::as_str).collect();
    let mut running = VecDeque::from(plan(&mut s, 2, &names));
    assert!(plan(&mut s, 3, &["heavy"]).is_empty());
    for _ in 0..8 {
        let (worker, drv) = running.pop_front().unwrap();
        running.extend(jobs(&s.built(worker, &drv, succeeded("x"))));
    }
    assert!(running.contains(&(2, path("heavy"))));
}

#[test]
fn a_busy_fast_machine_loses_to_an_idle_slower_one() {
    let mut history = history(&[("wide", 100, 800), ("half", 100, 400)]);
    for name in ["x", "y", "z"] {
        history.record(&path(name), name, "fast", &usage(10, 10));
        history.record(&path(name), name, "cache", &usage(13, 13));
    }
    let mut s = scheduler_with(history);
    s.add_worker(1, sized("cache", 8, 8));
    let mut fast = sized("fast", 8, 8);
    fast.features.push("kvm".to_owned());
    s.add_worker(2, fast);
    let w = evaluating(&mut s, 1);
    let half = needs_kvm(drv("half", &[]));
    let started = jobs(&s.evaluated(w, 1, planned(vec![half])));
    assert_eq!(started, [(2, path("half"))]);
    assert_eq!(plan(&mut s, 2, &["wide"]), [(1, path("wide"))]);
}

#[test]
fn an_absurd_core_count_is_survivable() {
    let mut s = scheduler_with(history(&[("a", 1, 1000), ("b", 1, 1000)]));
    s.add_worker(1, sized("cache", usize::MAX, usize::MAX));
    assert_eq!(plan(&mut s, 1, &["a", "b", "c", "d"]).len(), 4);
    s.add_worker(2, sized("none", 0, 0));
}

#[test]
fn builds_with_unknown_cpu_use_fill_every_slot() {
    let mut s = scheduler();
    s.add_worker(1, sized("cache", 6, 2));
    assert_eq!(plan(&mut s, 1, &["a", "b", "c", "d", "e", "f"]).len(), 6);
}

#[test]
fn builds_go_where_they_finish_first() {
    let mut history = history(&[("wide", 100, 1600), ("narrow", 10, 10)]);
    for name in ["x", "y", "z"] {
        history.record(&path(name), name, "small", &usage(10, 10));
        history.record(&path(name), name, "cache", &usage(20, 20));
    }
    let mut s = scheduler_with(history);
    s.add_worker(1, sized("cache", 16, 16));
    s.add_worker(2, sized("small", 4, 4));
    let started = plan(&mut s, 1, &["wide"]);
    assert_eq!(started, [(1, path("wide"))]);
    s.built(1, &path("wide"), succeeded("wide"));
    assert_eq!(plan(&mut s, 2, &["narrow"]), [(2, path("narrow"))]);
}
