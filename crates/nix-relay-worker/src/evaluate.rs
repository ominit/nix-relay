use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use color_eyre::eyre::{Result, WrapErr, eyre};
use nix_relay_protocol::{
    BuildId, BuildRequest, DrvPath, EvalResult, Plan, PlannedOutput, StorePath, WorkerMessage,
};
use tokio::sync::{mpsc, oneshot};

use crate::{
    daemon,
    evaluator::{Derivations, Evaluation, Output, Step},
    flake,
    jobs::Context,
    nix,
    plan::{self, Known, Locator},
    roots::Roots,
};

struct Locate<'a> {
    ctx: &'a Context,
    build: BuildId,
}

impl Locator for Locate<'_> {
    fn locate(&self, paths: Vec<String>) -> impl Future<Output = Vec<String>> + Send {
        self.ctx.locate(self.build, paths)
    }
}

enum Making {
    Known(BTreeMap<String, PlannedOutput>),
    Needed(oneshot::Receiver<BTreeMap<String, StorePath>>),
}

impl Context {
    pub async fn eval(
        &self,
        build: BuildId,
        request: BuildRequest,
        upload: mpsc::Receiver<Vec<u8>>,
    ) -> EvalResult {
        result(self.flake(build, request, upload).await)
    }

    pub async fn plan_dynamic(&self, drv: String, outputs: BTreeSet<String>) -> EvalResult {
        result(self.planner.plan_dynamic(drv, outputs).await)
    }

    async fn flake(
        &self,
        build: BuildId,
        request: BuildRequest,
        upload: mpsc::Receiver<Vec<u8>>,
    ) -> Result<Plan> {
        let BuildRequest::Flake {
            source,
            source_info,
            subdir,
            attributes,
            outputs,
            sources,
        } = request;
        self.roots.protect(&Roots::build_key(build), &sources);
        let missing = daemon::missing_paths(sources.iter().cloned().collect()).await?;
        if !missing.is_empty() {
            self.out
                .send(WorkerMessage::Upload {
                    build,
                    paths: missing.into_iter().collect(),
                })
                .await?;
            self.import(upload).await?;
        }
        let stored = flake::stored_inputs(&source, &subdir, &sources).await?;
        let expr = flake::expr(
            &source,
            &source_info,
            &subdir,
            &attributes,
            outputs.is_some(),
            &stored,
        );
        match self.evaluate(build, &expr, outputs.as_deref()).await {
            Ok(plan) => Ok(plan),
            Err(error) if !self.fallback => Err(error),
            Err(error) => {
                tracing::info!(build, "evaluating with Nix instead: {error:#}");
                let plan = self
                    .evaluate_with_nix(build, &expr, outputs.as_deref())
                    .await?;
                tracing::warn!(build, "Nix evaluated what our evaluator could not");
                Ok(plan)
            }
        }
    }

    async fn evaluate(&self, build: BuildId, expr: &str, outputs: Option<&str>) -> Result<Plan> {
        let started = Instant::now();
        let mut evaluation =
            Evaluation::start(&self.out, build, &self.language, expr, outputs).await?;
        loop {
            match evaluation.next().await? {
                Step::Realise { outputs } => {
                    let paths = self
                        .realise(build, &mut evaluation, outputs)
                        .await
                        .wrap_err("building what the evaluation imports")?;
                    evaluation.realised(paths).await?;
                }
                Step::Evaluated { drv, outputs } => {
                    tracing::info!(build, time = ?started.elapsed(), "evaluated");
                    return self
                        .plan_evaluated(build, &mut evaluation, drv, outputs)
                        .await;
                }
            }
        }
    }

    async fn plan_evaluated(
        &self,
        build: BuildId,
        evaluation: &mut Evaluation,
        drv: DrvPath,
        outputs: BTreeSet<String>,
    ) -> Result<Plan> {
        let started = Instant::now();
        let known = self.known(evaluation.derivations()).await?;
        let plan = self
            .planner
            .plan(vec![(drv, outputs)], known, &Locate { ctx: self, build })
            .await?;
        let planned = Instant::now();
        let drvs: Vec<DrvPath> = plan.derivations.iter().map(|d| d.drv.clone()).collect();
        self.roots.protect(&Roots::build_key(build), &drvs);
        evaluation
            .store(&drvs)
            .await
            .wrap_err("adding the derivations to the store")?;
        self.push_derivations(&drvs).await?;
        tracing::info!(
            build,
            known = evaluation.derivations().len(),
            missing = drvs.len(),
            plan = ?planned.duration_since(started),
            store = ?planned.elapsed(),
            "planned"
        );
        Ok(plan)
    }

