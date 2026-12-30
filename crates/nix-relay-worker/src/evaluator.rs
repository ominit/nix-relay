use std::{
    collections::{BTreeSet, HashMap},
    process::Stdio,
    sync::Arc,
};

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use nix_relay_protocol::{BuildId, DrvPath, StorePath, WorkerMessage};
use nix_relay_store::drv::Derivation;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

use self::wire::{Answer, Frame, Request};
use crate::{
    daemon,
    nix::{self, Outbox},
};

pub mod child;
mod wire;

pub type Derivations = HashMap<DrvPath, Arc<Derivation>>;

pub struct Language {
    pub system: String,
    pub pipe_operators: bool,
}

impl Language {
    pub async fn detect() -> Result<Self> {
        let experimental = nix::config("experimental-features").await?;
        Ok(Self {
            system: nix::config("system").await?,
            pipe_operators: experimental
                .split_whitespace()
                .any(|feature| feature == "pipe-operators"),
        })
    }
}

pub struct Evaluation {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub derivations: Arc<Derivations>,
    pub drv: DrvPath,
    pub outputs: BTreeSet<String>,
}

impl Evaluation {
    pub async fn run(
        out: &Outbox,
        build: BuildId,
        language: &Language,
        expr: &str,
        outputs: Option<&str>,
    ) -> Result<Self> {
        let mut child = nix::command("/proc/self/exe")
            .arg(child::COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .wrap_err("starting the evaluator")?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            bail!("the evaluator has no pipes");
        };
        let logs = {
            let out = out.clone();
            let mut lines = BufReader::new(stderr).lines();
            tokio::spawn(async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    if out
                        .send(WorkerMessage::EvalLog { build, line })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            })
        };
        send(
            &mut stdin,
            &Request::Evaluate {
                expr: expr.to_owned(),
                outputs: outputs.map(str::to_owned),
                system: language.system.clone(),
                pipe_operators: language.pipe_operators,
            },
        )
        .await?;

        let mut stdout = BufReader::new(stdout);
        let mut derivations = Derivations::new();
        loop {
            match frame(&mut stdout).await {
                Ok(Frame::Derivation { path, contents }) => {
                    let derivation = Derivation::parse(&contents)
                        .wrap_err_with(|| format!("reading {path} from the evaluator"))?;
                    derivations.insert(path, Arc::new(derivation));
                }
                Ok(Frame::Answer(Answer::Evaluated { drv, outputs })) => {
                    return Ok(Self {
                        _child: child,
                        stdin,
                        stdout,
                        derivations: Arc::new(derivations),
                        drv,
                        outputs,
                    });
                }
                Ok(Frame::Answer(Answer::Failed { error })) => bail!("{error}"),
                Ok(Frame::Data(_) | Frame::Answer(Answer::Exported)) => {
                    bail!("the evaluator sent store paths before it was asked to")
                }
                Err(error) => {
                    let status = child.wait().await?;
                    let _ = logs.await;
                    return Err(error.wrap_err(format!("the evaluator stopped with {status}")));
                }
            }
        }
    }

    pub async fn store(&mut self, drvs: impl IntoIterator<Item = &DrvPath>) -> Result<()> {
        let closure = closure(&self.derivations, drvs);
        let missing = daemon::missing_paths(closure).await?;
        if missing.is_empty() {
            return Ok(());
        }
        tracing::info!(paths = missing.len(), "adding evaluated paths to the store");
        let mut import = daemon::Import::start().await?;
        send(&mut self.stdin, &Request::Export { paths: missing }).await?;
        loop {
            match frame(&mut self.stdout).await? {
                Frame::Data(data) => import.write(&data).await?,
                Frame::Answer(Answer::Exported) => return import.finish().await,
                Frame::Answer(Answer::Failed { error }) => bail!("{error}"),
                Frame::Answer(Answer::Evaluated { .. }) | Frame::Derivation { .. } => {
                    bail!("the evaluator evaluated more than it was asked to")
                }
            }
        }
    }
}

fn closure<'a>(
    derivations: &Derivations,
    drvs: impl IntoIterator<Item = &'a DrvPath>,
) -> BTreeSet<StorePath> {
    let mut found = BTreeSet::new();
    let mut queue: Vec<DrvPath> = drvs.into_iter().cloned().collect();
    while let Some(drv) = queue.pop() {
        if let Some(derivation) = derivations.get(&drv)
            && !found.contains(&drv)
        {
            queue.extend(derivation.input_drvs.keys().cloned());
            found.extend(derivation.input_srcs.iter().cloned());
        }
        found.insert(drv);
    }
    found
}

async fn send(stdin: &mut ChildStdin, request: &Request) -> Result<()> {
    let mut frame = Vec::new();
    wire::write(&mut frame, wire::JSON, &[&serde_json::to_vec(request)?])?;
    stdin
        .write_all(&frame)
        .await
        .wrap_err("asking the evaluator")
}

async fn frame(stdout: &mut BufReader<ChildStdout>) -> Result<Frame> {
    let kind = stdout.read_u8().await?;
    let length = usize::try_from(stdout.read_u64_le().await?)?;
    let mut payload = vec![0; length];
    stdout.read_exact(&mut payload).await?;
    Frame::parse(kind, payload).ok_or_else(|| eyre!("the evaluator sent an unknown frame"))
}
