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

fn needs_kvm(derivation: PlannedDerivation) -> PlannedDerivation {
    PlannedDerivation {
        features: vec!["kvm".to_owned()],
        ..derivation
    }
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
fn background_steps_leave_a_machine_for_every_waiting_on_demand_one() {
    let first = lights("first", 16);
    let background = lights("background", 200);
    let mut s = scheduler_knowing_lights(&[first.clone(), background.clone()].concat());
    s.add_worker(1, info("cache", 8));
    s.add_worker(2, info("other", 8));
    let mut running = VecDeque::from(jobs(&evaluate(
        &mut s,
        1,
        Priority::OnDemand,
        steps(&first),
    )));
    assert_eq!(running.len(), 16);
    let heavies = vec![drv("heavy1", &[]), drv("heavy2", &[])];
    evaluate(&mut s, 2, Priority::OnDemand, heavies);
    evaluate(&mut s, 3, Priority::Background, steps(&background));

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

#[test]
fn a_background_step_claims_no_machine_while_an_on_demand_one_waits() {
    let first = lights("first", 16);
    let background = lights("background", 50);
    let mut s = scheduler_knowing_lights(&[first.clone(), background.clone()].concat());
    let mut with_kvm = info("cache", 8);
    with_kvm.features.push("kvm".to_owned());
    s.add_worker(1, with_kvm);
    s.add_worker(2, info("other", 8));
    let started = jobs(&evaluate(&mut s, 1, Priority::OnDemand, steps(&first)));
    let on_demand = vec![needs_kvm(drv("heavy1", &[]))];
    evaluate(&mut s, 2, Priority::OnDemand, on_demand);
    let mut derivations = steps(&background);
    derivations.push(drv("heavy2", &[]));
    evaluate(&mut s, 3, Priority::Background, derivations);
    for (worker, drv) in started.iter().filter(|(worker, _)| *worker == 2) {
        let started = jobs(&s.built(*worker, drv, succeeded("x")));
        assert_eq!(started.len(), 1);
    }
}