    async fn known(&self, derivations: Arc<Derivations>) -> Result<Known> {
        if !self.cache_host {
            return Ok(Known {
                derivations,
                stored: Arc::default(),
            });
        }
        let outputs: BTreeSet<StorePath> = derivations
            .values()
            .flat_map(|derivation| derivation.static_outputs().into_values())
            .collect();
        let missing = daemon::missing_paths(outputs.clone()).await?;
        Ok(Known {
            derivations,
            stored: Arc::new(outputs.difference(&missing).cloned().collect()),
        })
    }

    async fn realise(
        &self,
        build: BuildId,
        evaluation: &mut Evaluation,
        outputs: Vec<Output>,
    ) -> Result<Vec<StorePath>> {
        let mut wanted: BTreeMap<DrvPath, BTreeSet<String>> = BTreeMap::new();
        for Output { drv, name } in &outputs {
            wanted.entry(drv.clone()).or_default().insert(name.clone());
        }
        let mut making = BTreeMap::new();
        for (drv, names) in wanted {
            let plan = self
                .plan_evaluated(build, evaluation, drv.clone(), names)
                .await?;
            making.insert(drv, self.make_needed(build, plan).await?);
        }
        let mut made = BTreeMap::new();
        for (drv, making) in making {
            let outputs = match making {
                Making::Known(outputs) => outputs
                    .into_iter()
                    .filter_map(|(name, output)| Some((name, output.path?)))
                    .collect(),
                Making::Needed(outputs) => outputs
                    .await
                    .wrap_err("the build was cancelled before its evaluation finished")?,
            };
            made.insert(drv, outputs);
        }
        let paths = outputs
            .iter()
            .map(|Output { drv, name }| {
                made.get(drv)
                    .and_then(|outputs| outputs.get(name))
                    .cloned()
                    .ok_or_else(|| eyre!("{drv} did not produce its output {name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        self.roots.protect(&Roots::build_key(build), &paths);
        let missing = daemon::missing_paths(paths.iter().cloned().collect()).await?;
        if !missing.is_empty() {
            let missing: Vec<&str> = missing.iter().map(String::as_str).collect();
            nix::output(nix::substitute(self.extra_cache(), &missing))
                .await
                .wrap_err("fetching the outputs")?;
        }
        Ok(paths)
    }

    async fn make_needed(&self, build: BuildId, plan: Plan) -> Result<Making> {
        if plan.derivations.is_empty() {
            return Ok(Making::Known(plan.outputs));
        }
        let need = self.next_need.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut needs) = self.needs.lock() {
            needs.insert(need, tx);
        }
        self.out
            .send(WorkerMessage::Need { build, need, plan })
            .await?;
        Ok(Making::Needed(rx))
    }

    async fn evaluate_with_nix(
        &self,
        build: BuildId,
        expr: &str,
        outputs: Option<&str>,
    ) -> Result<Plan> {
        let mut command = nix::command("nix");
        command.args([
            "build",
            "--dry-run",
            "--json",
            "--quiet",
            "--option",
            "substitute",
            "false",
            "--expr",
            expr,
        ]);
        if let Some(outputs) = outputs {
            command.arg(format!("^{outputs}"));
        }
        let stdout = nix::run(command, &self.out, |line| {
            (!is_dry_run_summary(&line)).then_some(WorkerMessage::EvalLog { build, line })
        })
        .await?;
        let roots = plan::roots(&String::from_utf8_lossy(&stdout))?;
        self.roots
            .protect(&Roots::build_key(build), roots.iter().map(|(drv, _)| drv));
        let plan = self
            .planner
            .plan(roots, Known::default(), &Locate { ctx: self, build })
            .await?;
        let drvs: Vec<DrvPath> = plan.derivations.iter().map(|d| d.drv.clone()).collect();
        self.push_derivations(&drvs).await?;
        Ok(plan)
    }

    async fn push_derivations(&self, drvs: &[DrvPath]) -> Result<()> {
        if self.cache_host || drvs.is_empty() {
            return Ok(());
        }
        self.push(drvs, Vec::new())
            .await
            .wrap_err("pushing derivations to the cache host")
    }
}

fn result(plan: Result<Plan>) -> EvalResult {
    match plan {
        Ok(plan) => EvalResult::Planned { plan },
        Err(error) => EvalResult::Failed {
            error: format!("{error:#}"),
        },
    }
}

fn is_dry_run_summary(line: &str) -> bool {
    line.starts_with("  /nix/store/")
        || line.contains("Ignoring dynamic derivation")
        || ((line.starts_with("these ") || line.starts_with("this "))
            && (line.ends_with(" will be built:") || line.contains(" will be fetched")))
}
