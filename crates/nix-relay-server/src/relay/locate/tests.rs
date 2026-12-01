use super::*;

const EVAL: WorkerId = 1;
const BUILD: BuildId = 7;
const QUERY: QueryId = 50;

fn locates() -> Locates {
    Locates::new(Arc::new(AtomicU64::new(100)))
}

fn path(name: &str) -> StorePath {
    format!("/nix/store/{name}")
}

fn paths(names: &[&str]) -> Vec<StorePath> {
    names.iter().map(|name| path(name)).collect()
}

fn located(names: &[&str]) -> Vec<Action> {
    vec![Action::Worker(
        EVAL,
        RelayMessage::Located {
            build: BUILD,
            paths: paths(names),
        },
    )]
}

#[test]
fn without_holders_nothing_is_located() {
    let mut locates = locates();
    let actions = locates.start(EVAL, BUILD, QUERY, Vec::new(), paths(&["a"]));
    assert_eq!(actions, located(&[]));
}

#[test]
fn each_path_is_shared_by_the_first_holder_that_has_it() {
    let mut locates = locates();
    let holders = vec![Holder::Worker(2), Holder::Client(BUILD)];
    let actions = locates.start(EVAL, BUILD, QUERY, holders, paths(&["a", "b", "c"]));
    assert_eq!(
        actions,
        vec![
            Holder::Worker(2).tell(Notice::Query {
                query: QUERY,
                paths: paths(&["a", "b", "c"]),
            }),
            Holder::Client(BUILD).tell(Notice::Query {
                query: QUERY,
                paths: paths(&["a", "b", "c"]),
            }),
        ]
    );

    assert!(
        locates
            .have(Holder::Worker(2), QUERY, paths(&["a", "unwanted"]))
            .is_empty()
    );
    assert_eq!(
        locates.have(Holder::Client(BUILD), QUERY, paths(&["a", "b"])),
        vec![
            Holder::Worker(2).tell(Notice::Share {
                share: 100,
                paths: paths(&["a"]),
            }),
            Holder::Client(BUILD).tell(Notice::Share {
                share: 101,
                paths: paths(&["b"]),
            }),
        ]
    );

    assert!(locates.shared(Holder::Worker(2), 100, None).is_empty());
    assert_eq!(
        locates.shared(Holder::Client(BUILD), 101, Some("no".to_owned())),
        located(&["a"])
    );
}

#[test]
fn answers_from_others_are_ignored() {
    let mut locates = locates();
    locates.start(EVAL, BUILD, QUERY, vec![Holder::Worker(2)], paths(&["a"]));
    assert!(
        locates
            .have(Holder::Worker(3), QUERY, paths(&["a"]))
            .is_empty()
    );
    assert!(
        locates
            .have(Holder::Worker(2), QUERY + 1, paths(&["a"]))
            .is_empty()
    );
    let share = locates.have(Holder::Worker(2), QUERY, paths(&["a"]));
    assert_eq!(share.len(), 1);
    assert!(
        locates
            .have(Holder::Worker(2), QUERY, Vec::new())
            .is_empty()
    );
    assert!(locates.shared(Holder::Worker(3), 100, None).is_empty());
    assert_eq!(
        locates.shared(Holder::Worker(2), 100, None),
        located(&["a"])
    );
}

#[test]
fn a_timeout_stops_waiting_for_answers() {
    let mut locates = locates();
    locates.start(
        EVAL,
        BUILD,
        QUERY,
        vec![Holder::Worker(2), Holder::Worker(3)],
        paths(&["a"]),
    );
    assert!(
        locates
            .have(Holder::Worker(2), QUERY, Vec::new())
            .is_empty()
    );
    assert!(locates.timed_out(BUILD, QUERY - 1).is_empty());
    assert_eq!(locates.timed_out(BUILD, QUERY), located(&[]));
    assert!(
        locates
            .have(Holder::Worker(3), QUERY, paths(&["a"]))
            .is_empty()
    );
}

#[test]
fn a_timeout_after_every_answer_changes_nothing() {
    let mut locates = locates();
    locates.start(EVAL, BUILD, QUERY, vec![Holder::Worker(2)], paths(&["a"]));
    locates.have(Holder::Worker(2), QUERY, paths(&["a"]));
    assert!(locates.timed_out(BUILD, QUERY).is_empty());
    assert_eq!(
        locates.shared(Holder::Worker(2), 100, None),
        located(&["a"])
    );
}

#[test]
fn a_holder_that_leaves_is_not_waited_on() {
    let mut locates = locates();
    locates.start(
        EVAL,
        BUILD,
        QUERY,
        vec![Holder::Worker(2), Holder::Worker(3)],
        paths(&["a"]),
    );
    assert!(
        locates
            .have(Holder::Worker(2), QUERY, paths(&["a"]))
            .is_empty()
    );
    assert_eq!(
        locates.worker_left(3),
        vec![Holder::Worker(2).tell(Notice::Share {
            share: 100,
            paths: paths(&["a"]),
        })]
    );
    assert_eq!(locates.worker_left(2), located(&[]));
}

#[test]
fn the_eval_worker_leaving_drops_its_locate() {
    let mut locates = locates();
    locates.start(EVAL, BUILD, QUERY, vec![Holder::Worker(2)], paths(&["a"]));
    assert!(locates.worker_left(EVAL).is_empty());
    assert!(
        locates
            .have(Holder::Worker(2), QUERY, paths(&["a"]))
            .is_empty()
    );
}

#[test]
fn the_client_leaving_drops_its_locate() {
    let mut locates = locates();
    locates.start(
        EVAL,
        BUILD,
        QUERY,
        vec![Holder::Client(BUILD)],
        paths(&["a"]),
    );
    locates.client_left(BUILD);
    assert!(locates.timed_out(BUILD, QUERY).is_empty());
}
