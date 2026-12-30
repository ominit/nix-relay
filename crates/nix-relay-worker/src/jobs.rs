use std::{
    collections::{BTreeSet, HashMap, HashSet},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use color_eyre::eyre::{Result, WrapErr, bail};
use nix_relay_protocol::{
    BuildId, BuildRequest, DrvPath, EvalResult, Plan, PushId, Realised, StorePath, UploadId,
    WorkerMessage,
};
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, oneshot},
};

use crate::{
    daemon,
    evaluator::{Evaluation, Language},
    flake,
    nix::{self, Outbox},
    plan::{self, Locator, Planner},
    roots::Roots,
    spool,
};

const CHUNK: usize = 256 * 1024;

pub enum PushReply {
    Missing(Vec<StorePath>),
    Pushed(Option<String>),
}

pub struct Context {
    pub out: Outbox,
    pub cache_url: String,
    pub cache_host: bool,
    pub language: Language,
    pub planner: Planner,
    pub roots: Roots,
    pub pushes: Mutex<HashMap<PushId, mpsc::Sender<PushReply>>>,
    pub next_push: AtomicU64,
    pub locates: Mutex<HashMap<BuildId, oneshot::Sender<Vec<StorePath>>>>,
    pub stops: Mutex<HashMap<DrvPath, oneshot::Sender<()>>>,
}

struct Locate<'a> {
    ctx: &'a Context,
    build: BuildId,
}

impl Locator for Locate<'_> {
    fn locate(&self, paths: Vec<String>) -> impl Future<Output = Vec<String>> + Send {
        self.ctx.locate(self.build, paths)
    }
}

struct PendingPush<'a> {
    ctx: &'a Context,
    push: PushId,
    replies: mpsc::Receiver<PushReply>,
    pushed: bool,
}

impl PendingPush<'_> {
    async fn reply(&mut self) -> Result<PushReply> {
        match self.replies.recv().await {
            Some(reply) => {
                self.pushed = matches!(reply, PushReply::Pushed(_));
                Ok(reply)
            }
            None => bail!("the relay connection closed during the push"),
        }
    }
}

impl Drop for PendingPush<'_> {
    fn drop(&mut self) {
        if let Ok(mut pushes) = self.ctx.pushes.lock() {
            pushes.remove(&self.push);
        }
        if !self.pushed {
            self.ctx
                .out
                .try_send(WorkerMessage::PushDone { push: self.push });
        }
    }
}

impl Context {
    pub fn reply(&self, push: PushId, reply: PushReply) {
        let tx = self
            .pushes
            .lock()
            .ok()
            .and_then(|pushes| pushes.get(&push).cloned());
        if let Some(tx) = tx
            && tx.try_send(reply).is_err()
        {
            tracing::debug!(push, "dropped a reply for a push nobody waits on");
        }
    }

    pub fn located(&self, build: BuildId, paths: Vec<StorePath>) {
        let tx = self
            .locates
            .lock()
            .ok()
            .and_then(|mut locates| locates.remove(&build));
        if let Some(tx) = tx {
            let _ = tx.send(paths);
        }
    }

