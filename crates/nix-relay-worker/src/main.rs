use std::{io::IsTerminal, path::PathBuf, time::Duration};

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr, eyre};
use nix_relay_protocol::{WorkerInfo, hostname, machine_id};
use tracing_subscriber::EnvFilter;

use nix_relay_worker::{
    evaluator::child,
    nix,
    session::{self, Settings},
};

#[derive(Parser)]
#[command(
    version,
    about = "Worker that builds Nix derivations handed out by a nix-relay server"
)]
struct Args {
    #[arg(long)]
    relay: String,
    #[arg(long)]
    gc_roots: Option<PathBuf>,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == child::COMMAND)
    {
        return child::run();
    }
    work()
}

#[tokio::main]
async fn work() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let args = Args::parse();

    let name = hostname().wrap_err("reading the hostname")?;
    let settings = Settings {
        relay: args.relay,
        gc_roots: args
            .gc_roots
            .unwrap_or_else(|| PathBuf::from("/nix/var/nix/gcroots/nix-relay").join(&name)),
        info: WorkerInfo {
            name,
            machine: machine_id().wrap_err("reading /etc/machine-id")?,
            systems: systems().await?,
            features: features().await?,
            jobs: default_jobs().await,
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            memory: memory().wrap_err("reading /proc/meminfo")?,
        },
    };

    let mut backoff = Duration::from_secs(1);
    loop {
        let started = tokio::time::Instant::now();
        match session::run(&settings).await {
            Ok(()) => tracing::warn!("relay closed the connection"),
            Err(error) => tracing::warn!("{error:#}"),
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tracing::info!(seconds = backoff.as_secs(), "reconnecting");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn features() -> Result<Vec<String>> {
    let config = nix::config("system-features").await?;
    let mut features: Vec<String> = config.split_whitespace().map(str::to_owned).collect();
    let experimental = nix::config("experimental-features").await?;
    for feature in [
        "ca-derivations",
        "dynamic-derivations",
        "impure-derivations",
        "recursive-nix",
    ] {
        if experimental.split_whitespace().any(|f| f == feature)
            && !features.iter().any(|f| f == feature)
        {
            features.push(feature.to_owned());
        }
    }
    Ok(features)
}

async fn systems() -> Result<Vec<String>> {
    let mut systems = vec![nix::config("system").await?];
    for extra in nix::config("extra-platforms").await?.split_whitespace() {
        if !systems.iter().any(|s| s == extra) {
            systems.push(extra.to_owned());
        }
    }
    Ok(systems)
}

fn memory() -> Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo")?;
    let kib: u64 = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:")?.strip_suffix("kB"))
        .ok_or_else(|| eyre!("no MemTotal"))?
        .trim()
        .parse()?;
    Ok(kib * 1024)
}

async fn default_jobs() -> usize {
    match nix::config("max-jobs")
        .await
        .map(|jobs| jobs.parse::<usize>())
    {
        Ok(Ok(jobs)) if jobs > 0 => jobs,
        Ok(Ok(_) | Err(_)) | Err(_) => std::thread::available_parallelism().map_or(1, usize::from),
    }
}
