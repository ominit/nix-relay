use std::fmt::Write;

use nix_relay_protocol::Priority;

use crate::{
    engine::{End, Outcome, Span},
    scenario::{Period, Scenario, Step},
};

const COLUMNS: f64 = 110.0;
const FEW_STEPS: usize = 40;

pub fn describe(scenario: &Scenario) -> String {
    let mut text = String::new();
    for (index, machine) in scenario.machines.iter().enumerate() {
        let host = if index == 0 { ", cache host" } else { "" };
        let _ = writeln!(
            text,
            "{}: {} cores, speed {:.2} ({:.2} when full), {:.0} GiB, {:.0} MiB/s{host}",
            machine.name,
            machine.cores,
            machine.speed,
            machine.speed * machine.speed_when_full,
            machine.memory,
            machine.bandwidth,
        );
    }
    for (index, build) in scenario.scored.builds.iter().enumerate() {
        let priority = match build.priority {
            Priority::Background => "background",
            Priority::OnDemand => "on demand",
        };
        let count = build.steps.len();
        let _ = writeln!(
            text,
            "build {index}: {count} steps, {priority}, at {:.0} s",
            build.at
        );
    }
    for outside in &scenario.scored.outside {
        let _ = writeln!(
            text,
            "at {:.0} s, other work on {} uses {:.1} cores",
            outside.at,
            scenario
                .machines
                .get(outside.machine)
                .map_or("", |m| m.name.as_str()),
            outside.cores
        );
    }
    for trouble in &scenario.scored.troubles {
        let _ = writeln!(text, "{trouble:?}");
    }
    text.push_str(&steps(scenario, &scenario.scored));
    text
}

fn steps(scenario: &Scenario, period: &Period) -> String {
    let mut text = String::new();
    let steps = period.steps();
    if steps.len() > FEW_STEPS {
        let _ = writeln!(text, "{} steps", steps.len());
        return text;
    }
    let _ = write!(text, "\n{:8}{:>8}{:>8}", "step", "threads", "GiB");
    for machine in &scenario.machines {
        let _ = write!(text, "{:>8}", machine.name);
    }
    let _ = writeln!(text, "  needs");
    for step in steps.iter().filter_map(|&id| scenario.steps.get(id)) {
        let _ = write!(
            text,
            "{:8}{:>8}{:>8.1}",
            step.name,
            step.width(),
            step.memory
        );
        for machine in &scenario.machines {
            let _ = write!(text, "{:>7.0}s", machine.building_alone(step));
        }
        let inputs = step.inputs.iter();
        let inputs = inputs.filter_map(|&input| scenario.steps.get(input));
        let inputs: Vec<&str> = inputs.map(|input| input.name.as_str()).collect();
        let _ = writeln!(text, "  {}", inputs.join(" "));
    }
    text
}

pub fn draw(scenario: &Scenario, title: &str, outcome: &Outcome, until: f64) -> String {
    let mut text = String::new();
    let _ = write!(text, "\n{title}: done after {:.0} s", outcome.finished);
    if !outcome.on_demand.is_empty() {
        let times = outcome.on_demand.iter().map(|time| format!("{time:.0} s"));
        let times: Vec<String> = times.collect();
        let _ = write!(text, ", on-demand builds took {}", times.join(" and "));
    }
    if outcome.idle >= 1.0 {
        let _ = write!(
            text,
            ", machines sat idle for {:.0} s with steps ready",
            outcome.idle
        );
    }
    let _ = writeln!(text);
    let mut spans: Vec<&Span> = outcome.spans.iter().collect();
    spans.sort_by(|a, b| a.from.total_cmp(&b.from));
    for (index, machine) in scenario.machines.iter().enumerate() {
        let mut lanes: Vec<(f64, String)> = Vec::new();
        for span in spans.iter().filter(|span| span.machine == index) {
            let step = scenario.steps.get(span.step);
            let block = block(span, step, until);
            let start = column(span.from, until);
            let lane = lanes.iter_mut().find(|(end, _)| *end <= span.from + 1e-6);
            if let Some((end, lane)) = lane {
                *end = span.to;
                let _ = write!(lane, "{:1$}{block}", "", start.saturating_sub(lane.len()));
            } else {
                lanes.push((span.to, format!("{:start$}{block}", "")));
            }
        }
        if lanes.is_empty() {
            lanes.push((0.0, String::new()));
        }
        for (_, lane) in lanes {
            let _ = writeln!(text, "{:>4} |{}", machine.name, lane.trim_end());
        }
    }
    text
}

fn column(time: f64, until: f64) -> usize {
    let column = (time / until * COLUMNS).round();
    usize::try_from(crate::machine::whole(column)).unwrap_or_default()
}

fn block(span: &Span, step: Option<&Step>, until: f64) -> String {
    let width = column(span.to, until).saturating_sub(column(span.from, until));
    let end = match span.end {
        End::Built => "",
        End::Failed => "!",
        End::Stopped => "x",
        End::Lost => "?",
    };
    let name = step.map_or("", |step| step.name.as_str());
    let name = name.strip_prefix("p0").unwrap_or(name);
    let mut inner = format!("{name}{end}");
    match width {
        0 => String::new(),
        1 => "|".to_owned(),
        _ => {
            inner.truncate(width - 2);
            let filled = width - 2;
            format!("[{inner:-<filled$}]")
        }
    }
}
