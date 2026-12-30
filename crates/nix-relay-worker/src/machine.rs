use color_eyre::eyre::{Result, WrapErr, eyre};

pub fn memory() -> Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").wrap_err("reading /proc/meminfo")?;
    let kib: u64 = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:")?.strip_suffix("kB"))
        .ok_or_else(|| eyre!("/proc/meminfo has no MemTotal"))?
        .trim()
        .parse()?;
    Ok(kib * 1024)
}
