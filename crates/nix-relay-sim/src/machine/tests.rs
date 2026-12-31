use super::*;

fn machine(cores: usize, speed_when_full: f64) -> Machine {
    Machine {
        name: "m0".to_owned(),
        cores,
        speed: 2.0,
        speed_when_full,
        memory: 8.0,
        bandwidth: 100.0,
    }
}

fn step(id: usize, stages: &[(f64, usize)], memory: f64) -> Step {
    Step {
        id,
        name: format!("s{id}"),
        inputs: Vec::new(),
        stages: stages
            .iter()
            .map(|&(work, width)| Stage { work, width })
            .collect(),
        memory,
        download: 0.0,
        output: 0.0,
    }
}

fn times(machine: &Machine, steps: &[Step], outside: f64) -> Vec<(f64, Usage)> {
    let mut state = State::new(machine, steps.len());
    state.outside_cores = outside;
    for step in steps {
        state.start(step, 3.0, 2.0, 0.0);
    }
    let mut now = 0.0;
    let mut ends = Vec::new();
    while !state.running.is_empty() {
        let next = state.next();
        state.advance(next);
        now += next;
        while let Some(run) = state.take_finished() {
            ends.push((now, run.usage(machine)));
        }
    }
    ends
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn a_step_alone_fetches_builds_each_stage_and_pushes() {
    let machine = machine(4, 0.5);
    let steps = [step(0, &[(10.0, 1), (40.0, 8)], 1.0)];
    let ends = times(&machine, &steps, 0.0);
    let [(end, usage)] = ends.as_slice() else {
        panic!("{ends:?}");
    };
    assert!(close(*end, 3.0 + 5.0 + 10.0 + 2.0), "{end}");
    assert!(close(machine.building_alone(&steps[0]), 15.0));
    assert_eq!(usage.fetch, Duration::from_secs(3));
    assert_eq!(usage.push, Duration::from_secs(2));
    assert!(close(usage.build.as_secs_f64(), 15.0));
    assert!(close(usage.cpu_user.unwrap().as_secs_f64(), 45.0));
    let sampled = usage.sampled.unwrap();
    assert_eq!(sampled.slowed, Some(Duration::ZERO));
    assert_eq!(sampled.others_percent, Some(0));
    assert_eq!(sampled.peak_millicores, 4000);
    assert_eq!(sampled.peak_memory, Some(1 << 30));
}

#[test]
fn steps_and_other_work_share_the_cores_by_how_many_they_use() {
    let machine = machine(4, 1.0);
    let steps = [step(0, &[(40.0, 4)], 1.0), step(1, &[(40.0, 4)], 1.0)];
    let ends = times(&machine, &steps, 8.0);
    for (end, usage) in &ends {
        assert!(close(*end, 3.0 + 20.0 + 2.0), "{end}");
        let sampled = usage.sampled.unwrap();
        let slowed = sampled.slowed.unwrap().as_secs_f64();
        assert!((slowed - 15.0).abs() < 0.1, "{slowed}");
        assert_eq!(sampled.others_percent, Some(75));
    }
    assert_eq!(ends.len(), 2);
}

#[test]
fn steps_that_need_more_memory_than_there_is_crawl() {
    let machine = machine(4, 1.0);
    let steps = [step(0, &[(10.0, 1)], 5.0), step(1, &[(10.0, 1)], 5.0)];
    let ends = times(&machine, &steps, 0.0);
    assert!(close(ends[0].0, 3.0 + 25.0 + 2.0), "{}", ends[0].0);
}
