use super::*;

const TICK: f64 = 0.001;

#[derive(Clone)]
pub(in crate::scheduler) struct Step {
    name: String,
    inputs: Vec<String>,
    work: f64,
    width: usize,
}

pub(in crate::scheduler) struct Machine {
    pub name: &'static str,
    pub cores: usize,
    pub speed: f64,
}

struct Running {
    worker: WorkerId,
    drv: DrvPath,
    width: f64,
    left: f64,
}

const POOL: [Machine; 3] = [
    Machine {
        name: "cache",
        cores: 12,
        speed: 1.0,
    },
    Machine {
        name: "same",
        cores: 12,
        speed: 1.0,
    },
    Machine {
        name: "slow",
        cores: 6,
        speed: 0.5,
    },
];

impl Machine {
    fn alone(&self, step: &Step) -> f64 {
        step.work / (step.width.min(self.cores) as f64 * self.speed)
    }
}

pub(in crate::scheduler) fn learned(machines: &[Machine], steps: &[Step]) -> History {
    let mut history = History::default();
    for step in steps {
        for machine in machines {
            let usage = Usage {
                build: Duration::from_secs_f64(machine.alone(step)),
                cpu_user: Some(Duration::from_secs_f64(step.work / machine.speed)),
                ..usage(0, 0)
            };
            history.record(&path(&step.name), machine.name, &usage);
        }
    }
    history
}

pub(in crate::scheduler) fn time_to_build(machines: &[Machine], steps: &[Step]) -> f64 {
    let mut s = scheduler_with(learned(machines, steps));
    for (id, machine) in (1..).zip(machines) {
        s.add_worker(id, info(machine.name, machine.cores));
    }
    let by_drv: HashMap<DrvPath, &Step> = steps.iter().map(|s| (path(&s.name), s)).collect();
    let derivations = steps.iter().map(|step| {
        let inputs: Vec<&str> = step.inputs.iter().map(String::as_str).collect();
        drv(&step.name, &inputs)
    });
    let w = evaluating(&mut s, 1);
    let mut started = jobs(&s.evaluated(w, 1, planned(derivations.collect())));
    let mut running: Vec<Running> = Vec::new();
    let (mut now, mut built) = (0.0, 0);
    loop {
        running.extend(started.drain(..).map(|(worker, drv)| {
            let step = by_drv[&drv];
            Running {
                worker,
                width: step.width as f64,
                left: step.work,
                drv,
            }
        }));
        let rate = |step: &Running| {
            let machine = &machines[usize::try_from(step.worker).unwrap() - 1];
            let beside = running.iter().filter(|other| other.worker == step.worker);
            let load: f64 = beside.map(|other| other.width).sum();
            step.width * (machine.cores as f64 / load).min(1.0) * machine.speed
        };
        let rates: Vec<f64> = running.iter().map(rate).collect();
        let Some(passed) = running
            .iter()
            .zip(&rates)
            .map(|(step, rate)| step.left / rate)
            .min_by(f64::total_cmp)
        else {
            assert_eq!(built, steps.len());
            return now;
        };
        now += passed;
        for (step, rate) in running.iter_mut().zip(rates) {
            step.left -= passed * rate;
        }
        s.set_time(Duration::from_secs_f64(now));
        for done in running.extract_if(.., |step| step.left < TICK) {
            built += 1;
            let result = succeeded(done.drv.trim_start_matches("/nix/store/"));
            started.extend(jobs(&s.built(done.worker, &done.drv, result)));
        }
    }
}

pub(in crate::scheduler) fn step(name: &str, work: f64, width: usize) -> Step {
    Step {
        name: name.to_owned(),
        inputs: Vec::new(),
        work,
        width,
    }
}

fn random_steps(seed: u64, count: usize) -> Vec<Step> {
    let mut random = random::Random(seed);
    let mut steps: Vec<Step> = Vec::new();
    for index in 0..count {
        let seconds = 2.0_f64.powf(random.below(80) as f64 / 10.0);
        let width = [1, 1, 1, 1, 2, 4, 8, 12][random.below(8)];
        let inputs: BTreeSet<usize> = (0..random.below(4).min(index))
            .map(|_| random.below(index))
            .collect();
        steps.push(Step {
            inputs: inputs.iter().map(|&input| format!("s{input}")).collect(),
            ..step(&format!("s{index}"), seconds * width as f64, width)
        });
    }
    steps
}

fn shortest_possible(machines: &[Machine], steps: &[Step]) -> f64 {
    let alone = |step| machines.iter().map(move |machine| machine.alone(step));
    let mut ends: HashMap<&str, f64> = HashMap::new();
    for step in steps {
        let start = step.inputs.iter().map(|input| ends[input.as_str()]);
        let start = start.fold(0.0, f64::max);
        ends.insert(&step.name, start + alone(step).fold(f64::MAX, f64::min));
    }
    let longest = ends.into_values().fold(0.0, f64::max);
    let work: f64 = steps.iter().map(|step| step.work).sum();
    let power: f64 = machines.iter().map(|m| m.cores as f64 * m.speed).sum();
    longest.max(work / power)
}

#[test]
fn builds_take_little_longer_than_they_must() {
    let (mut took, mut possible) = (0.0, 0.0);
    for seed in 1..=30 {
        let steps = random_steps(seed, 40);
        took += time_to_build(&POOL, &steps);
        possible += shortest_possible(&POOL, &steps);
    }
    assert!(took < possible * 1.08, "{took} instead of {possible}");
}
