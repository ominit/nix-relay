use super::*;

#[test]
fn counts_every_kind_of_work_but_not_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let stat = dir.path().join("stat");
    std::fs::write(
        &stat,
        "cpu  100 20 3 50000000000 700 4 5 6 50 10\ncpu0 1 1 1 1 1 1 1 1 1 1\n",
    )
    .unwrap();
    assert_eq!(cpu_used(&stat), Some(Duration::from_millis(1380)));
}

#[test]
fn reads_the_real_machine() {
    assert!(cpu_used(STAT.as_ref()).unwrap() > Duration::ZERO);
    assert!(used_memory().unwrap() < memory().unwrap());
}
