use std::{
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::history::{Estimate, History, tests::usage};

const DRV: &str = "/nix/store/647c6ibvpl6wi04whphg1whl2z0nvwy4-a-1.0.drv";

fn record(history: &mut History, time: u64) {
    history.record(DRV, "m", &usage(time, Some(time * 2)));
}

fn estimate(time: u64) -> Estimate {
    Estimate {
        time: Duration::from_secs(time),
        millicores: Some(2000),
    }
}

fn wait_for_lines(dir: &Path, count: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let saved = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        if saved.lines().count() == count && saved.ends_with('\n') {
            return saved;
        }
        assert!(Instant::now() < deadline, "{saved}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn runs_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(dir.path()));
    record(&mut history, 40);
    record(&mut history, 60);
    wait_for_lines(dir.path(), 2);
    assert_eq!(History::open(Some(dir.path())).estimate(DRV), estimate(50));
}

#[test]
fn a_restart_keeps_only_the_last_runs_and_goes_on_appending() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(dir.path()));
    for time in 1..=25 {
        record(&mut history, time);
    }
    wait_for_lines(dir.path(), 25);
    let mut history = History::open(Some(dir.path()));
    wait_for_lines(dir.path(), 10);
    record(&mut history, 5);
    wait_for_lines(dir.path(), 11);
    assert!(!dir.path().join(COMPACTED).exists());
}

#[test]
fn unreadable_lines_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(dir.path()));
    record(&mut history, 40);
    let line = wait_for_lines(dir.path(), 1);
    let mut saved = b"nonsense\n\xff\xfe\n".to_vec();
    saved.extend(line.as_bytes());
    saved.extend(&line.as_bytes()[..20]);
    std::fs::write(dir.path().join(FILE), saved).unwrap();
    assert_eq!(History::open(Some(dir.path())).estimate(DRV), estimate(40));
    wait_for_lines(dir.path(), 1);
}

#[test]
fn an_unusable_directory_leaves_the_history_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(&dir.path().join("missing")));
    record(&mut history, 40);
    assert_eq!(history.estimate(DRV), estimate(40));
}
