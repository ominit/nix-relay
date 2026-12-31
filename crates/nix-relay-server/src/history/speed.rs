use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use super::{Run, Runs};

const ROUNDS: usize = 10;
const ENOUGH: usize = 3;
const LEAST_CPU: Duration = Duration::from_secs(1);

pub fn speeds(runs: &Runs) -> BTreeMap<String, f64> {
    let shared: Vec<Vec<(&str, f64)>> = runs
        .values()
        .map(costs)
        .filter(|costs| costs.len() > 1)
        .collect();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for (machine, _) in shared.iter().flatten() {
        *seen.entry(machine).or_default() += 1;
    }
    let mut speeds: BTreeMap<&str, f64> = seen
        .into_iter()
        .filter(|&(_, count)| count >= ENOUGH)
        .map(|(machine, _)| (machine, 0.0))
        .collect();
    for _ in 0..ROUNDS {
        speeds = improve(&shared, &speeds);
    }
    speeds
        .into_iter()
        .map(|(machine, speed)| (machine.to_owned(), speed.exp()))
        .collect()
}

fn costs(runs: &VecDeque<Run>) -> Vec<(&str, f64)> {
    let mut quiet: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let mut logs: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for run in runs {
        if let Some(cpu) = run.cpu.filter(|cpu| *cpu >= LEAST_CPU) {
            let logs = if run.is_quiet() {
                &mut quiet
            } else {
                &mut logs
            };
            logs.entry(&run.machine)
                .or_default()
                .push(cpu.as_secs_f64().ln());
        }
    }
    logs.extend(quiet);
    logs.into_iter()
        .map(|(machine, logs)| (machine, mean(logs.into_iter())))
        .collect()
}

fn improve<'a>(
    shared: &[Vec<(&'a str, f64)>],
    speeds: &BTreeMap<&'a str, f64>,
) -> BTreeMap<&'a str, f64> {
    let mut faster: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for costs in shared {
        let work = mean(
            costs
                .iter()
                .map(|(machine, cost)| cost + speeds.get(machine).unwrap_or(&0.0)),
        );
        for (machine, cost) in costs {
            if speeds.contains_key(machine) {
                faster.entry(machine).or_default().push(work - cost);
            }
        }
    }
    let improved: BTreeMap<&str, f64> = faster
        .into_iter()
        .map(|(machine, samples)| (machine, median(samples)))
        .collect();
    let average = mean(improved.values().copied());
    improved
        .into_iter()
        .map(|(machine, speed)| (machine, speed - average))
        .collect()
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len() as f64;
    values.sum::<f64>() / count
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len().saturating_sub(1);
    mean(
        [middle / 2, middle.div_ceil(2)]
            .into_iter()
            .map(|index| values.get(index).copied().unwrap_or_default()),
    )
}

#[cfg(test)]
mod tests;
