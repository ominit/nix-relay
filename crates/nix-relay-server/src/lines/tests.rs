use std::time::{Duration, Instant};

use super::*;

const LIMIT: u64 = 100;

fn wait_until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_full_file_replaces_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.jsonl");
    std::fs::write(&path, "before\n").unwrap();
    let lines = Lines::open(path.clone(), LIMIT).unwrap();
    for number in 1000..1050 {
        lines.append(&number);
    }
    wait_until(|| read(&path).ends_with("1049\n"));
    let old = read(&dir.path().join("lines.old.jsonl"));
    assert!(old.len() as u64 <= LIMIT && read(&path).len() as u64 <= LIMIT);
    let numbers: Vec<u64> = (old + &read(&path))
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    assert!(numbers.len() > 20);
    assert_eq!(numbers, (numbers[0]..1050).collect::<Vec<u64>>());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn a_file_that_cannot_be_replaced_stops_growing_until_it_can() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.jsonl");
    let blocked = dir.path().join("lines.old.jsonl");
    std::fs::create_dir(&blocked).unwrap();
    let lines = Lines::open(path.clone(), LIMIT).unwrap();
    for number in 1000..1050 {
        lines.append(&number);
    }
    wait_until(|| read(&path).ends_with("1019\n"));
    std::fs::remove_dir(&blocked).unwrap();
    wait_until(|| {
        lines.append(&"later");
        read(&path).contains("later")
    });
    assert!(read(&blocked).len() as u64 <= LIMIT);
}

#[test]
fn a_torn_last_line_costs_no_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.jsonl");
    for before in ["1\n{\"to", "1\n2\n"] {
        std::fs::write(&path, before).unwrap();
        Lines::open(path.clone(), LIMIT).unwrap().append(&3);
        let expected = format!("{}\n3\n", before.trim_end());
        wait_until(|| read(&path) == expected);
    }
}
