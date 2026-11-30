use std::{
    collections::{HashMap, HashSet},
    process::Stdio,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use color_eyre::eyre::{Result, WrapErr, bail};
use nix_relay_protocol::{
    BuildId, BuildRequest, BuildResult, EvalResult, Job, Plan, PushId, StorePath, UploadId,
    WorkerMessage, nix_string,
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

use crate::{
    nix::{self, Outbox},
    plan::{self, Locator, Planner},
    roots::Roots,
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
    pub planner: Planner,
    pub roots: Roots,
    pub pushes: Mutex<HashMap<PushId, mpsc::Sender<PushReply>>>,
    pub next_push: AtomicU64,
    pub locates: Mutex<HashMap<BuildId, oneshot::Sender<Vec<StorePath>>>>,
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
        match invalid_paths(&paths).await {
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
        self.push(paths)
            .await
            .err()
            .map(|error| format!("{error:#}"))
    }

    async fn push(&self, paths: &[String]) -> Result<()> {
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
        data: mpsc::Receiver<Vec<u8>>,
    ) -> Option<String> {
        let result = async {
            let missing = invalid_paths(paths).await?;
            let any = !missing.is_empty();
            self.out
                .send(WorkerMessage::Missing {
                    upload,
                    paths: missing,
                })
                .await?;
            if any {
                import(data).await?;
            }
            Ok::<_, color_eyre::Report>(())
        }
        .await;
        result.err().map(|error| format!("{error:#}"))
    }

    pub async fn eval(
        &self,
        build: BuildId,
        request: BuildRequest,
        upload: mpsc::Receiver<Vec<u8>>,
    ) -> EvalResult {
        let result = match request {
            BuildRequest::Flake {
                source,
                source_info,
                subdir,
                attributes,
                outputs,
                sources,
            } => {
                let expr = flake_expr(
                    &source,
                    source_info,
                    &subdir,
                    &attributes,
                    outputs.is_some(),
                );
                self.flake(build, &expr, outputs.as_deref(), &sources, upload)
                    .await
            }
        };
        match result {
            Ok(plan) => EvalResult::Planned { plan },
            Err(error) => EvalResult::Failed {
                error: format!("{error:#}"),
            },
        }
    }

    async fn flake(
        &self,
        build: BuildId,
        expr: &str,
        outputs: Option<&str>,
        sources: &[String],
        upload: mpsc::Receiver<Vec<u8>>,
    ) -> Result<Plan> {
        let key = Roots::build_key(build);
        self.roots.protect(&key, sources);
        let missing = invalid_paths(sources).await?;
        if !missing.is_empty() {
            self.out
                .send(WorkerMessage::Upload {
                    build,
                    paths: missing,
                })
                .await?;
            import(upload).await?;
        }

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
        self.roots.protect(&key, roots.iter().map(|(drv, _)| drv));
        let plan = self
            .planner
            .plan(roots, &Locate { ctx: self, build })
            .await?;

        if !self.cache_host && !plan.derivations.is_empty() {
            let derivations: Vec<String> = plan.derivations.iter().map(|d| d.drv.clone()).collect();
            self.push(&derivations)
                .await
                .wrap_err("pushing derivations to the cache host")?;
        }
        Ok(plan)
    }

    pub async fn build(&self, job: Job) -> BuildResult {
        let key = Roots::job_key(&job.drv);
        self.roots.protect(
            &key,
            std::iter::once(&job.drv)
                .chain(&job.fetch)
                .chain(&job.outputs),
        );
        let result = match self.realise(&job).await {
            Ok(()) => BuildResult::Succeeded,
            Err(error) => BuildResult::Failed {
                error: format!("{error:#}"),
            },
        };
        self.roots.release(&key);
        result
    }

    async fn realise(&self, job: &Job) -> Result<()> {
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

        let drv = job.drv.clone();
        let mut command = nix::command("nix");
        command.args([
            "build",
            "--no-link",
            "--quiet",
            "--print-build-logs",
            "--max-jobs",
            "1",
            "--builders",
            "",
        ]);
        if !self.cache_host {
            command.args([
                "--option",
                "extra-substituters",
                &self.cache_url,
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
            ]);
        }
        command.arg(format!("{}^*", job.drv));
        nix::run(command, &self.out, move |line| {
            Some(WorkerMessage::BuildLog {
                drv: drv.clone(),
                line,
            })
        })
        .await?;

        if !self.cache_host {
            self.push(&job.outputs)
                .await
                .wrap_err("pushing outputs to the cache host")?;
        }
        Ok(())
    }
}

fn flake_expr(
    source: &str,
    source_info: Map<String, Value>,
    subdir: &str,
    attributes: &[Vec<String>],
    explicit_outputs: bool,
) -> String {
    let args = json!({
        "source": source,
        "sourceInfo": source_info,
        "subdir": subdir,
        "attributes": attributes,
        "explicitOutputs": explicit_outputs,
    });
    format!(
        "({}) (builtins.fromJSON {})",
        include_str!("eval.nix"),
        nix_string(&args.to_string())
    )
}

async fn invalid_paths(paths: &[String]) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut command = nix::command("nix-store");
    command
        .args(["--check-validity", "--print-invalid"])
        .args(paths);
    Ok(nix::output(command)
        .await?
        .lines()
        .map(str::to_owned)
        .collect())
}

async fn import(mut upload: mpsc::Receiver<Vec<u8>>) -> Result<()> {
    let mut child = nix::command("nix-store")
        .arg("--import")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .wrap_err("starting nix-store --import")?;
    if let Some(mut stdin) = child.stdin.take() {
        while let Some(chunk) = upload.recv().await {
            stdin.write_all(&chunk).await?;
        }
        stdin.shutdown().await?;
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!("nix-store --import failed with {status}");
    }
    Ok(())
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
        || ((line.starts_with("these ") || line.starts_with("this "))
            && (line.ends_with(" will be built:") || line.contains(" will be fetched")))
}
