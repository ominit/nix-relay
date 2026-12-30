use super::*;

fn start(s: &mut Scheduler, build: BuildId, names: &[&str]) -> Vec<Action> {
    let w = evaluating(s, build);
    let derivations = names.iter().map(|name| drv(name, &[])).collect();
    s.evaluated(w, build, planned(derivations))
}

fn stops(actions: &[Action]) -> Vec<(WorkerId, DrvPath)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Worker(worker, RelayMessage::Stop { drv }) => Some((*worker, drv.clone())),
            Action::Worker(..) | Action::Client(..) => None,
        })
        .collect()
}

#[test]
fn a_cancelled_step_keeps_running_while_there_is_room() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 2));
    start(&mut s, 1, &["a"]);
    assert_eq!(s.client_gone(1).len(), 1);
    let actions = start(&mut s, 2, &["b"]);
    assert_eq!(stops(&actions), []);
    assert_eq!(jobs(&actions), [(1, path("b"))]);
}

#[test]
fn a_cancelled_step_that_has_not_started_never_does() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a", "b"]);
    s.client_gone(1);
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(actions, []);
}

#[test]
fn the_newest_cancelled_step_makes_room_for_one_that_waits() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 3));
    start(&mut s, 1, &["wanted"]);
    start(&mut s, 2, &["old"]);
    start(&mut s, 3, &["new"]);
    s.client_gone(2);
    s.client_gone(3);

    let actions = start(&mut s, 4, &["next"]);
    assert_eq!(stops(&actions), [(1, path("new"))]);
    assert_eq!(jobs(&actions), []);
    let actions = s.stopped(1, &path("new"));
    assert_eq!(stops(&actions), []);
    assert_eq!(jobs(&actions), [(1, path("next"))]);

    assert_eq!(stops(&start(&mut s, 5, &["later"])), [(1, path("old"))]);
    let actions = s.built(1, &path("old"), succeeded("old"));
    assert_eq!(jobs(&actions), [(1, path("later"))]);
    assert_eq!(stops(&start(&mut s, 6, &["last"])), []);
}

#[test]
fn cancelling_a_build_makes_room_for_what_already_waits() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a"]);
    start(&mut s, 2, &["b"]);
    assert_eq!(stops(&s.client_gone(1)), [(1, path("a"))]);
    assert_eq!(jobs(&s.stopped(1, &path("a"))), [(1, path("b"))]);
}

#[test]
fn a_step_another_build_wants_is_not_stopped() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a"]);
    start(&mut s, 2, &["a"]);
    start(&mut s, 3, &["b"]);
    assert_eq!(stops(&s.client_gone(1)), []);
}

#[test]
fn a_heavy_step_only_stops_the_ones_whose_cpu_it_needs() {
    let mut s = scheduler_with(history(&[
        ("heavy1", 100, 800),
        ("heavy2", 100, 800),
        ("light", 10, 5),
    ]));
    s.add_worker(1, info("cache", 8));
    start(&mut s, 1, &["heavy1", "light"]);
    s.client_gone(1);
    let actions = start(&mut s, 2, &["heavy2"]);
    assert_eq!(stops(&actions), [(1, path("heavy1"))]);
    let actions = s.stopped(1, &path("heavy1"));
    assert_eq!(jobs(&actions), [(1, path("heavy2"))]);
}

#[test]
fn a_step_wanted_again_while_it_is_being_stopped_starts_again() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a"]);
    s.client_gone(1);
    start(&mut s, 2, &["b"]);
    let actions = start(&mut s, 3, &["a"]);
    assert_eq!((stops(&actions), jobs(&actions)), (vec![], vec![]));
    let mut started = jobs(&s.stopped(1, &path("a")));
    let (_, first) = started.pop().unwrap();
    started.extend(jobs(&s.built(1, &first, succeeded("x"))));
    let mut both = vec![first, started.pop().unwrap().1];
    both.sort();
    assert_eq!(both, ["a", "b"].map(path));
}

#[test]
fn a_running_step_is_shared_even_when_its_inputs_were_built_again() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let plan = |input| {
        let mut a = floating("a", &[]);
        a.known = vec![realised("input", input)];
        plan_of("a", None, vec![a])
    };
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, plan("/nix/store/old"));
    s.client_gone(1);
    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, plan("/nix/store/new"));
    assert_eq!((stops(&actions), jobs(&actions)), (vec![], vec![]));
    let actions = s.built(1, &path("a"), built_at("/nix/store/a"));
    assert!(finished(&actions, 2).is_some());
}

