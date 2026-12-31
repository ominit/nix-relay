use nix_relay_protocol::Sampled;

use super::*;

fn path(name: &str) -> String {
    format!("/nix/store/647c6ibvpl6wi04whphg1whl2z0nvwy4-{name}.drv")
}

pub(super) fn usage(time: u64, cpu: Option<u64>) -> Usage {
    Usage {
        fetch: Duration::ZERO,
        build: Duration::from_secs(time),
        push: Duration::ZERO,
        output_size: None,
        cpu_user: cpu.map(Duration::from_secs),
        cpu_system: Some(Duration::ZERO),
        sampled: None,
    }
}

fn time(history: &History, name: &str) -> u64 {
    history.estimate(&path(name), name).time.as_secs()
}

#[test]
fn keys_drop_versions() {
    for (name, expected) in [
        ("tracing-0.1.45-lib", "tracing-lib"),
        ("hello-2.12.3", "hello"),
        ("nixos-system-host-26.11", "nixos-system-host"),
        ("tool-0-unstable-2026-01-02", "tool-unstable"),
        ("source", "source"),
        ("7zip-24.08", "7zip"),
    ] {
        assert_eq!(key(&path(name)), expected);
    }
}

#[test]
fn keys_keep_what_a_derivation_makes_apart_from_the_package() {
    assert_eq!(key(&path("foo-0.1.0")), "foo");
    assert_eq!(key(&path("foo-0.1.0.drv")), "foo.drv");
    assert_eq!(key(&path("foo.drv")), "foo.drv");
    assert_eq!(key(&path("foo-0.1.0.tar.gz")), "foo.tar.gz");
}

#[test]
fn an_update_keeps_the_times_of_the_old_version() {
    let mut history = History::default();
    history.record(&path("a-1.0"), "a-1.0", "m", &usage(40, None));
    history.record(&path("b-1.0"), "b-1.0", "m", &usage(2, None));
    assert_eq!(time(&history, "a-2.0"), 40);
}

#[test]
fn an_estimate_averages_the_last_ten_runs() {
    let mut history = History::default();
    history.record(&path("a"), "a", "m", &usage(100_000, None));
    for time in 1..=10 {
        history.record(&path("a"), "a", "m", &usage(time * 10, None));
    }
    assert_eq!(time(&history, "a"), 55);
}

#[test]
fn an_unknown_derivation_takes_the_average_of_everything_known() {
    let mut history = History::default();
    assert_eq!(history.estimate(&path("new"), "new").time, UNKNOWN_TIME);
    history.record(&path("a"), "a", "m", &usage(100, None));
    history.record(&path("b"), "b", "m", &usage(300, None));
    assert_eq!(time(&history, "new"), 200);
}

#[test]
fn estimates_count_a_slow_machines_time_for_less() {
    let mut history = History::default();
    for name in ["a", "b", "c"] {
        history.record(&path(name), name, "fast", &usage(100, Some(100)));
        history.record(&path(name), name, "slow", &usage(400, Some(400)));
    }
    history.record(
        &path("only-slow"),
        "only-slow",
        "slow",
        &usage(400, Some(400)),
    );
    history.record(
        &path("only-fast"),
        "only-fast",
        "fast",
        &usage(100, Some(100)),
    );
    let slow = history
        .estimate(&path("only-slow"), "only-slow")
        .time
        .as_secs_f64();
    let fast = history
        .estimate(&path("only-fast"), "only-fast")
        .time
        .as_secs_f64();
    assert!((slow - fast).abs() < 1.0, "{slow} and {fast}");
}

#[test]
fn cores_come_from_the_least_crowded_run() {
    let mut history = History::default();
    history.record(&path("a"), "a", "m", &usage(100, Some(200)));
    history.record(&path("a"), "a", "m", &usage(100, Some(750)));
    history.record(&path("a"), "a", "m", &usage(100, None));
    history.record(&path("b"), "b", "m", &usage(100, None));
    history.record(&path("instant"), "instant", "m", &usage(0, Some(1)));
    assert_eq!(history.estimate(&path("a"), "a").millicores, Some(7500));
    assert_eq!(history.estimate(&path("b"), "b").millicores, None);
    assert_eq!(
        history.estimate(&path("instant"), "instant").millicores,
        None
    );
}

fn disturbed(time: u64, cpu: u64, slowed: u64) -> Usage {
    Usage {
        sampled: Some(Sampled {
            peak_millicores: 0,
            peak_memory: Some(slowed),
            read: None,
            written: None,
            cpu_wait: None,
            memory_wait: None,
            io_wait: None,
            slowed: Some(Duration::from_secs(slowed)),
            others_percent: Some(50),
        }),
        ..usage(time, Some(cpu))
    }
}

#[test]
fn time_lost_to_other_work_does_not_count() {
    let mut history = History::default();
    history.record(&path("a"), "a", "m", &disturbed(200, 100, 100));
    let estimate = history.estimate(&path("a"), "a");
    assert_eq!(estimate.time, Duration::from_secs(100));
    assert_eq!(estimate.millicores, Some(1000));
    assert_eq!(estimate.memory, Some(100));
    history.record(&path("b"), "b", "m", &disturbed(200, 100, 900));
    assert_eq!(time(&history, "b"), 20);
}

#[test]
fn each_machine_has_its_own_time() {
    let mut history = History::default();
    history.record(&path("a"), "a", "fast", &usage(100, Some(100)));
    history.record(&path("a"), "a", "slow", &usage(400, Some(400)));
    let estimate = history.estimate(&path("a"), "a");
    let build = |machine| estimate.on(machine).map(|took| took.build);
    assert_eq!(build("fast"), Some(100.0));
    assert_eq!(build("slow"), Some(400.0));
    assert_eq!(build("new"), None);
}

#[test]
fn a_large_history_keeps_learning() {
    let mut history = History::default();
    for index in 0..1000 {
        history.record(
            &path(&format!("x{index}x")),
            &format!("x{index}"),
            "m",
            &usage(10, None),
        );
    }
    for index in 0..1000 {
        history.record(
            &path(&format!("y{index}y")),
            &format!("y{index}"),
            "m",
            &usage(30, None),
        );
    }
    assert!((19..=20).contains(&time(&history, "new")));
}

#[test]
fn moving_paths_adds_time_but_no_speed_or_cores() {
    let mut history = History::default();
    for name in ["a", "b", "c"] {
        history.record(&path(name), name, "fast", &usage(100, Some(100)));
        history.record(&path(name), name, "slow", &usage(400, Some(400)));
    }
    let moved = Usage {
        fetch: Duration::from_secs(60),
        push: Duration::from_secs(40),
        ..usage(400, Some(800))
    };
    history.record(&path("moved"), "moved", "slow", &moved);
    let estimate = history.estimate(&path("moved"), "moved");
    assert_eq!(estimate.time.as_millis().div_ceil(10), 30_000);
    assert_eq!(estimate.millicores, Some(2000));
}

#[test]
fn steps_that_share_a_name_keep_their_own_times() {
    let mut history = History::default();
    history.record(&path("a"), "debug", "m", &usage(10, Some(10)));
    history.record(&path("a"), "release", "m", &usage(90, Some(180)));
    let estimate = |recipe| {
        let estimate = history.estimate(&path("a"), recipe);
        (estimate.time.as_secs(), estimate.millicores)
    };
    assert_eq!(estimate("debug"), (10, Some(1000)));
    assert_eq!(estimate("release"), (90, Some(2000)));
    assert_eq!(estimate("new").0, 50);
}
