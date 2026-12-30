use nix_relay_protocol::{InputOutputs, Usage};

use super::*;

mod abandoned;
mod priority;
mod random;

const CACHE: &str = "http://cache";

pub(super) fn info(name: &str, jobs: usize) -> WorkerInfo {
    WorkerInfo {
        name: name.to_owned(),
        machine: name.to_owned(),
        systems: vec!["x86_64-linux".to_owned()],
        features: vec!["big-parallel".to_owned()],
        jobs,
        cores: jobs,
        memory: 1 << 30,
    }
}

pub(super) fn scheduler() -> Scheduler {
    scheduler_with(History::default())
}

pub(super) fn scheduler_with(history: History) -> Scheduler {
    Scheduler::new(CACHE.to_owned(), "cache".to_owned(), history)
}

pub(super) fn usage(time: u64, cpu: u64) -> Usage {
    Usage {
        fetch: Duration::ZERO,
        build: Duration::from_secs(time),
        push: Duration::ZERO,
        output_size: None,
        cpu_user: Some(Duration::from_secs(cpu)),
        cpu_system: Some(Duration::ZERO),
        sampled: None,
    }
}

pub(super) fn history(runs: &[(&str, u64, u64)]) -> History {
    let mut history = History::default();
    for &(name, time, cpu) in runs {
        history.record(&path(name), "past", &usage(time, cpu));
    }
    history
}

pub(super) fn path(name: &str) -> String {
    format!("/nix/store/{name}.drv")
}

pub(super) fn out(name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("out".to_owned(), format!("/nix/store/{name}"))])
}

pub(super) fn succeeded(name: &str) -> BuildResult {
    BuildResult::Succeeded {
        outputs: out(name),
        usage: None,
    }
}

fn wanted() -> InputOutputs {
    InputOutputs {
        outputs: BTreeSet::from(["out".to_owned()]),
        dynamic: BTreeMap::new(),
    }
}

pub(super) fn drv(name: &str, inputs: &[&str]) -> PlannedDerivation {
    PlannedDerivation {
        drv: path(name),
        system: "x86_64-linux".to_owned(),
        features: Vec::new(),
        outputs: out(name),
        inputs: inputs.iter().map(|i| (path(i), wanted())).collect(),
        known: Vec::new(),
        resolve: false,
    }
}

pub(super) fn needs_kvm(derivation: PlannedDerivation) -> PlannedDerivation {
    PlannedDerivation {
        features: vec!["kvm".to_owned()],
        ..derivation
    }
}

fn request() -> BuildRequest {
    BuildRequest::Flake {
        source: "/nix/store/source".to_owned(),
        source_info: serde_json::Map::new(),
        subdir: String::new(),
        attributes: vec![vec!["default".to_owned()]],
        outputs: None,
        sources: Vec::new(),
    }
}

fn root_outputs() -> BTreeMap<String, String> {
    out("root")
}

fn planned_output(name: &str) -> PlannedOutput {
    PlannedOutput {
        drv: path(name),
        path: Some(format!("/nix/store/{name}")),
    }
}

pub(super) fn planned(derivations: Vec<PlannedDerivation>) -> EvalResult {
    EvalResult::Planned {
        plan: Plan {
            outputs: BTreeMap::from([("out".to_owned(), planned_output("root"))]),
            derivations,
            available: vec!["/nix/store/cached".to_owned()],
        },
    }
}

pub(super) fn jobs(actions: &[Action]) -> Vec<(WorkerId, String)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Worker(worker, RelayMessage::Build { job }) => Some((*worker, job.drv.clone())),
            Action::Worker(..) | Action::Client(..) => None,
        })
        .collect()
}

fn finished(actions: &[Action], build: BuildId) -> Option<Outcome> {
    actions.iter().find_map(|action| match action {
        Action::Client(b, ClientEvent::Finished { outcome }) if *b == build => {
            Some(outcome.clone())
        }
        Action::Worker(..) | Action::Client(..) => None,
    })
}

pub(super) fn evaluating(s: &mut Scheduler, build: BuildId) -> WorkerId {
    s.submit(build, Priority::OnDemand, request());
    s.eval_worker(build).unwrap()
}

