use super::*;

fn plan(name: &str, derivations: Vec<PlannedDerivation>) -> Plan {
    Plan {
        outputs: BTreeMap::from([("out".to_owned(), planned_output(name))]),
        derivations,
        available: Vec::new(),
    }
}

fn answers(actions: &[Action]) -> Vec<(WorkerId, u64, BTreeMap<String, String>)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Worker(worker, RelayMessage::Needed { need, outputs }) => {
                Some((*worker, *need, outputs.clone()))
            }
            Action::Worker(..) | Action::Client(..) => None,
        })
        .collect()
}

#[test]
fn an_evaluation_gets_the_outputs_it_waits_for_and_then_finishes() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    evaluating(&mut s, 7);
    let actions = s.needed(
        1,
        7,
        0,
        plan("imported", vec![drv("a", &[]), drv("imported", &["a"])]),
    );
    assert_eq!(jobs(&actions), [(1, path("a"))]);
    let actions = s.built(1, &path("a"), succeeded("a"));
    assert_eq!(jobs(&actions), [(1, path("imported"))]);
    assert!(answers(&actions).is_empty());
    let actions = s.built(1, &path("imported"), succeeded("imported"));
    assert_eq!(answers(&actions), [(1, 0, out("imported"))]);
    assert_eq!(finished(&actions, 7), None);

    let actions = s.evaluated(1, 7, planned(vec![drv("root", &[])]));
    assert_eq!(jobs(&actions), [(1, path("root"))]);
    let actions = s.built(1, &path("root"), succeeded("root"));
    assert!(matches!(
        finished(&actions, 7),
        Some(Outcome::Succeeded { .. })
    ));
}

#[test]
fn an_output_another_build_already_made_is_answered_at_once() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 2));
    evaluating(&mut s, 1);
    s.evaluated(
        1,
        1,
        planned(vec![drv("imported", &[]), drv("root", &["imported"])]),
    );
    s.built(1, &path("imported"), succeeded("imported"));
    evaluating(&mut s, 2);
    let actions = s.needed(1, 2, 5, plan("imported", vec![drv("imported", &[])]));
    assert!(jobs(&actions).is_empty());
    assert_eq!(answers(&actions), [(1, 5, out("imported"))]);
}

#[test]
fn a_failed_import_fails_the_build_and_ends_its_evaluation() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    evaluating(&mut s, 7);
    s.needed(1, 7, 0, plan("imported", vec![drv("imported", &[])]));
    let actions = s.built(
        1,
        &path("imported"),
        BuildResult::Failed {
            error: "no".to_owned(),
        },
    );
    assert!(actions.contains(&Action::Worker(1, RelayMessage::Release { build: 7 })));
    assert!(matches!(
        finished(&actions, 7),
        Some(Outcome::Failed { .. })
    ));
}

#[test]
fn a_restarted_evaluation_waits_again_for_what_is_still_building() {
    let mut s = scheduler();
    s.add_worker(1, info("cache", 1));
    s.add_worker(2, info("w2", 2));
    evaluating(&mut s, 7);
    let only_w2 = PlannedDerivation {
        system: "other".to_owned(),
        ..drv("imported", &[])
    };
    s.add_worker(
        3,
        WorkerInfo {
            systems: vec!["other".to_owned()],
            ..info("w3", 1)
        },
    );
    let actions = s.needed(1, 7, 0, plan("imported", vec![only_w2.clone()]));
    assert_eq!(jobs(&actions), [(3, path("imported"))]);

    s.remove_worker(1);
    assert_eq!(s.eval_worker(7), Some(2));
    let actions = s.evaluated(2, 7, planned(vec![only_w2, drv("root", &["imported"])]));
    assert!(jobs(&actions).is_empty());
    assert_eq!(finished(&actions, 7), None);
    let actions = s.built(3, &path("imported"), succeeded("imported"));
    assert!(answers(&actions).is_empty());
    assert_eq!(finished(&actions, 7), None);
    assert_eq!(jobs(&actions).len(), 1);
}
