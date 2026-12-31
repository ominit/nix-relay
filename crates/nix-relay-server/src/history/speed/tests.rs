use super::*;

fn add(runs: &mut Runs, name: &str, machine: &str, cpu: f64) {
    runs.entry(name.to_owned()).or_default().push_back(Run {
        recipe: name.to_owned(),
        machine: machine.to_owned(),
        transfer: Duration::ZERO,
        build: Duration::from_secs(1),
        cpu: Some(Duration::from_secs_f64(cpu)),
        slowed: None,
        others_percent: None,
        memory: None,
    });
}

#[test]
fn runs_on_a_busy_machine_do_not_make_it_look_slow() {
    let mut runs = Runs::new();
    for name in ["a", "b", "c"] {
        add(&mut runs, name, "m", 10.0);
        add(&mut runs, name, "other", 10.0);
        add(&mut runs, name, "m", 17.0);
        let kept = runs.get_mut(name).unwrap();
        for (run, others) in kept.iter_mut().zip([5, 5, 80]) {
            run.others_percent = Some(others);
        }
    }
    assert!((ratio(&runs, "m", "other") - 1.0).abs() < 1e-6);
}

fn ratio(runs: &Runs, machine: &str, other: &str) -> f64 {
    let speeds = speeds(runs);
    speeds[machine] / speeds[other]
}

#[test]
fn a_machine_that_needs_twice_the_cpu_time_is_half_as_fast() {
    let mut runs = Runs::new();
    for (name, cpu) in [("a", 1.0), ("b", 50.0), ("c", 700.0)] {
        add(&mut runs, name, "fast", cpu);
        add(&mut runs, name, "slow", cpu * 2.0);
    }
    assert!((ratio(&runs, "fast", "slow") - 2.0).abs() < 1e-6);
    let speeds = speeds(&runs);
    assert!((speeds["fast"] * speeds["slow"] - 1.0).abs() < 1e-6);
}

#[test]
fn machines_that_share_no_derivation_compare_through_a_third() {
    let mut runs = Runs::new();
    for name in ["a", "b", "c", "d", "e"] {
        add(&mut runs, name, "fast", 10.0);
        add(&mut runs, name, "middle", 20.0);
    }
    for name in ["f", "g", "h", "i", "j"] {
        add(&mut runs, name, "middle", 20.0);
        add(&mut runs, name, "slow", 40.0);
    }
    let ratio = ratio(&runs, "fast", "slow");
    assert!((ratio - 4.0).abs() < 0.05, "{ratio}");
}

#[test]
fn one_odd_sample_changes_nothing() {
    let mut runs = Runs::new();
    for name in ["a", "b", "c", "d", "e"] {
        add(&mut runs, name, "m", 10.0);
        add(&mut runs, name, "other", 10.0);
    }
    add(&mut runs, "odd", "m", 1.0);
    add(&mut runs, "odd", "other", 1000.0);
    assert!((ratio(&runs, "m", "other") - 1.0).abs() < 1e-6);
}

#[test]
fn a_machine_with_little_to_compare_has_no_speed_yet() {
    let mut runs = Runs::new();
    for name in ["a", "b"] {
        add(&mut runs, name, "m", 1.0);
        add(&mut runs, name, "other", 100.0);
    }
    for name in ["c", "d", "e"] {
        add(&mut runs, name, "m", 1.0);
    }
    assert!(speeds(&runs).is_empty());
}

#[test]
fn tiny_steps_say_nothing_about_a_machines_speed() {
    let mut runs = Runs::new();
    for name in ["a", "b", "c", "d", "e"] {
        add(&mut runs, name, "m", 0.01);
        add(&mut runs, name, "other", 0.02);
    }
    assert!(speeds(&runs).is_empty());
    for name in ["f", "g", "h"] {
        add(&mut runs, name, "m", 10.0);
        add(&mut runs, name, "other", 10.0);
    }
    assert!((ratio(&runs, "m", "other") - 1.0).abs() < 1e-6);
}
