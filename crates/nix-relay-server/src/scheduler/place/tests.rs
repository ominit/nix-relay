use nix_relay_protocol::{DrvPath, Load, Sampled, Usage, WorkerInfo};

use super::*;
use crate::scheduler::tests::{
    drv, evaluating, info, jobs, path, planned, scheduler_with, succeeded, usage,
};

struct Machine {
    name: &'static str,
    cores: usize,
    speed: f64,
}

struct Step {
    name: &'static str,
    work: f64,
    width: usize,
}

const fn step(name: &'static str, work: f64, width: usize) -> Step {
    Step { name, work, width }
}

fn learned(machines: &[Machine], steps: &[Step]) -> History {
    let mut history = History::default();
    for step in steps {
        for machine in machines {
            let cores = step.width.min(machine.cores) as f64;
            let usage = Usage {
                build: Duration::from_secs_f64(step.work / (cores * machine.speed)),
                cpu_user: Some(Duration::from_secs_f64(step.work / machine.speed)),
                ..usage(0, 0)
            };
            history.record(&path(step.name), step.name, machine.name, &usage);
        }
    }
    history
}

const fn pool(slow: f64) -> [Machine; 2] {
    [
        Machine {
            name: "cache",
            cores: 8,
            speed: 1.0,
        },
        Machine {
            name: "slow",
            cores: 8,
            speed: slow,
        },
    ]
}

fn join(s: &mut Scheduler, names: [&str; 2]) {
    for (id, name) in (1..).zip(names) {
        s.add_worker(id, info(name, 8));
    }
}

fn plan(s: &mut Scheduler, build: u64, names: &[&str]) -> Vec<(WorkerId, DrvPath)> {
    let w = evaluating(s, build);
    let derivations = names.iter().map(|name| drv(name, &[])).collect();
    jobs(&s.evaluated(w, build, planned(derivations)))
}

const fn using(cores: u64, memory: u64) -> Option<Load> {
    Some(Load {
        millicores: cores * 1000,
        memory,
    })
}

#[test]
fn a_slow_machine_takes_the_second_longest_step_only_if_that_ends_sooner() {
    let steps = [step("long", 4800.0, 8), step("shorter", 4320.0, 8)];
    let start = |slow| {
        let mut s = scheduler_with(learned(&pool(slow), &steps));
        join(&mut s, ["cache", "slow"]);
        plan(&mut s, 1, &["long", "shorter"])
    };
    assert_eq!(start(0.7), [(1, path("long")), (2, path("shorter"))]);
    assert_eq!(start(0.3), [(1, path("long"))]);
}

#[test]
fn a_step_stops_waiting_for_a_fast_machine_that_takes_longer_than_expected() {
    let steps = [step("long", 800.0, 8), step("next", 800.0, 8)];
    let mut s = scheduler_with(learned(&pool(0.3), &steps));
    join(&mut s, ["cache", "slow"]);
    assert_eq!(plan(&mut s, 1, &["long", "next"]), [(1, path("long"))]);
    s.set_time(Duration::from_secs(90));
    assert_eq!(jobs(&s.loaded(1, None)), []);
    s.set_time(Duration::from_secs(400));
    assert_eq!(jobs(&s.loaded(1, None)), [(2, path("next"))]);
}

#[test]
fn short_steps_use_a_slow_machine_while_a_long_one_waits_for_the_fast_one() {
    let steps = [
        step("long", 800.0, 8),
        step("next", 720.0, 8),
        step("tiny", 1.0, 1),
    ];
    let mut s = scheduler_with(learned(&pool(0.3), &steps));
    join(&mut s, ["cache", "slow"]);
    s.set_time(Duration::from_secs(1));
    let started = plan(&mut s, 1, &["long", "next", "tiny"]);
    assert!(started.contains(&(1, path("long"))));
    assert!(!started.iter().any(|(_, drv)| *drv == path("next")));
    assert!(started.iter().any(|(_, drv)| *drv == path("tiny")));
}

#[test]
fn work_outside_the_pool_sends_steps_elsewhere() {
    let steps = [step("a", 800.0, 8)];
    let start = |outside| {
        let mut s = scheduler_with(learned(&pool(0.8), &steps));
        join(&mut s, ["cache", "slow"]);
        s.loaded(1, outside);
        plan(&mut s, 1, &["a"])
    };
    assert_eq!(start(None), [(1, path("a"))]);
    assert_eq!(start(using(6, 0)), [(2, path("a"))]);
}