#[test]
fn evaluation_waits_for_a_worker_and_prefers_the_cache_host() {
    let mut s = scheduler();
    let actions = s.submit(1, Priority::OnDemand, request());
    assert!(actions.is_empty());
    s.add_worker(10, info("w1", 1));
    assert_eq!(s.eval_worker(1), Some(10));

    s.submit(2, Priority::OnDemand, request());
    s.remove_worker(10);
    s.add_worker(11, info("w2", 1));
    s.add_worker(12, info("cache", 1));
    s.submit(3, Priority::OnDemand, request());
    assert_eq!(s.eval_worker(1), Some(11));
    assert_eq!(s.eval_worker(3), Some(12));
}

#[test]
fn a_chain_builds_in_dependency_order_and_finishes() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 7);

    let actions = s.evaluated(w, 7, planned(vec![drv("b", &["a"]), drv("a", &[])]));
    assert_eq!(jobs(&actions), vec![(1, path("a"))]);

    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), vec![(1, path("b"))]);
    assert_eq!(finished(&actions, 7), None);

    let actions = s.built(1, &path("b"), succeeded("b"));
    assert_eq!(
        finished(&actions, 7),
        Some(Outcome::Succeeded {
            outputs: root_outputs(),
            cache: CACHE.to_owned(),
        })
    );
}

#[test]
fn an_empty_plan_finishes_at_once() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let actions = s.evaluated(w, 1, planned(Vec::new()));
    assert_eq!(
        finished(&actions, 1),
        Some(Outcome::Succeeded {
            outputs: root_outputs(),
            cache: CACHE.to_owned(),
        })
    );
}

#[test]
fn independent_derivations_spread_over_free_slots() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 1));
    let w = evaluating(&mut s, 1);
    let actions = s.evaluated(
        w,
        1,
        planned(vec![
            drv("a", &[]),
            drv("b", &[]),
            drv("c", &[]),
            drv("d", &["a", "b", "c"]),
        ]),
    );
    let dispatched = jobs(&actions);
    assert_eq!(dispatched.len(), 2);
    assert_ne!(dispatched[0].0, dispatched[1].0);

    let actions = s.built(dispatched[0].0, &dispatched[0].1, succeeded("x"));
    assert_eq!(jobs(&actions), vec![(dispatched[0].0, path("c"))]);
}

#[test]
fn derivations_go_to_the_worker_with_the_most_free_cpu() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 2));
    s.add_worker(2, info("w2", 4));
    let w = evaluating(&mut s, 1);
    let actions = s.evaluated(
        w,
        1,
        planned(vec![
            drv("a", &[]),
            drv("b", &[]),
            drv("c", &[]),
            drv("d", &[]),
            drv("e", &["a"]),
        ]),
    );
    let on = |worker| jobs(&actions).iter().filter(|(w, _)| *w == worker).count();
    assert_eq!((on(1), on(2)), (1, 3));

    let (builder, _) = jobs(&actions)
        .into_iter()
        .find(|(_, d)| *d == path("a"))
        .unwrap();
    let actions = s.built(builder, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), vec![(2, path("e"))]);
}

#[test]
fn derivations_only_go_to_workers_with_the_right_system_and_features() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let mut darwin = drv("darwin", &[]);
    darwin.system = "aarch64-darwin".to_owned();
    let mut kvm = drv("kvm", &[]);
    kvm.features = vec!["kvm".to_owned()];
    let mut big = drv("big", &[]);
    big.features = vec!["big-parallel".to_owned()];
    let mut fetch = drv("fetch", &[]);
    fetch.system = "builtin".to_owned();
    let actions = s.evaluated(w, 1, planned(vec![darwin, kvm, big, fetch]));
    let mut dispatched: Vec<String> = jobs(&actions).into_iter().map(|(_, d)| d).collect();
    dispatched.sort();
    assert_eq!(dispatched, vec![path("big"), path("fetch")]);
}

#[test]
fn a_disconnected_worker_hands_its_jobs_to_another() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[])]));

    s.add_worker(2, info("w2", 1));
    let actions = s.remove_worker(1);
    assert_eq!(jobs(&actions), vec![(2, path("a"))]);
}

