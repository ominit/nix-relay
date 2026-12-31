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
pub use self::wire::{Language, Output};
use crate::{
    daemon,
    nix::{self, Outbox},
};

mod answers;
pub mod child;
mod wire;

pub type Derivations = HashMap<DrvPath, Arc<Derivation>>;

pub enum Step {
    Evaluated {
        drv: DrvPath,
        outputs: BTreeSet<String>,
    },
    Realise {
        outputs: Vec<Output>,
    },
}

pub struct Evaluation {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    derivations: Arc<Derivations>,
}

impl Language {
    pub async fn detect() -> Result<Self> {
        let experimental = nix::config("experimental-features").await?;
        Ok(Self {
            system: nix::config("system").await?,
            pipe_operators: experimental
                .split_whitespace()
                .any(|feature| feature == "pipe-operators"),
            import_from_derivation: nix::config("allow-import-from-derivation").await? == "true",
        })
    }
}

impl Evaluation {
    pub async fn start(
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
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            bail!("the evaluator has no pipes");
        };
        let out = out.clone();
        let mut lines = BufReader::new(stderr).lines();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let log = WorkerMessage::EvalLog { build, line };
                if out.send(log).await.is_err() {
                    return;
                }
            }
        });
        let mut evaluation = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            derivations: Arc::default(),
        };
        evaluation
            .ask(&Request::Evaluate {
                expr: expr.to_owned(),
                outputs: outputs.map(str::to_owned),
                language: language.clone(),
            })
            .await?;
        Ok(evaluation)
    }

    pub fn derivations(&self) -> Arc<Derivations> {
        self.derivations.clone()
    }

    pub async fn next(&mut self) -> Result<Step> {
        loop {
            match self.frame().await? {
                Frame::Derivation { path, contents } => {
                    let derivation = Derivation::parse(&contents)
                        .wrap_err_with(|| format!("reading {path} from the evaluator"))?;
                    Arc::make_mut(&mut self.derivations).insert(path, Arc::new(derivation));
                }
                Frame::Answer(Answer::Evaluated { drv, outputs }) => {
                    return Ok(Step::Evaluated { drv, outputs });
                }
                Frame::Answer(Answer::Realise { outputs }) => return Ok(Step::Realise { outputs }),
                Frame::Answer(Answer::Failed { error }) => bail!("{error}"),
                Frame::Answer(Answer::Closure { .. } | Answer::Exported) | Frame::Data(_) => {
                    bail!("the evaluator answered something it was not asked")
                }
            }
        }
    }

    pub async fn realised(&mut self, paths: Vec<StorePath>) -> Result<()> {
        self.ask(&Request::Realised { paths }).await
    }

    pub async fn store(&mut self, drvs: &[DrvPath]) -> Result<()> {
        if drvs.is_empty() {
            return Ok(());
        }
        self.ask(&Request::Closure {
            paths: drvs.to_vec(),
        })
        .await?;
        let Frame::Answer(Answer::Closure { paths }) = self.frame().await? else {
            bail!("the evaluator did not say what its derivations need");
        };
        let missing = daemon::missing_paths(paths).await?;
        if missing.is_empty() {
            return Ok(());
        }
        tracing::info!(paths = missing.len(), "adding evaluated paths to the store");
        let mut import = daemon::Import::start().await?;
        self.ask(&Request::Export { paths: missing }).await?;
        loop {
            match self.frame().await? {
                Frame::Data(data) => import.write(&data).await?,
                Frame::Answer(Answer::Exported) => return import.finish().await,
                Frame::Answer(Answer::Failed { error }) => bail!("{error}"),
                Frame::Answer(
                    Answer::Evaluated { .. } | Answer::Realise { .. } | Answer::Closure { .. },
                )
                | Frame::Derivation { .. } => {
                    bail!("the evaluator answered something it was not asked")
                }
            }
        }
    }

    async fn ask(&mut self, request: &Request) -> Result<()> {
        let mut frame = Vec::new();
        wire::write(&mut frame, wire::JSON, &[&serde_json::to_vec(request)?])?;
        self.stdin
            .write_all(&frame)
            .await
            .wrap_err("asking the evaluator")
    }

    async fn frame(&mut self) -> Result<Frame> {
        match read_frame(&mut self.stdout).await {
            Ok((kind, payload)) => Frame::parse(kind, payload)
                .ok_or_else(|| eyre!("the evaluator sent an unknown frame")),
            Err(error) => {
                let status = self.child.wait().await?;
                Err(error.wrap_err(format!("the evaluator stopped with {status}")))
            }
        }
    }
}

async fn read_frame(stdout: &mut BufReader<ChildStdout>) -> Result<(u8, Vec<u8>)> {
    let kind = stdout.read_u8().await?;
    let length = usize::try_from(stdout.read_u64_le().await?)?;
    let mut payload = vec![0; length];
    stdout.read_exact(&mut payload).await?;
    Ok((kind, payload))
}
