use std::collections::VecDeque;

use super::*;
use crate::scheduler::tests::{
    drv, evaluating, history, info, jobs, path, planned, scheduler, scheduler_with, succeeded,
    usage,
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
fn a_build_that_wants_more_cores_than_there_are_runs_on_an_idle_machine() {
    let mut s = scheduler_with(history(&[("huge", 100, 6400), ("light", 10, 10)]));
    s.add_worker(1, sized("cache", 4, 4));
    assert_eq!(plan(&mut s, 1, &["huge", "light"]), [(1, path("huge"))]);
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
        history.record(&path(name), "small", &usage(10, 10));
        history.record(&path(name), "cache", &usage(20, 20));
    }
    let mut s = scheduler_with(history);
    s.add_worker(1, sized("cache", 16, 16));
    s.add_worker(2, sized("small", 4, 4));
    let started = plan(&mut s, 1, &["wide"]);
    assert_eq!(started, [(1, path("wide"))]);
    s.built(1, &path("wide"), succeeded("wide"));
    assert_eq!(plan(&mut s, 2, &["narrow"]), [(2, path("narrow"))]);
}