#[test]
fn a_worker_lost_during_evaluation_requeues_the_evaluation() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 1));
    evaluating(&mut s, 1);
    s.remove_worker(1);
    assert_eq!(s.eval_worker(1), Some(2));
    assert!(s.evaluated(1, 1, planned(Vec::new())).is_empty());
}

#[test]
fn a_failure_fails_every_build_that_needs_it() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[]), drv("b", &["a"])]));
    let w = evaluating(&mut s, 2);
    s.evaluated(w, 2, planned(vec![drv("a", &[])]));

    let actions = s.built(
        1,
        &path("a"),
        BuildResult::Failed {
            error: "exit 1".to_owned(),
        },
    );
    assert!(jobs(&actions).is_empty());
    assert!(matches!(
        finished(&actions, 1),
        Some(Outcome::Failed { .. })
    ));
    assert!(matches!(
        finished(&actions, 2),
        Some(Outcome::Failed { .. })
    ));
}

#[test]
fn builds_share_derivations_instead_of_building_them_twice() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let first = s.evaluated(w, 1, planned(vec![drv("a", &[])]));
    let w = evaluating(&mut s, 2);
    let second = s.evaluated(w, 2, planned(vec![drv("a", &[])]));
    assert_eq!(jobs(&first).len(), 1);
    assert!(jobs(&second).is_empty());

    let actions = s.built(1, &path("a"), succeeded("a"));
    assert!(finished(&actions, 1).is_some());
    assert!(finished(&actions, 2).is_some());
}

#[test]
fn a_cancelled_build_releases_dependents_that_another_build_planned_without_it() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 2));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[]), drv("b", &["a"])]));
    let w = evaluating(&mut s, 2);
    s.evaluated(w, 2, planned(vec![drv("b", &[])]));
    let actions = s.client_gone(1);
    assert_eq!(jobs(&actions), vec![(1, path("b"))]);
}

#[test]
fn results_from_unknown_derivations_free_the_slot() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[]), drv("b", &[])]));
    s.client_gone(1);
    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, planned(vec![drv("c", &[])]));
    assert!(jobs(&actions).is_empty());
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), vec![(1, path("c"))]);
}

#[test]
fn a_client_leaving_during_evaluation_ends_its_upload_and_releases_roots() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 5);
    let actions = s.client_gone(5);
    assert_eq!(
        actions,
        vec![
            Action::Worker(w, RelayMessage::UploadDone { upload: 5 }),
            Action::Worker(w, RelayMessage::Release { build: 5 }),
        ]
    );
}

fn protects(actions: &[Action]) -> Vec<(WorkerId, BuildId, Vec<String>)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Worker(worker, RelayMessage::Protect { build, paths }) => {
                Some((*worker, *build, paths.clone()))
            }
            Action::Worker(..) | Action::Client(..) => None,
        })
        .collect()
}

#[test]
fn the_cache_host_roots_a_plan_until_the_client_leaves() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("builder", 1));
    let w = evaluating(&mut s, 7);
    let actions = s.evaluated(w, 7, planned(vec![drv("a", &[]), drv("b", &["a"])]));
    let expected = vec![
        "/nix/store/a".to_owned(),
        path("a"),
        "/nix/store/b".to_owned(),
        path("b"),
        "/nix/store/cached".to_owned(),
        "/nix/store/root".to_owned(),
    ];
    assert_eq!(protects(&actions), vec![(1, 7, expected)]);

    s.built(2, &path("a"), succeeded("a"));
    let actions = s.built(2, &path("b"), succeeded("b"));
    assert!(finished(&actions, 7).is_some());
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::Worker(_, RelayMessage::Release { .. })))
    );

    let actions = s.client_gone(7);
    assert_eq!(
        actions,
        vec![Action::Worker(1, RelayMessage::Release { build: 7 })]
    );
}

