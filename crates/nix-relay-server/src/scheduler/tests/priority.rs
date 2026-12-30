use std::collections::VecDeque;

use super::*;

const HEAVY: (u64, u64) = (1000, 8000);

fn evaluate(
    s: &mut Scheduler,
    build: BuildId,
    priority: Priority,
    derivations: Vec<PlannedDerivation>,
) -> Vec<Action> {
    s.submit(build, priority, request());
    let w = s.eval_worker(build).unwrap();
    s.evaluated(w, build, planned(derivations))
}

fn busy_scheduler(runs: &[(&str, u64, u64)]) -> Scheduler {
    let mut s = scheduler_with(history(runs));
    s.add_worker(1, info("cache", 1));
    let endless = needs_kvm(drv("endless", &[]));
    let actions = evaluate(
        &mut s,
        1,
        Priority::OnDemand,
        vec![drv("busy", &[]), endless],
    );
    assert_eq!(jobs(&actions), vec![(1, path("busy"))]);
    s
}

fn next_job(s: &mut Scheduler) -> DrvPath {
    jobs(&s.built(1, &path("busy"), succeeded("busy")))
        .remove(0)
        .1
}

#[test]
fn on_demand_steps_go_before_a_longer_background_chain() {
    let mut s = busy_scheduler(&[("long", 1000, 1000), ("short", 1, 1)]);
    let background = vec![drv("long", &[]), drv("last", &["long"])];
    evaluate(&mut s, 2, Priority::Background, background);
    evaluate(&mut s, 3, Priority::OnDemand, vec![drv("short", &[])]);
    assert_eq!(next_job(&mut s), path("short"));
}

fn with_a_shared_step() -> Scheduler {
    let mut s = busy_scheduler(&[("shared", 5, 5), ("long", 50, 50), ("top", 100, 100)]);
    let background = vec![drv("shared", &[]), drv("long", &[])];
    evaluate(&mut s, 2, Priority::Background, background);
    let on_demand = vec![drv("shared", &[]), drv("top", &["shared"])];
    evaluate(&mut s, 3, Priority::OnDemand, on_demand);
    s
}

#[test]
fn a_shared_step_rises_with_an_on_demand_build() {
    let mut s = with_a_shared_step();
    assert_eq!(next_job(&mut s), path("shared"));
}

#[test]
fn a_shared_step_falls_when_the_on_demand_build_leaves() {
    let mut s = with_a_shared_step();
    s.client_gone(3);
    assert_eq!(next_job(&mut s), path("long"));
}

#[test]
fn a_shared_step_falls_when_the_on_demand_build_fails() {
    let mut s = with_a_shared_step();
    let derivations = vec![
        drv("busy", &[]),
        drv("shared", &[]),
        drv("top", &["shared"]),
    ];
    s.client_gone(3);
    evaluate(&mut s, 4, Priority::OnDemand, derivations);
    let error = "exit 1".to_owned();
    let actions = s.built(1, &path("busy"), BuildResult::Failed { error });
    assert!(finished(&actions, 4).is_some());
    assert_eq!(jobs(&actions), vec![(1, path("long"))]);
}

#[test]
fn a_step_rises_when_only_a_later_step_is_shared() {
    let mut s = busy_scheduler(&[("input", 5, 5), ("shared", 5, 5), ("long", 50, 50)]);
    let background = vec![
        drv("input", &[]),
        drv("shared", &["input"]),
        drv("long", &[]),
    ];
    evaluate(&mut s, 2, Priority::Background, background);
    evaluate(&mut s, 3, Priority::OnDemand, vec![drv("shared", &[])]);
    assert_eq!(next_job(&mut s), path("input"));
}

fn lights(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|index| format!("{prefix}{index}")).collect()
}

fn scheduler_knowing_lights(lights: &[String]) -> Scheduler {
    let mut runs: Vec<(&str, u64, u64)> =
        lights.iter().map(|name| (name.as_str(), 10, 10)).collect();
    runs.extend(["heavy1", "heavy2"].map(|name| (name, HEAVY.0, HEAVY.1)));
    scheduler_with(history(&runs))
}

fn steps(names: &[String]) -> Vec<PlannedDerivation> {
    names.iter().map(|name| drv(name, &[])).collect()
}

#[test]
fn a_waiting_background_step_does_not_hold_a_machine_from_on_demand_ones() {
    let first = lights("first", 8);
    let second = lights("second", 8);
    let mut s = scheduler_knowing_lights(&[first.clone(), second.clone()].concat());
    s.add_worker(1, info("cache", 8));
    evaluate(&mut s, 1, Priority::OnDemand, steps(&first));
    evaluate(&mut s, 2, Priority::Background, vec![drv("heavy1", &[])]);
    evaluate(&mut s, 3, Priority::OnDemand, steps(&second));
    for name in &first {
        let started = jobs(&s.built(1, &path(name), succeeded(name)));
        assert_eq!(started.len(), 1);
        assert_ne!(started[0].1, path("heavy1"));
    }
}