#[test]
fn a_running_step_whose_inputs_are_planned_again_is_not_stopped() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let plan = || {
        let mut maker = dynamic("top", "maker");
        maker.known = vec![realised("maker", &path("made"))];
        plan_of("top", None, vec![maker])
    };
    let made = || plan_of("made", Some("/nix/store/made"), Vec::new());
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, plan());
    let actions = s.planned(w, 1, path("made"), made());
    assert_eq!(jobs(&actions), [(1, path("top"))]);
    s.client_gone(1);

    let w = evaluating(&mut s, 2);
    s.evaluated(w, 2, plan());
    assert_eq!(stops(&start(&mut s, 3, &["b"])), []);
    let actions = s.planned(w, 2, path("made"), made());
    assert_eq!((stops(&actions), jobs(&actions)), (vec![], vec![]));
    let actions = s.built(1, &path("top"), built_at("/nix/store/top"));
    assert!(finished(&actions, 2).is_some());
}

fn resubmitted(workers: u64) -> Vec<Action> {
    let mut s = scheduler();
    for id in 1..=workers {
        s.add_worker(id, info(if id == 1 { "cache" } else { "other" }, 1));
    }
    let w = evaluating(&mut s, 1);
    let both = vec![drv("input", &[]), drv("top", &["input"])];
    let (on, _) = jobs(&s.evaluated(w, 1, planned(both))).remove(0);
    let actions = s.built(on, &path("input"), succeeded("input"));
    assert_eq!(jobs(&actions).len(), 1);
    s.client_gone(1);
    start(&mut s, 2, &["top"])
}

#[test]
fn a_running_step_is_picked_up_after_its_inputs_were_cached() {
    for workers in [1, 2] {
        let actions = resubmitted(workers);
        assert_eq!((stops(&actions), jobs(&actions)), (vec![], vec![]));
    }
}

#[test]
fn a_running_content_addressed_step_is_picked_up_after_its_inputs_were_cached() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let mut top = floating("top", &["built"]);
    top.known = vec![realised("known", "/nix/store/known")];
    s.evaluated(
        w,
        1,
        plan_of("top", None, vec![floating("built", &[]), top]),
    );
    let actions = s.built(1, &path("built"), built_at("/nix/store/built"));
    assert_eq!(jobs(&actions), [(1, path("top"))]);
    s.client_gone(1);

    let mut top = floating("top", &[]);
    top.known = ["built", "known"]
        .map(|name| realised(name, &format!("/nix/store/{name}")))
        .to_vec();
    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, plan_of("top", None, vec![top]));
    assert_eq!((stops(&actions), jobs(&actions)), (vec![], vec![]));
}

#[test]
fn each_waiting_step_stops_only_what_it_needs() {
    let old = ["a", "b", "c", "d", "e", "f", "g", "h"];
    for cpu in [1, 1000] {
        let runs: Vec<(&str, u64, u64)> = old
            .iter()
            .chain(&["x", "y"])
            .map(|&n| (n, 1000, cpu))
            .collect();
        let mut s = scheduler_with(history(&runs));
        s.add_worker(1, info("cache", 8));
        assert_eq!(jobs(&start(&mut s, 1, &old)).len(), 8);
        s.client_gone(1);
        let stopped = stops(&start(&mut s, 2, &["x", "y"]));
        assert_eq!(stopped.len(), 2);
        let started = stopped
            .iter()
            .flat_map(|(w, drv)| jobs(&s.stopped(*w, drv)));
        assert_eq!(
            started.collect::<Vec<_>>(),
            ["x", "y"].map(|n| (1, path(n)))
        );
    }
}

#[test]
fn steps_that_wait_stop_cancelled_ones_on_every_machine() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("other", 1));
    start(&mut s, 1, &["a", "b"]);
    s.client_gone(1);
    assert_eq!(stops(&start(&mut s, 2, &["c", "d"])).len(), 2);
}

#[test]
fn a_step_that_finishes_while_it_is_being_stopped_answers_a_build_that_wants_it() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a"]);
    s.client_gone(1);
    assert_eq!(stops(&start(&mut s, 2, &["b"])).len(), 1);
    start(&mut s, 3, &["a"]);
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert!(finished(&actions, 3).is_some());
    assert_eq!(jobs(&actions), [(1, path("b"))]);
}

#[test]
fn a_step_whose_build_is_gone_is_forgotten_when_its_worker_is_lost() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 1));
    let actions = start(&mut s, 1, &["a"]);
    let (worker, _) = jobs(&actions).remove(0);
    s.client_gone(1);
    assert_eq!(jobs(&s.remove_worker(worker)), []);
    assert_eq!(jobs(&start(&mut s, 2, &["a"])).len(), 1);
}

#[test]
fn a_step_whose_build_is_gone_can_fail_without_failing_a_later_build() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    start(&mut s, 1, &["a"]);
    s.client_gone(1);
    let error = "broken".to_owned();
    s.built(1, &path("a"), BuildResult::Failed { error });
    assert_eq!(jobs(&start(&mut s, 2, &["a"])), [(1, path("a"))]);
}