#[test]
fn a_reconnecting_cache_host_gets_the_roots_again() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 3);
    s.evaluated(w, 3, planned(vec![drv("a", &[])]));
    s.remove_worker(1);
    let actions = s.add_worker(2, info("cache", 1));
    let protected = protects(&actions);
    assert_eq!(protected.len(), 1);
    assert_eq!(protected[0].0, 2);
    assert_eq!(protected[0].1, 3);
    assert!(protects(&s.add_worker(4, info("builder", 1))).is_empty());
}

fn job(actions: &[Action], name: &str) -> Option<Job> {
    actions.iter().find_map(|action| match action {
        Action::Worker(_, RelayMessage::Build { job }) if job.drv == path(name) => {
            Some(job.clone())
        }
        Action::Worker(..) | Action::Client(..) => None,
    })
}

fn plans(actions: &[Action]) -> Vec<(WorkerId, BuildId, String)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Worker(worker, RelayMessage::Plan { build, drv, .. }) => {
                Some((*worker, *build, drv.clone()))
            }
            Action::Worker(..) | Action::Client(..) => None,
        })
        .collect()
}

fn realised(name: &str, at: &str) -> Realised {
    Realised {
        drv: path(name),
        output: "out".to_owned(),
        path: at.to_owned(),
    }
}

pub(super) fn floating(name: &str, inputs: &[&str]) -> PlannedDerivation {
    PlannedDerivation {
        outputs: BTreeMap::new(),
        resolve: true,
        ..drv(name, inputs)
    }
}

pub(super) fn dynamic(name: &str, planner: &str) -> PlannedDerivation {
    PlannedDerivation {
        inputs: BTreeMap::from([(
            path(planner),
            InputOutputs {
                outputs: BTreeSet::new(),
                dynamic: BTreeMap::from([("out".to_owned(), wanted())]),
            },
        )]),
        ..floating(name, &[])
    }
}

pub(super) fn plan_of(
    name: &str,
    at: Option<&str>,
    derivations: Vec<PlannedDerivation>,
) -> EvalResult {
    EvalResult::Planned {
        plan: Plan {
            outputs: BTreeMap::from([(
                "out".to_owned(),
                PlannedOutput {
                    drv: path(name),
                    path: at.map(str::to_owned),
                },
            )]),
            derivations,
            available: Vec::new(),
        },
    }
}

pub(super) fn built_at(at: &str) -> BuildResult {
    BuildResult::Succeeded {
        outputs: BTreeMap::from([("out".to_owned(), at.to_owned())]),
        usage: None,
    }
}

#[test]
fn content_addressed_paths_reach_dependents_and_the_client_once_built() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let mut top = floating("top", &["dep", "cached"]);
    top.known = vec![realised("cached", "/nix/store/cached")];
    let derivations = vec![top, floating("dep", &[])];
    let actions = s.evaluated(w, 1, plan_of("top", None, derivations));
    assert_eq!(job(&actions, "dep").unwrap().resolve, Some(Vec::new()));

    let actions = s.built(1, &path("dep"), built_at("/nix/store/found"));
    let top = job(&actions, "top").unwrap();
    assert_eq!(top.fetch, vec!["/nix/store/found".to_owned()]);
    assert_eq!(
        top.resolve,
        Some(vec![
            realised("cached", "/nix/store/cached"),
            realised("dep", "/nix/store/found"),
        ])
    );
    assert_eq!(
        protects(&actions),
        vec![(1, 1, vec!["/nix/store/found".to_owned()])]
    );

    let actions = s.built(1, &path("top"), built_at("/nix/store/result"));
    assert_eq!(
        finished(&actions, 1),
        Some(Outcome::Succeeded {
            outputs: BTreeMap::from([("out".to_owned(), "/nix/store/result".to_owned())]),
            cache: CACHE.to_owned(),
        })
    );
}

