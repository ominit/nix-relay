use std::{collections::BTreeMap, path::Path};

use color_eyre::eyre::{Result, WrapErr, eyre};
use nix_relay_protocol::{BuildResult, Job, Realised, StorePath, WorkerMessage};

use crate::{
    daemon,
    drv::{Derivation, Resolved},
    jobs::Context,
    nix,
    roots::Roots,
};

impl Context {
    pub async fn build(&self, job: Job) -> BuildResult {
        let key = Roots::job_key(&job.drv);
        self.roots.protect(
            &key,
            std::iter::once(&job.drv)
                .chain(&job.fetch)
                .chain(job.outputs.values())
                .chain(job.resolve.iter().flatten().map(|realised| &realised.path)),
        );
        let result = match self.realise(&key, &job).await {
            Ok(outputs) => BuildResult::Succeeded {
                outputs,
                usage: None,
            },
            Err(error) => BuildResult::Failed {
                error: format!("{error:#}"),
            },
        };
        self.roots.release(&key);
        result
    }

    async fn realise(&self, key: &str, job: &Job) -> Result<BTreeMap<String, StorePath>> {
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

        let resolved = match &job.resolve {
            Some(realised) => self.resolve(key, &job.drv, realised).await?,
            None => None,
        };
        let target = resolved
            .as_ref()
            .map_or(&job.drv, |resolved| &resolved.path);
        let built = self.run_build(&job.drv, target).await?;
        self.roots.protect(key, built.values());
        let (outputs, realised) = match resolved {
            Some(resolved) => {
                let realised = built
                    .iter()
                    .filter(|_| !resolved.impure)
                    .map(|(output, path)| Realised {
                        drv: resolved.path.clone(),
                        output: output.clone(),
                        path: path.clone(),
                    })
                    .collect();
                (built, realised)
            }
            None if job.resolve.is_some() => (built, Vec::new()),
            None => (job.outputs.clone(), Vec::new()),
        };

        if !self.cache_host {
            let paths: Vec<StorePath> = outputs.values().cloned().collect();
            self.push(&paths, realised)
                .await
                .wrap_err("pushing outputs to the cache host")?;
        }
        Ok(outputs)
    }

    async fn resolve(
        &self,
        key: &str,
        drv: &str,
        realised: &[Realised],
    ) -> Result<Option<Resolved>> {
        let derivation = Derivation::read(Path::new(drv)).await?;
        let resolved = derivation.resolve(drv, realised)?;
        let references: Vec<&str> = resolved.references.iter().map(String::as_str).collect();
        if !references.is_empty()
            && let Err(error) = nix::output(nix::substitute(self.extra_cache(), &references)).await
        {
            tracing::warn!(%drv, "building the inputs too, because fetching them failed: {error:#}");
            return Ok(None);
        }
        self.roots.protect(key, [&resolved.path]);
        daemon::add_derivation(&resolved)
            .await
            .wrap_err_with(|| format!("adding the resolved form of {drv}"))?;
        let unknown: Vec<String> = derivation
            .outputs
            .into_keys()
            .filter(|output| !resolved.outputs.contains_key(output))
            .collect();
        daemon::forget_collected(&resolved.path, &unknown).await?;
        Ok(Some(resolved))
    }

    async fn run_build(&self, drv: &str, target: &str) -> Result<BTreeMap<String, StorePath>> {
        let mut command = nix::command("nix");
        command.args([
            "build",
            "--no-link",
            "--json",
            "--quiet",
            "--print-build-logs",
            "--max-jobs",
            "1",
            "--builders",
            "",
        ]);
        nix::use_caches(&mut command, self.extra_cache());
        if target != drv {
            command.arg("--fallback");
        }
        command.arg(format!("{target}^*"));
        let name = drv.to_owned();
        let stdout = nix::run(command, &self.out, move |line| {
            Some(WorkerMessage::BuildLog {
                drv: name.clone(),
                line,
            })
        })
        .await?;

        #[derive(serde::Deserialize)]
        struct Built {
            outputs: BTreeMap<String, StorePath>,
        }
        serde_json::from_slice::<Vec<Built>>(&stdout)
            .wrap_err("reading what nix build produced")?
            .into_iter()
            .next()
            .map(|built| built.outputs)
            .ok_or_else(|| eyre!("nix build did not report any outputs"))
    }

    fn extra_cache(&self) -> &[String] {
        if self.cache_host {
            &[]
        } else {
            std::slice::from_ref(&self.cache_url)
        }
    }
}
