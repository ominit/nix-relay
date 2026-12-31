use std::{
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::history::{History, tests::usage};

const DRV: &str = "/nix/store/647c6ibvpl6wi04whphg1whl2z0nvwy4-a-1.0.drv";

fn record(history: &mut History, time: u64) {
    history.record(DRV, "a", "m", &usage(time, Some(time * 2)));
}

fn estimate(history: &History) -> (u64, Option<u64>) {
    let estimate = history.estimate(DRV, "a");
    (estimate.time.as_secs(), estimate.millicores)
}

fn wait_for_lines(dir: &Path, count: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let saved = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        if saved.lines().count() == count && saved.ends_with('\n') {
            return saved;
        }
        assert!(Instant::now() < deadline, "{} lines", saved.lines().count());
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
    assert_eq!(estimate(&History::open(Some(dir.path()))), (50, Some(2000)));
}

#[test]
fn a_full_history_moves_aside_and_still_counts() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(dir.path()));
    record(&mut history, 40);
    let line = wait_for_lines(dir.path(), 1);
    let padding = "\n".repeat(usize::try_from(LIMIT).unwrap() - line.len());
    std::fs::write(dir.path().join(FILE), line + &padding).unwrap();

    let mut history = History::open(Some(dir.path()));
    record(&mut history, 60);
    wait_for_lines(dir.path(), 1);
    assert_eq!(estimate(&History::open(Some(dir.path()))), (50, Some(2000)));
}

#[test]
fn runs_moved_aside_are_older_than_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let mut history = History::open(Some(dir.path()));
    record(&mut history, 1000);
    wait_for_lines(dir.path(), 1);
    std::fs::rename(&path, rotated(&path)).unwrap();
    let mut history = History::open(Some(dir.path()));
    for _ in 0..10 {
        record(&mut history, 40);
    }
    wait_for_lines(dir.path(), 10);
    assert_eq!(estimate(&History::open(Some(dir.path()))), (40, Some(2000)));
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
    assert_eq!(estimate(&History::open(Some(dir.path()))), (40, Some(2000)));
}

#[test]
fn an_unusable_directory_leaves_the_history_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(Some(&dir.path().join("missing")));
    record(&mut history, 40);
    assert_eq!(estimate(&history), (40, Some(2000)));
}