#[test]
fn a_derivation_made_by_a_build_is_planned_and_built_before_its_dependent() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let derivations = vec![dynamic("top", "maker"), floating("maker", &[])];
    let actions = s.evaluated(w, 1, plan_of("top", None, derivations));
    assert_eq!(jobs(&actions), vec![(1, path("maker"))]);

    let actions = s.built(1, &path("maker"), built_at(&path("made")));
    assert_eq!(plans(&actions), vec![(1, 1, path("made"))]);
    assert!(jobs(&actions).is_empty());

    let made = plan_of(
        "made",
        None,
        vec![floating("made", &["unit"]), floating("unit", &[])],
    );
    let actions = s.planned(1, 1, path("made"), made);
    assert_eq!(jobs(&actions), vec![(1, path("unit"))]);
    let actions = s.built(1, &path("unit"), built_at("/nix/store/unit"));
    assert_eq!(jobs(&actions), vec![(1, path("made"))]);
    let actions = s.built(1, &path("made"), built_at("/nix/store/made"));
    assert_eq!(
        job(&actions, "top").unwrap().resolve,
        Some(vec![
            realised("maker", &path("made")),
            realised("made", "/nix/store/made"),
        ])
    );
    let actions = s.built(1, &path("top"), built_at("/nix/store/top"));
    assert!(matches!(
        finished(&actions, 1),
        Some(Outcome::Succeeded { .. })
    ));
}

#[test]
fn a_made_derivation_that_is_already_cached_is_not_built() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let derivations = vec![dynamic("top", "maker"), floating("maker", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    s.built(1, &path("maker"), built_at(&path("made")));
    let made = plan_of("made", Some("/nix/store/made"), Vec::new());
    let actions = s.planned(1, 1, path("made"), made);
    assert_eq!(jobs(&actions), vec![(1, path("top"))]);
}

#[test]
fn a_failed_nested_plan_fails_the_build() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let derivations = vec![dynamic("top", "maker"), floating("maker", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    s.built(1, &path("maker"), built_at(&path("made")));
    let error = "unreadable".to_owned();
    let actions = s.planned(1, 1, path("made"), EvalResult::Failed { error });
    assert!(matches!(
        finished(&actions, 1),
        Some(Outcome::Failed { .. })
    ));
}

#[test]
fn a_worker_lost_while_planning_hands_the_plan_to_another() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 2));
    s.add_worker(2, info("w2", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![dynamic("top", "maker"), floating("maker", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    s.built(1, &path("maker"), built_at(&path("made")));
    let actions = s.remove_worker(1);
    assert_eq!(plans(&actions), vec![(2, 1, path("made"))]);
    let made = plan_of("made", Some("/nix/store/made"), Vec::new());
    assert!(s.planned(1, 1, path("made"), made).is_empty());
}

#[test]
fn a_shared_dependent_survives_the_build_that_planned_its_inputs() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![dynamic("top", "maker"), floating("maker", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    s.built(1, &path("maker"), built_at(&path("made")));
    let made = || plan_of("made", None, vec![floating("made", &[])]);
    s.planned(1, 1, path("made"), made());

    let w = evaluating(&mut s, 2);
    let mut top = dynamic("top", "maker");
    top.known = vec![realised("maker", &path("made"))];
    s.evaluated(w, 2, plan_of("top", None, vec![top]));
    s.client_gone(1);
    let actions = s.built(1, &path("made"), built_at("/nix/store/made"));
    assert!(plans(&actions).is_empty());
    assert_eq!(jobs(&actions), vec![(1, path("top"))]);
    let actions = s.built(1, &path("top"), built_at("/nix/store/top"));
    assert!(matches!(
        finished(&actions, 2),
        Some(Outcome::Succeeded { .. })
    ));
}

#[test]
fn a_made_derivation_is_planned_while_other_inputs_still_build() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let mut top = dynamic("top", "maker");
    top.inputs.insert(path("slow"), wanted());
    let derivations = vec![top, floating("maker", &[]), floating("slow", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    let actions = s.built(1, &path("maker"), built_at(&path("made")));
    assert_eq!(plans(&actions), vec![(1, 1, path("made"))]);
    let made = plan_of("made", Some("/nix/store/made"), Vec::new());
    assert!(jobs(&s.planned(1, 1, path("made"), made)).is_empty());
    let actions = s.built(1, &path("slow"), built_at("/nix/store/slow"));
    assert_eq!(jobs(&actions), vec![(1, path("top"))]);
}

#[test]
fn a_second_dependent_can_want_another_output_of_a_made_derivation() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    let mut lib = dynamic("lib-user", "maker");
    for wanted in lib.inputs.values_mut() {
        wanted.dynamic = BTreeMap::from([(
            "out".to_owned(),
            InputOutputs {
                outputs: BTreeSet::from(["lib".to_owned()]),
                dynamic: BTreeMap::new(),
            },
        )]);
    }
    let derivations = vec![dynamic("top", "maker"), lib, floating("maker", &[])];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    let actions = s.built(1, &path("maker"), built_at(&path("made")));
    let outputs = actions.iter().find_map(|action| match action {
        Action::Worker(_, RelayMessage::Plan { outputs, .. }) => Some(outputs.clone()),
        Action::Worker(..) | Action::Client(..) => None,
    });
    assert_eq!(
        outputs,
        Some(BTreeSet::from(["lib".to_owned(), "out".to_owned()]))
    );
}

#[test]
fn a_build_joining_late_protects_what_the_shared_nodes_already_use() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![
        floating("dep", &[]),
        dynamic("top", "maker"),
        floating("maker", &[]),
    ];
    s.evaluated(w, 1, plan_of("top", None, derivations));
    s.built(1, &path("maker"), built_at(&path("made")));
    s.built(1, &path("dep"), built_at("/nix/store/dep"));
    let made = plan_of("made", Some("/nix/store/made"), Vec::new());
    let actions = s.planned(1, 1, path("made"), made);
    assert_eq!(jobs(&actions), vec![(1, path("top"))]);

    let w = evaluating(&mut s, 2);
    let derivations = vec![floating("dep", &[]), dynamic("top", "maker")];
    let actions = s.evaluated(w, 2, plan_of("top", None, derivations));
    let protected: BTreeSet<String> = protects(&actions)
        .into_iter()
        .filter(|(_, build, _)| *build == 2)
        .flat_map(|(_, _, paths)| paths)
        .collect();
    for used in ["/nix/store/dep", "/nix/store/made", &path("made")] {
        assert!(protected.contains(used), "{used} is not protected");
    }
}

#[test]
fn a_step_still_running_for_a_cancelled_build_is_not_sent_again() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 1));
    let w = evaluating(&mut s, 1);
    let plan = || planned(vec![drv("a", &[]), drv("b", &["a"])]);
    let actions = s.evaluated(w, 1, plan());
    let [(worker, _)] = jobs(&actions)[..] else {
        panic!("one job should start: {actions:?}");
    };
    s.client_gone(1);

    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, plan());
    assert_eq!(jobs(&actions), []);
    let started = ClientEvent::Started {
        drv: path("a"),
        worker: s.worker_name(worker),
    };
    assert!(actions.contains(&Action::Client(2, started)));
    let actions = s.built(worker, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions)[0].1, path("b"));
}