#[test]
fn a_machine_that_is_busy_with_other_things_still_takes_one_step() {
    let steps = [step("a", 800.0, 8), step("b", 720.0, 8)];
    let mut s = scheduler_with(learned(&pool(1.0), &steps));
    s.add_worker(1, info("cache", 8));
    s.loaded(1, using(8, u64::MAX));
    assert_eq!(plan(&mut s, 1, &["a", "b"]), [(1, path("a"))]);
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), [(1, path("b"))]);
}

fn hungry(memory: u64) -> Usage {
    Usage {
        sampled: Some(Sampled {
            peak_millicores: 1000,
            peak_memory: Some(memory),
            read: None,
            written: None,
            cpu_wait: None,
            memory_wait: None,
            io_wait: None,
            slowed: None,
            others_percent: None,
        }),
        ..usage(100, 100)
    }
}

#[test]
fn steps_whose_memory_does_not_fit_wait_and_are_not_overtaken() {
    let mut history = History::default();
    for (name, memory) in [("a", 60), ("b", 50), ("c", 30), ("d", 0)] {
        history.record(&path(name), name, "past", &hungry(memory));
    }
    let mut s = scheduler_with(history);
    let machine = WorkerInfo {
        memory: 100,
        ..info("cache", 8)
    };
    s.add_worker(1, machine);
    s.loaded(1, using(0, 5));
    assert_eq!(plan(&mut s, 1, &["a"]), [(1, path("a"))]);
    assert_eq!(plan(&mut s, 2, &["b"]), []);
    assert_eq!(plan(&mut s, 3, &["c"]), []);
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), [(1, path("b")), (1, path("c"))]);
}

#[test]
fn steps_queue_for_a_fast_machine_behind_one_that_already_waits_for_it() {
    let steps = [
        step("first", 960.0, 8),
        step("second", 880.0, 8),
        step("third", 800.0, 8),
    ];
    let start = |slow| {
        let mut s = scheduler_with(learned(&pool(slow), &steps));
        join(&mut s, ["cache", "slow"]);
        plan(&mut s, 1, &["first", "second", "third"])
    };
    assert_eq!(start(0.1), [(1, path("first"))]);
    assert_eq!(start(0.4), [(1, path("first")), (2, path("third"))]);
}

#[test]
fn a_step_never_built_before_goes_where_the_usual_step_fits() {
    let steps = [
        step("a", 800.0, 8),
        step("b", 640.0, 8),
        step("c", 480.0, 8),
    ];
    let machines = [
        Machine {
            name: "small",
            cores: 2,
            speed: 1.3,
        },
        Machine {
            name: "large",
            cores: 8,
            speed: 1.0,
        },
    ];
    let mut s = scheduler_with(learned(&machines, &steps));
    s.add_worker(1, info("small", 2));
    s.add_worker(2, info("large", 8));
    assert_eq!(plan(&mut s, 1, &["new"]), [(2, path("new"))]);
}

#[test]
fn a_step_waits_for_a_fast_machine_that_builds_something_new() {
    let mut s = scheduler_with(learned(&pool(0.1), &[step("long", 8000.0, 8)]));
    s.add_worker(1, info("cache", 8));
    let new = ["new1", "new2", "new3", "new4", "new5"];
    assert_eq!(plan(&mut s, 1, &new).len(), new.len());
    s.add_worker(2, info("slow", 8));
    assert_eq!(plan(&mut s, 2, &["long"]), []);
}

#[test]
fn two_heavy_steps_share_a_machine_if_they_leave_cores_idle_on_average() {
    let start = |width| {
        let steps = [step("a", 800.0, width), step("b", 720.0, width)];
        let mut s = scheduler_with(learned(&pool(1.0), &steps));
        s.add_worker(1, info("cache", 8));
        plan(&mut s, 1, &["a", "b"])
    };
    assert_eq!(start(6), [(1, path("a")), (1, path("b"))]);
    assert_eq!(start(7), [(1, path("a"))]);
}

#[test]
fn a_heavy_step_that_waits_is_not_overtaken_by_smaller_heavy_ones() {
    let steps = [
        step("running", 1000.0, 5),
        step("waiting", 1600.0, 8),
        step("smaller", 500.0, 5),
    ];
    let mut s = scheduler_with(learned(&pool(1.0), &steps));
    s.add_worker(1, info("cache", 8));
    assert_eq!(plan(&mut s, 1, &["running"]), [(1, path("running"))]);
    assert_eq!(plan(&mut s, 2, &["waiting", "smaller"]), []);
}
