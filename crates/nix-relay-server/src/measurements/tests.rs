use std::{collections::BTreeMap, time::Instant};

use nix_relay_protocol::{BuildRequest, EvalResult, VERSION};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;

const DRV: &str = "/nix/store/647c6ibvpl6wi04whphg1whl2z0nvwy4-a-1.0.drv";

fn join(measurements: &mut Measurements) {
    let info = WorkerInfo {
        name: "builder".to_owned(),
        machine: "id".to_owned(),
        systems: Vec::new(),
        features: Vec::new(),
        jobs: 4,
        cores: 8,
        memory: 1 << 30,
    };
    let (tx, _rx) = mpsc::channel(1);
    measurements.before(&Event::WorkerJoined { id: 1, info, tx }, 0);
}

fn sent() -> Note {
    let step = Sent {
        drv: DRV.to_owned(),
        recipe: "a".to_owned(),
        builds: vec![7],
        priority: Priority::Background,
        time: Duration::from_secs(5),
        expected: Duration::from_secs(6),
        millicores: Some(1500),
        outside: Some(Load {
            millicores: 700,
            memory: 9,
        }),
        chain: Duration::from_secs(9),
        running: vec!["other".to_owned()],
    };
    Note::Sent(1, step)
}

fn built(result: BuildResult) -> Event {
    let drv = DRV.to_owned();
    Event::Worker {
        id: 1,
        message: WorkerMessage::Built { drv, result },
    }
}

fn submit(build: BuildId) -> Event {
    let request = BuildRequest::Flake {
        source: "/nix/store/source".to_owned(),
        source_info: serde_json::Map::new(),
        subdir: String::new(),
        attributes: Vec::new(),
        outputs: None,
        sources: Vec::new(),
    };
    let message = ClientMessage::Submit {
        version: VERSION,
        machine: "client".to_owned(),
        priority: Priority::OnDemand,
        request,
    };
    Event::Client { build, message }
}

fn saved(dir: &Path, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let saved = std::fs::read_to_string(dir.join(FILE)).unwrap();
        if saved.lines().count() == count && saved.ends_with('\n') {
            return saved
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        }
        assert!(Instant::now() < deadline, "{saved}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn finished_steps_are_saved_with_their_times_and_usage() {
    let dir = tempfile::tempdir().unwrap();
    let mut measurements = Measurements::open(dir.path(), 5).unwrap();
    join(&mut measurements);
    measurements.after(vec![Note::Ready(DRV.to_owned())], &[], 10);
    measurements.after(vec![sent()], &[], 20);
    let usage = Usage {
        fetch: Duration::from_secs(1),
        build: Duration::from_secs(2),
        push: Duration::from_secs(3),
        output_size: Some(4),
        cpu_user: None,
        cpu_system: None,
        sampled: None,
    };
    let result = BuildResult::Succeeded {
        outputs: BTreeMap::new(),
        usage: Some(Box::new(usage)),
    };
    measurements.before(&built(result), 30);
    measurements.after(vec![sent()], &[], 40);
    let error = "exit 1".to_owned();
    measurements.before(&built(BuildResult::Failed { error }), 50);

    let saved = saved(dir.path(), 2);
    let expected = json!({
        "type": "step",
        "relay_started": 5,
        "drv": DRV,
            "recipe": "a",
        "key": "a",
        "builds": [7],
        "priority": "background",
        "machine": "id",
        "worker": "builder",
        "cores": 8,
        "jobs": 4,
        "memory": 1 << 30,
        "ready": 10,
        "sent": 20,
        "finished": 30,
        "time": Duration::from_secs(5),
        "expected": Duration::from_secs(6),
        "millicores": 1500,
        "outside": {"millicores": 700, "memory": 9},
        "chain": Duration::from_secs(9),
        "running": ["other"],
        "outcome": "succeeded",
        "error": null,
        "usage": usage,
    });
    assert_eq!(saved[0], expected);
    assert_eq!(saved[1]["outcome"], "failed");
    assert_eq!(saved[1]["error"], "exit 1");
    assert_eq!(saved[1]["ready"], Value::Null);
}

#[test]
fn finished_builds_are_saved_with_their_phases() {
    let dir = tempfile::tempdir().unwrap();
    let mut measurements = Measurements::open(dir.path(), 5).unwrap();
    measurements.before(&submit(7), 10);
    let worker = "builder".to_owned();
    let evaluating = Action::Client(7, ClientEvent::Evaluating { worker });
    measurements.after(Vec::new(), &[evaluating], 20);
    let evaluated = WorkerMessage::Evaluated {
        build: 7,
        result: EvalResult::Failed {
            error: String::new(),
        },
    };
    let message = Event::Worker {
        id: 1,
        message: evaluated,
    };
    measurements.before(&message, 30);
    let planned = |derivations| Action::Client(7, ClientEvent::Planned { derivations });
    measurements.after(Vec::new(), &[planned(3)], 40);
    measurements.after(Vec::new(), &[planned(2)], 50);
    let outcome = Outcome::Failed {
        error: "exit 1".to_owned(),
    };
    let finished = Action::Client(7, ClientEvent::Finished { outcome });
    measurements.after(Vec::new(), &[finished], 60);
    measurements.before(&Event::ClientLeft { build: 7 }, 70);
    measurements.before(&submit(8), 80);
    measurements.before(&Event::ClientLeft { build: 8 }, 90);

    let saved = saved(dir.path(), 2);
    let expected = json!({
        "type": "build",
        "relay_started": 5,
        "build": 7,
        "priority": "on_demand",
        "submitted": 10,
        "evaluating": 20,
        "evaluated": 30,
        "planned": 40,
        "finished": 60,
        "outcome": "failed",
        "steps": 5,
    });
    assert_eq!(saved[0], expected);
    assert_eq!(saved[1]["outcome"], "cancelled");
}

#[test]
fn a_stopped_step_is_saved_as_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut measurements = Measurements::open(dir.path(), 5).unwrap();
    join(&mut measurements);
    measurements.after(vec![sent()], &[], 10);
    let stopped = Event::Worker {
        id: 1,
        message: WorkerMessage::Stopped {
            drv: DRV.to_owned(),
        },
    };
    measurements.before(&stopped, 20);
    let saved = saved(dir.path(), 1);
    assert_eq!(saved[0]["outcome"], "stopped");
    assert_eq!(saved[0]["finished"], 20);
    assert!(measurements.running.is_empty());
}

#[test]
fn steps_whose_worker_left_are_saved_as_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut measurements = Measurements::open(dir.path(), 5).unwrap();
    join(&mut measurements);
    measurements.after(vec![sent()], &[], 10);
    measurements.before(&Event::WorkerLeft { id: 1 }, 20);
    let drv = || DRV.to_owned();
    measurements.after(vec![Note::Ready(drv()), Note::Dropped(drv())], &[], 30);
    let saved = saved(dir.path(), 1);
    assert_eq!(saved[0]["outcome"], "lost");
    assert_eq!(saved[0]["worker"], "builder");
    assert_eq!(saved[0]["finished"], 20);
    assert!(measurements.running.is_empty());
    assert!(measurements.ready.is_empty());
}