#[test]
fn a_cancelled_job_cannot_answer_for_one_with_other_inputs() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 1));
    let w = evaluating(&mut s, 1);
    let plan = |input| {
        let mut a = floating("a", &[]);
        a.known = vec![realised("input", input)];
        plan_of("a", None, vec![a])
    };
    let actions = s.evaluated(w, 1, plan("/nix/store/old"));
    let [(first, _)] = jobs(&actions)[..] else {
        panic!("one job should start: {actions:?}");
    };
    s.client_gone(1);

    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, plan("/nix/store/new"));
    let [(second, _)] = jobs(&actions)[..] else {
        panic!("one job should start: {actions:?}");
    };
    assert_ne!(first, second);

    let error = "killed".to_owned();
    let actions = s.built(first, &path("a"), BuildResult::Failed { error });
    assert_eq!(finished(&actions, 2), None);
    let actions = s.built(second, &path("a"), built_at("/nix/store/a"));
    assert!(matches!(
        finished(&actions, 2),
        Some(Outcome::Succeeded { .. })
    ));
}

#[test]
fn the_longest_chain_goes_first_when_slots_run_out() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let actions = s.evaluated(
        w,
        1,
        planned(vec![
            drv("a", &[]),
            drv("b", &[]),
            drv("c", &["b"]),
            drv("d", &[]),
            drv("e", &["d"]),
            drv("f", &["e"]),
            drv("top", &["a", "c", "f"]),
        ]),
    );
    let mut order = Vec::new();
    let mut next = jobs(&actions);
    while let Some((_, building)) = next.pop() {
        next = jobs(&s.built(1, &building, succeeded("x")));
        order.push(building);
    }
    assert_eq!(order, ["d", "b", "e", "a", "c", "f", "top"].map(path));
}

