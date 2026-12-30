use std::{path::Path, time::Duration};

use color_eyre::eyre::{Result, WrapErr, eyre};

pub const STAT: &str = "/proc/stat";
const TICK_MILLIS: u64 = 10;
const BUSY: [usize; 6] = [0, 1, 2, 5, 6, 7];

pub fn memory() -> Result<u64> {
    meminfo("MemTotal:")
}

pub fn used_memory() -> Result<u64> {
    Ok(memory()?.saturating_sub(meminfo("MemAvailable:")?))
}

fn meminfo(name: &str) -> Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").wrap_err("reading /proc/meminfo")?;
    let kib: u64 = meminfo
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_suffix("kB"))
        .ok_or_else(|| eyre!("/proc/meminfo has no {name}"))?
        .trim()
        .parse()?;
    Ok(kib * 1024)
}

pub fn cpu_used(stat: &Path) -> Option<Duration> {
    let stat = std::fs::read_to_string(stat).ok()?;
    let ticks: Vec<u64> = stat
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .map(|ticks| ticks.parse().ok())
        .collect::<Option<_>>()?;
    let busy: u64 = BUSY
        .iter()
        .map(|&field| ticks.get(field))
        .sum::<Option<u64>>()?;
    Some(Duration::from_millis(busy * TICK_MILLIS))
}

#[cfg(test)]
mod tests;
