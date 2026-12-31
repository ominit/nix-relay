use std::{
    collections::BTreeMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use color_eyre::eyre::{Result, WrapErr};
use nix_relay_protocol::{BuildResult, Job, Realised, Sampled, StorePath, Usage, WorkerMessage};
use nix_relay_store::drv::{Derivation, Resolved};
use serde::Deserialize;
use tokio::{process::Command, sync::oneshot};

use crate::{daemon, jobs::Context, nix, roots::Roots, sample::Sampler};

const MOST_KILLED: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Built {
    outputs: BTreeMap<String, StorePath>,
    start_time: Option<f64>,
    cpu_user: Option<f64>,
    cpu_system: Option<f64>,
    #[serde(skip)]
    sampled: Option<Sampled>,
}

impl Built {
    fn parse(stdout: &[u8]) -> Result<Self> {
        let [built] = serde_json::from_slice::<[Self; 1]>(stdout)
            .wrap_err("reading what nix build produced")?;
        Ok(built)
    }

    fn usage(
        &self,
        fetch: Duration,
        build: Duration,
        push: Duration,
        output_size: Option<u64>,
    ) -> Option<Box<Usage>> {
        let seconds = |time: f64| Duration::try_from_secs_f64(time).ok();
        if seconds(self.start_time?)?.is_zero() {
            return None;
        }
        Some(Box::new(Usage {
            fetch,
            build,
            push,
            output_size,
            cpu_user: self.cpu_user.and_then(seconds),
            cpu_system: self.cpu_system.and_then(seconds),
            sampled: self.sampled,
        }))
    }

    async fn output_size(&self) -> Option<u64> {
        let mut command = nix::command("nix-store");
        command
            .args(["--query", "--size"])
            .args(self.outputs.values());
        let sizes = nix::output(command).await.ok()?;
        let mut lines = sizes.lines();
        let mut total = 0_u64;
        for _ in self.outputs.values() {
            total = total.checked_add(lines.next()?.parse().ok()?)?;
        }
        lines.next().is_none().then_some(total)
    }
}

struct Made {
    built: Built,
    target: Option<Target>,
    fetch: Duration,
    build: Duration,
}

struct Target {
    resolved: Resolved,
    floating: Vec<String>,
}

impl Context {
    pub fn stoppable(&self, drv: &str) -> oneshot::Receiver<()> {
        let (stop, stopped) = oneshot::channel();
        if let Ok(mut stops) = self.stops.lock() {
            stops.insert(drv.to_owned(), stop);
        }
        stopped
    }

    pub fn stop(&self, drv: &str) {
        let stop = self
            .stops
            .lock()
            .ok()
            .and_then(|mut stops| stops.remove(drv));
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
    }

    pub async fn build(&self, job: Job, stopped: oneshot::Receiver<()>) -> Option<BuildResult> {
        let key = Roots::job_key(&job.drv);
        self.roots.protect(
            &key,
            std::iter::once(&job.drv)
                .chain(&job.fetch)
                .chain(job.outputs.values())
                .chain(job.resolve.iter().flatten().map(|realised| &realised.path)),
        );
        let made = tokio::select! {
            made = self.make(&key, &job) => Some(made),
            Ok(()) = stopped => None,
        };
        let result = match made {
            Some(Ok(made)) => Some(self.share_outputs(&key, &job, made).await),
            Some(Err(error)) => Some(Err(error)),
            None => None,
        };
        self.roots.release(&key);
        if let Ok(mut stops) = self.stops.lock() {
            stops.remove(&job.drv);
        }
        result.map(|result| {
            result.unwrap_or_else(|error| BuildResult::Failed {
                error: format!("{error:#}"),
            })
        })
    }

    async fn make(&self, key: &str, job: &Job) -> Result<Made> {
        let started = Instant::now();
        if !self.cache_host {
            let mut command = nix::command("nix");
            command
                .args([
                    "copy",
                    "--from",
                    &self.cache_url,
                    "--option",
                    "narinfo-cache-negative-ttl",
                    "0",
                    &job.drv,
                ])
                .args(&job.fetch);
            nix::output(command)
                .await
                .wrap_err("fetching the derivation and its inputs from the cache")?;
        }

        let target = match &job.resolve {
            Some(realised) => self.resolve(key, &job.drv, realised).await?,
            None => None,
        };
        let build_started = Instant::now();
        let fetch = build_started.duration_since(started);
        let built = self.run_build(&job.drv, target.as_ref()).await?;
        Ok(Made {
            built,
            target,
            fetch,
            build: build_started.elapsed(),
        })
    }

    async fn share_outputs(&self, key: &str, job: &Job, made: Made) -> Result<BuildResult> {
        let Made {
            mut built,
            target,
            fetch,
            build,
        } = made;
        self.roots.protect(key, built.outputs.values());
        if job.resolve.is_none() {
            built.outputs = job.outputs.clone();
        }

        let output_size;
        let push = if self.cache_host {
            output_size = built.output_size().await;
            Duration::ZERO
        } else {
            let push_started = Instant::now();
            let realised = match target {
                Some(Target { resolved, .. }) if !resolved.impure => built
                    .outputs
                    .iter()
                    .map(|(output, path)| Realised {
                        drv: resolved.path.clone(),
                        output: output.clone(),
                        path: path.clone(),
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let paths: Vec<StorePath> = built.outputs.values().cloned().collect();
            let push = async {
                let pushed = self.push(&paths, realised).await;
                pushed.map(|()| push_started.elapsed())
            };
            let (push, size) = tokio::join!(push, built.output_size());
            output_size = size;
            push.wrap_err("pushing outputs to the cache host")?
        };
        let usage = built.usage(fetch, build, push, output_size);
        Ok(BuildResult::Succeeded {
            usage,
            outputs: built.outputs,
        })
    }

    async fn resolve(&self, key: &str, drv: &str, realised: &[Realised]) -> Result<Option<Target>> {
        let derivation = Derivation::read(Path::new(drv)).await?;
        let resolved = derivation.resolve(drv, realised)?;
        let references: Vec<&str> = resolved.references.iter().map(String::as_str).collect();
        if !references.is_empty()
            && let Err(error) = nix::output(nix::substitute(self.extra_cache(), &references)).await
        {
            if !self.fallback {
                return Err(error.wrap_err(format!("fetching the inputs of {drv}")));
            }
            tracing::warn!(%drv, "building the inputs too, because fetching them failed: {error:#}");
            return Ok(None);
        }
        self.roots.protect(key, [&resolved.path]);
        daemon::add_derivation(&resolved)
            .await
            .wrap_err_with(|| format!("adding the resolved form of {drv}"))?;
        let floating: Vec<String> = derivation
            .outputs
            .into_keys()
            .filter(|output| !resolved.outputs.contains_key(output))
            .collect();
        daemon::forget_collected(&resolved.path, &floating).await?;
        Ok(Some(Target { resolved, floating }))
    }

    async fn run_build(&self, drv: &str, resolved: Option<&Target>) -> Result<Built> {
        let target = resolved.map_or(drv, |target| &target.resolved.path);
        let mut options = vec!["--print-build-logs"];
        if let Some(Target { resolved, floating }) = resolved {
            if self.fallback {
                options.push("--fallback");
            }
            if !resolved.impure && !floating.is_empty() {
                if let Some(built) = self.substitute_floating(target, floating).await? {
                    return Ok(built);
                }
                options.extend(["--option", "substitute", "false"]);
            }
        }
        let mut tries = 1;
        loop {
            let mut command = self.nix_build(target, "1");
            command.args(&options);
            let killed = AtomicBool::new(false);
            let sampler = Sampler::start(target, self.ledger.clone());
            let ran = nix::run(command, &self.out, |line| {
                if was_killed(&line) {
                    killed.store(true, Ordering::Relaxed);
                }
                Some(WorkerMessage::BuildLog {
                    drv: drv.to_owned(),
                    line,
                })
            })
            .await;
            let sampled = sampler.finish().await;
            if ran.is_err() && killed.into_inner() && tries < MOST_KILLED {
                tracing::warn!(%drv, "building it again, because its builder was killed");
                tries += 1;
                continue;
            }
            return Ok(Built {
                sampled,
                ..Built::parse(&ran?)?
            });
        }
    }

    async fn substitute_floating(&self, drv: &str, outputs: &[String]) -> Result<Option<Built>> {
        if !self.planner.caches.has_outputs(drv, outputs).await {
            return Ok(None);
        }
        match nix::output(self.nix_build(drv, "0")).await {
            Ok(stdout) => Built::parse(stdout.as_bytes()).map(Some),
            Err(error) if !self.fallback => {
                Err(error.wrap_err(format!("fetching the outputs of {drv}")))
            }
            Err(error) => {
                tracing::warn!(%drv, "building it, because fetching its outputs failed: {error:#}");
                daemon::forget_collected(drv, outputs).await?;
                Ok(None)
            }
        }
    }

    fn nix_build(&self, drv: &str, jobs: &str) -> Command {
        let mut command = nix::command("nix");
        command.args([
            "build",
            &format!("{drv}^*"),
            "--store",
            "daemon",
            "--no-link",
            "--json",
            "--quiet",
            "--max-jobs",
            jobs,
            "--builders",
            "",
        ]);
        nix::use_caches(&mut command, self.extra_cache());
        command
    }

    pub fn extra_cache(&self) -> &[String] {
        if self.cache_host {
            &[]
        } else {
            std::slice::from_ref(&self.cache_url)
        }
    }
}

fn was_killed(line: &str) -> bool {
    line.trim_start()
        .starts_with("Reason: builder failed due to signal 9")
}

#[cfg(test)]
mod tests;