#[test]
fn a_chain_planned_during_the_build_goes_ahead_of_shorter_ones() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    let derivations = vec![
        dynamic("top", "maker"),
        floating("maker", &[]),
        drv("x", &[]),
        drv("y", &[]),
    ];
    let actions = s.evaluated(w, 1, plan_of("top", None, derivations));
    assert_eq!(jobs(&actions), vec![(1, path("maker"))]);
    let actions = s.built(1, &path("maker"), built_at(&path("made")));
    assert_eq!(jobs(&actions), vec![(1, path("x"))]);

    let made = plan_of(
        "made",
        None,
        vec![floating("made", &["unit"]), floating("unit", &[])],
    );
    s.planned(1, 1, path("made"), made);
    let actions = s.built(1, &path("x"), succeeded("x"));
    assert_eq!(jobs(&actions), vec![(1, path("unit"))]);
}

fn first_job_after_building_a_and_b(usage_of_b: Option<Usage>) -> DrvPath {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[]), drv("b", &[])]));
    let result = |name, usage: Option<Usage>| BuildResult::Succeeded {
        outputs: out(name),
        usage: usage.map(Box::new),
    };
    s.built(1, &path("a"), result("a", Some(usage(20, 20))));
    s.client_gone(1);
    s.built(1, &path("b"), result("b", usage_of_b));

    let w = evaluating(&mut s, 2);
    let actions = s.evaluated(w, 2, planned(vec![drv("a", &[]), drv("b", &[])]));
    jobs(&actions).remove(0).1
}

#[test]
fn builds_are_remembered_even_when_nobody_waits_for_them() {
    let first = first_job_after_building_a_and_b(Some(usage(500, 500)));
    assert_eq!(first, path("b"));
}

#[test]
fn results_that_took_no_building_are_not_remembered() {
    assert_eq!(first_job_after_building_a_and_b(None), path("a"));
}

#[test]
fn notes_tell_when_a_step_became_ready_and_what_ran_beside_it() {
    let mut s = scheduler_with(history(&[("a", 10, 10), ("b", 5, 10)]));
    s.add_worker(1, info("cache", 4));
    let w = evaluating(&mut s, 1);
    s.evaluated(
        w,
        1,
        planned(vec![drv("a", &[]), drv("b", &["a"]), drv("c", &[])]),
    );
    s.built(1, &path("a"), succeeded("a"));
    let mut ready = Vec::new();
    let mut sent = Vec::new();
    for note in s.take_notes() {
        match note {
            Note::Ready(drv) => ready.push(drv),
            Note::Sent(worker, step) => sent.push((worker, step)),
            Note::Dropped(drv) => panic!("{drv} was dropped"),
        }
    }
    assert_eq!(ready, ["a", "c", "b"].map(path));
    let (worker, last) = sent.pop().unwrap();
    assert_eq!((worker, last.drv), (1, path("b")));
    assert_eq!(last.builds, [1]);
    assert_eq!(last.priority, Priority::OnDemand);
    assert_eq!(last.time, Duration::from_secs(5));
    assert_eq!(last.chain, Duration::from_secs(5));
    assert_eq!(last.millicores, Some(2000));
    assert_eq!(last.running, [path("c")]);
}

#[test]
fn notes_tell_when_a_ready_step_is_dropped_or_ready_again() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    let w = evaluating(&mut s, 1);
    s.evaluated(w, 1, planned(vec![drv("a", &[]), drv("b", &[])]));
    s.take_notes();
    s.remove_worker(1);
    let notes = s.take_notes();
    assert!(matches!(&notes[..], [Note::Ready(drv)] if *drv == path("a")));
    s.client_gone(1);
    let dropped = |note: &Note| matches!(note, Note::Dropped(_));
    assert_eq!(
        s.take_notes().iter().filter(|note| dropped(note)).count(),
        2
    );
}
