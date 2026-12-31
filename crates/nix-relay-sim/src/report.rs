use std::{
    collections::BTreeMap,
    fmt::Write,
    hash::{DefaultHasher, Hash, Hasher},
};

use nix_relay_protocol::Priority;
use serde::{Deserialize, Serialize};

use crate::{
    judge::{Fault, Verdict},
    scenario::Scenario,
};

const WORST: usize = 8;
const SAME: f64 = 0.001;

pub type Results = BTreeMap<u64, Row>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    scenario: u64,
    shape: String,
    machines: usize,
    steps: usize,
    kinds: Vec<String>,
    learned: f64,
    knowing: f64,
    best: Option<f64>,
}

impl Row {
    pub fn new(scenario: &Scenario, verdict: &Verdict) -> Self {
        let mut hasher = DefaultHasher::new();
        format!("{scenario:?}").hash(&mut hasher);
        Self {
            scenario: hasher.finish(),
            shape: scenario.shape.name().to_owned(),
            machines: scenario.machines.len(),
            steps: scenario.scored.steps().len(),
            kinds: kinds(scenario),
            learned: verdict.learned.cost,
            knowing: verdict.knowing.cost,
            best: verdict.best.as_ref().map(|best| best.cost),
        }
    }

    fn lost(&self, fault: Fault) -> Option<f64> {
        let (took, possible) = match fault {
            Fault::Estimates => (self.learned, self.knowing),
            Fault::Algorithm => (self.knowing, self.best?),
        };
        (possible > 0.0).then_some(took / possible - 1.0)
    }
}

pub fn summary(results: &Results) -> String {
    let mut text = format!(
        "{:20}{:>11}{:>11}{:>11}{:>11}\n",
        "time lost to", "average", "middle", "worst 10%", "worst"
    );
    for (name, fault) in [
        ("the algorithm", Fault::Algorithm),
        ("wrong estimates", Fault::Estimates),
    ] {
        let losses = results.values().filter_map(|row| row.lost(fault));
        let losses: Vec<f64> = losses.collect();
        if !losses.is_empty() {
            text.push_str(&line(name, losses));
        }
    }
    for (title, fault) in [
        ("Most lost to the algorithm", Fault::Algorithm),
        ("Most lost to wrong estimates", Fault::Estimates),
    ] {
        let rows = results.iter();
        let mut worst: Vec<(f64, u64, &Row)> = rows
            .filter_map(|(&seed, row)| Some((row.lost(fault)?, seed, row)))
            .collect();
        if worst.is_empty() {
            continue;
        }
        worst.sort_by(|a, b| b.0.total_cmp(&a.0));
        let _ = writeln!(text, "\n{title}");
        for (lost, seed, row) in worst.into_iter().take(WORST) {
            let _ = writeln!(
                text,
                "  seed {seed:<6} {:>+7.1}%  {:7} {:>3} steps on {}",
                lost * 100.0,
                row.shape,
                row.steps,
                machines(row.machines)
            );
        }
    }
    text.push_str(&groups(results));
    text
}

fn line(name: &str, mut losses: Vec<f64>) -> String {
    losses.sort_by(f64::total_cmp);
    let count = losses.len();
    let at = |index: usize| losses.get(index).copied().unwrap_or_default() * 100.0;
    let average = losses.iter().sum::<f64>() / count.max(1) as f64 * 100.0;
    format!(
        "{name:20}{average:>+10.1}%{:>+10.1}%{:>+10.1}%{:>+10.1}%\n",
        at(count / 2),
        at(count * 9 / 10),
        at(count.saturating_sub(1))
    )
}

fn kinds(scenario: &Scenario) -> Vec<String> {
    let builds = &scenario.scored.builds;
    let on_demand = builds.iter().filter(|b| b.priority == Priority::OnDemand);
    let arrival = match builds.as_slice() {
        [_] => "one build",
        _ if builds.iter().all(|build| build.at == 0.0) => "builds at once",
        _ => "builds over time",
    };
    let mut kinds = vec![
        scenario.shape.name().to_owned(),
        machines(scenario.machines.len()),
        arrival.to_owned(),
    ];
    if on_demand.count() > 1 {
        kinds.push("rival on-demand".to_owned());
    }
    if !scenario.scored.outside.is_empty() {
        kinds.push("other work".to_owned());
    }
    kinds
}

fn machines(count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} machine{plural}")
}

fn groups(results: &Results) -> String {
    let mut groups: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in results.values() {
        for kind in &row.kinds {
            groups.entry(kind).or_default().push(row);
        }
    }
    let mut text = format!(
        "\n{:20}{:>9}{:>12}{:>12}\n",
        "average by kind", "runs", "algorithm", "estimates"
    );
    for (name, rows) in groups {
        let average = |fault| {
            let losses: Vec<f64> = rows.iter().filter_map(|row| row.lost(fault)).collect();
            losses.iter().sum::<f64>() / losses.len().max(1) as f64 * 100.0
        };
        let _ = writeln!(
            text,
            "{name:20}{:>9}{:>+11.1}%{:>+11.1}%",
            rows.len(),
            average(Fault::Algorithm),
            average(Fault::Estimates)
        );
    }
    text
}

pub fn compare(before: &Results, now: &Results) -> String {
    let both: Vec<(u64, &Row, &Row)> = now
        .iter()
        .filter_map(|(&seed, row)| Some((seed, before.get(&seed)?, row)))
        .filter(|(_, before, now)| before.scenario == now.scenario)
        .collect();
    let mut text = format!(
        "\nSince the saved run, on {} shared scenarios\n",
        both.len()
    );
    for (name, cost) in [
        ("learned history", (|row| row.learned) as fn(&Row) -> f64),
        ("perfect knowledge", |row| row.knowing),
    ] {
        let mut changes: Vec<(f64, u64)> = both
            .iter()
            .filter(|(_, before, _)| cost(before) > 0.0)
            .map(|&(seed, before, now)| (cost(now) / cost(before) - 1.0, seed))
            .collect();
        changes.sort_by(|a, b| a.0.total_cmp(&b.0));
        let average = changes.iter().map(|(change, _)| change).sum::<f64>();
        let average = average / changes.len().max(1) as f64 * 100.0;
        let faster = changes.iter().filter(|(change, _)| *change < -SAME).count();
        let slower = changes.iter().filter(|(change, _)| *change > SAME).count();
        let _ = writeln!(
            text,
            "  {name}: builds take {average:+.2}%, {faster} faster, {slower} slower"
        );
        for (change, seed) in changes.iter().rev().take(3).filter(|(c, _)| *c > SAME) {
            let _ = writeln!(text, "    seed {seed} {:+.1}%", change * 100.0);
        }
    }
    text
}