    async fn locate(&self, build: BuildId, paths: Vec<String>) -> Vec<String> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut locates) = self.locates.lock() {
            locates.insert(build, tx);
        }
        if self
            .out
            .send(WorkerMessage::Locate { build, paths })
            .await
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn have(&self, paths: Vec<String>) -> Vec<String> {
        match nix::invalid_paths(&paths).await {
            Ok(invalid) => {
                let invalid: HashSet<String> = invalid.into_iter().collect();
                paths
                    .into_iter()
                    .filter(|path| !invalid.contains(path))
                    .collect()
            }
            Err(error) => {
                tracing::warn!(%error, "checking which paths this store has failed");
                Vec::new()
            }
        }
    }

    pub async fn share(&self, paths: &[String]) -> Option<String> {
        self.push(paths, Vec::new())
            .await
            .err()
            .map(|error| format!("{error:#}"))
    }

    pub async fn push(&self, paths: &[String], realised: Vec<Realised>) -> Result<()> {
        let mut command = nix::command("nix-store");
        command.args(["--query", "--requisites"]).args(paths);
        let closure: Vec<String> = nix::output(command)
            .await?
            .lines()
            .map(str::to_owned)
            .collect();

        let push = self.next_push.fetch_add(1, Ordering::Relaxed);
        let (tx, replies) = mpsc::channel(2);
        if let Ok(mut pushes) = self.pushes.lock() {
            pushes.insert(push, tx);
        }
        let mut pending = PendingPush {
            ctx: self,
            push,
            replies,
            pushed: false,
        };

        self.out
            .send(WorkerMessage::Push {
                push,
                paths: closure,
                realised,
            })
            .await?;
        let missing = match pending.reply().await? {
            PushReply::Missing(paths) => paths,
            PushReply::Pushed(error) => return pushed(error),
        };
        if !missing.is_empty() {
            let exported = export(&self.out, push, &missing).await;
            self.out.send(WorkerMessage::PushDone { push }).await?;
            exported?;
        }
        match pending.reply().await? {
            PushReply::Pushed(error) => pushed(error),
            PushReply::Missing(_) => bail!("the relay asked twice which paths are missing"),
        }
    }

    pub async fn import_push(
        &self,
        upload: UploadId,
        paths: &[String],
        realised: &[Realised],
        data: mpsc::Receiver<Vec<u8>>,
    ) -> Option<String> {
        let result = async {
            let missing = nix::invalid_paths(paths).await?;
            let any = !missing.is_empty();
            self.out
                .send(WorkerMessage::Missing {
                    upload,
                    paths: missing,
                })
                .await?;
            if any {
                self.import(data).await?;
            }
            Ok::<_, color_eyre::Report>(())
        }
        .await;
        if result.is_ok()
            && !realised.is_empty()
            && let Err(error) = daemon::register_realisations(realised).await
        {
            tracing::warn!("recording content-addressed outputs failed: {error:#}");
        }
        result.err().map(|error| format!("{error:#}"))
    }

    pub async fn eval(
        &self,
        build: BuildId,
        request: BuildRequest,
        upload: mpsc::Receiver<Vec<u8>>,
    ) -> EvalResult {
        match self.flake(build, request, upload).await {
            Ok(plan) => EvalResult::Planned { plan },
            Err(error) => EvalResult::Failed {
                error: format!("{error:#}"),
            },
        }
    }

    pub async fn plan_dynamic(&self, drv: String, outputs: BTreeSet<String>) -> EvalResult {
        match self.planner.plan_dynamic(drv, outputs).await {
            Ok(plan) => EvalResult::Planned { plan },
            Err(error) => EvalResult::Failed {
                error: format!("{error:#}"),
            },
        }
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
        let key = Roots::build_key(build);
        self.roots.protect(&key, &sources);
        let missing = nix::invalid_paths(&sources).await?;
        if !missing.is_empty() {
            self.out
                .send(WorkerMessage::Upload {
                    build,
                    paths: missing,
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

        let locate = Locate { ctx: self, build };
        let plan = match Evaluation::run(
            &self.out,
            build,
            &self.language,
            &expr,
            outputs.as_deref(),
        )
        .await
        {
            Ok(mut evaluation) => {
                let roots = vec![(evaluation.drv.clone(), evaluation.outputs.clone())];
                let plan = self
                    .planner
                    .plan(roots, evaluation.derivations.clone(), &locate)
                    .await?;
                let drvs: Vec<DrvPath> = plan.derivations.iter().map(|d| d.drv.clone()).collect();
                self.roots.protect(&key, &drvs);
                evaluation
                    .store(&drvs)
                    .await
                    .wrap_err("adding the derivations to the store")?;
                plan
            }
            Err(error) => {
                let roots = self.evaluate_with_nix(build, &expr, outputs).await?;
                tracing::warn!("Nix evaluated what our evaluator could not: {error:#}");
                self.roots.protect(&key, roots.iter().map(|(drv, _)| drv));
                self.planner.plan(roots, Arc::default(), &locate).await?
            }
        };
        if !self.cache_host && !plan.derivations.is_empty() {
            let derivations: Vec<String> = plan.derivations.iter().map(|d| d.drv.clone()).collect();
            self.push(&derivations, Vec::new())
                .await
                .wrap_err("pushing derivations to the cache host")?;
        }
        Ok(plan)
    }

    async fn evaluate_with_nix(
        &self,
        build: BuildId,
        expr: &str,
        outputs: Option<String>,
    ) -> Result<plan::Roots> {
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
        plan::roots(&String::from_utf8_lossy(&stdout))
    }

    async fn import(&self, upload: mpsc::Receiver<Vec<u8>>) -> Result<()> {
        let mut child = nix::command("nix-store")
            .arg("--import")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .wrap_err("starting nix-store --import")?;
        if let Some(mut stdin) = child.stdin.take() {
            spool::forward(upload, &self.roots.writable_dir(), &mut stdin).await?;
        }
        let status = child.wait().await?;
        if !status.success() {
            bail!("nix-store --import failed with {status}");
        }
        Ok(())
    }
}

fn pushed(error: Option<String>) -> Result<()> {
    match error {
        Some(error) => bail!("the cache host could not import the paths: {error}"),
        None => Ok(()),
    }
}

async fn export(out: &Outbox, push: PushId, paths: &[String]) -> Result<()> {
    let mut child = nix::command("nix-store")
        .arg("--export")
        .args(paths)
        .stdout(Stdio::piped())
        .spawn()
        .wrap_err("starting nix-store --export")?;
    if let Some(mut stdout) = child.stdout.take() {
        let mut buf = vec![0; CHUNK];
        loop {
            let read = stdout.read(&mut buf).await?;
            match buf.get(..read) {
                Some(chunk) if !chunk.is_empty() => out.frame(push, chunk).await?,
                Some(_) | None => break,
            }
        }
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!("nix-store --export failed with {status}");
    }
    Ok(())
}

fn is_dry_run_summary(line: &str) -> bool {
    line.starts_with("  /nix/store/")
        || line.contains("Ignoring dynamic derivation")
        || ((line.starts_with("these ") || line.starts_with("this "))
            && (line.ends_with(" will be built:") || line.contains(" will be fetched")))
}