#[test]
fn light_steps_cannot_hold_up_any_waiting_heavy_one() {
    for priority in [Priority::OnDemand, Priority::Background] {
        let first = lights("first", 16);
        let behind = lights("behind", 200);
        let mut s = scheduler_knowing_lights(&[first.clone(), behind.clone()].concat());
        s.add_worker(1, info("cache", 8));
        s.add_worker(2, info("other", 8));
        let started = evaluate(&mut s, 1, Priority::OnDemand, steps(&first));
        let mut running = VecDeque::from(jobs(&started));
        assert_eq!(running.len(), 16);
        let heavies = vec![drv("heavy1", &[]), drv("heavy2", &[])];
        evaluate(&mut s, 2, Priority::OnDemand, heavies);
        evaluate(&mut s, 3, priority, steps(&behind));

        let mut waiting = 2;
        for _ in 0..16 {
            let (worker, drv) = running.pop_front().unwrap();
            for (worker, drv) in jobs(&s.built(worker, &drv, succeeded("x"))) {
                waiting -= usize::from(drv.contains("heavy"));
                running.push_back((worker, drv));
            }
        }
        assert_eq!(waiting, 0);
        assert!(running.len() > 2);
    }
}

#[test]
fn a_heavy_step_is_not_held_up_while_a_more_urgent_one_waits_elsewhere() {
    let first = lights("first", 16);
    let behind = lights("behind", 50);
    let mut s = scheduler_knowing_lights(&[first.clone(), behind.clone()].concat());
    let mut with_kvm = info("cache", 8);
    with_kvm.features.push("kvm".to_owned());
    s.add_worker(1, with_kvm);
    s.add_worker(2, info("other", 8));
    let started = evaluate(&mut s, 1, Priority::OnDemand, steps(&first));
    let mut running = VecDeque::from(jobs(&started));
    let heavies = vec![needs_kvm(drv("heavy1", &[])), drv("heavy2", &[])];
    evaluate(&mut s, 2, Priority::OnDemand, heavies);
    evaluate(&mut s, 3, Priority::OnDemand, steps(&behind));
    running.retain(|&(worker, _)| worker == 2);
    for _ in 0..8 {
        let (worker, drv) = running.pop_front().unwrap();
        running.extend(jobs(&s.built(worker, &drv, succeeded("x"))));
    }
    assert!(running.contains(&(2, path("heavy2"))));
}

fn wide_info(name: &str) -> WorkerInfo {
    WorkerInfo {
        cores: 8,
        ..info(name, 32)
    }
}

#[test]
fn background_cpu_does_not_keep_on_demand_steps_waiting() {
    let background = lights("background", 20);
    let mut s = scheduler_knowing_lights(&[background.clone(), lights("light", 1)].concat());
    s.add_worker(1, wide_info("cache"));
    let mut derivations = steps(&background);
    derivations.push(drv("heavy1", &[]));
    let started = evaluate(&mut s, 1, Priority::Background, derivations);
    assert_eq!(jobs(&started).len(), 5);
    let on_demand = vec![drv("heavy2", &[]), drv("light0", &[])];
    let started = evaluate(&mut s, 2, Priority::OnDemand, on_demand);
    assert_eq!(jobs(&started), ["heavy2", "light0"].map(|n| (1, path(n))));
}

#[test]
fn on_demand_cpu_keeps_background_steps_waiting() {
    let mut s = scheduler_knowing_lights(&[]);
    s.add_worker(1, wide_info("cache"));
    evaluate(&mut s, 1, Priority::OnDemand, vec![drv("heavy1", &[])]);
    let started = evaluate(&mut s, 2, Priority::Background, vec![drv("heavy2", &[])]);
    assert!(jobs(&started).is_empty());
}

#[test]
fn a_step_only_background_builds_still_want_does_not_keep_on_demand_ones_waiting() {
    let mut s = scheduler_knowing_lights(&[]);
    s.add_worker(1, wide_info("cache"));
    evaluate(&mut s, 1, Priority::OnDemand, vec![drv("heavy1", &[])]);
    evaluate(&mut s, 2, Priority::Background, vec![drv("heavy1", &[])]);
    s.client_gone(1);
    let started = evaluate(&mut s, 3, Priority::OnDemand, vec![drv("heavy2", &[])]);
    assert_eq!(jobs(&started), [(1, path("heavy2"))]);
}

#[test]
fn a_cancelled_background_step_does_not_keep_on_demand_ones_waiting() {
    let mut s = scheduler_knowing_lights(&[]);
    s.add_worker(1, wide_info("cache"));
    evaluate(&mut s, 1, Priority::Background, vec![drv("heavy1", &[])]);
    s.client_gone(1);
    let started = evaluate(&mut s, 2, Priority::OnDemand, vec![drv("heavy2", &[])]);
    assert_eq!(jobs(&started), [(1, path("heavy2"))]);
}

#[test]
fn a_running_background_step_that_turns_on_demand_keeps_others_waiting() {
    let mut s = scheduler_knowing_lights(&[]);
    s.add_worker(1, wide_info("cache"));
    evaluate(&mut s, 1, Priority::Background, vec![drv("heavy1", &[])]);
    evaluate(&mut s, 2, Priority::OnDemand, vec![drv("heavy1", &[])]);
    let started = evaluate(&mut s, 3, Priority::OnDemand, vec![drv("heavy2", &[])]);
    assert!(jobs(&started).is_empty());
}

#[test]
fn on_demand_steps_avoid_machines_that_background_work_keeps_busy() {
    let mut s = scheduler_knowing_lights(&lights("light", 1));
    s.add_worker(1, wide_info("cache"));
    s.add_worker(2, wide_info("other"));
    let started = jobs(&evaluate(
        &mut s,
        1,
        Priority::Background,
        vec![drv("heavy1", &[])],
    ));
    let on_demand = vec![drv("light0", &[])];
    let light = jobs(&evaluate(&mut s, 2, Priority::OnDemand, on_demand));
    assert_ne!(light[0].0, started[0].0);
}
