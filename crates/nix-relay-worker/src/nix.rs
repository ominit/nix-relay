use std::process::Stdio;

use color_eyre::eyre::{Result, WrapErr, bail};
use nix_relay_protocol::{WorkerMessage, encode_frame};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
    sync::mpsc,
};

#[derive(Debug)]
pub enum Outgoing {
    Message(WorkerMessage),
    Frame(Vec<u8>),
}

#[derive(Clone)]
pub struct Outbox(mpsc::Sender<Outgoing>);

impl Outbox {
    pub const fn new(tx: mpsc::Sender<Outgoing>) -> Self {
        Self(tx)
    }

    pub async fn send(&self, message: WorkerMessage) -> Result<()> {
        self.0
            .send(Outgoing::Message(message))
            .await
            .wrap_err("the relay connection closed")
    }

    pub fn try_send(&self, message: WorkerMessage) {
        if self.0.try_send(Outgoing::Message(message)).is_err() {
            tracing::debug!("could not queue a message for the relay");
        }
    }

    pub async fn frame(&self, id: u64, data: &[u8]) -> Result<()> {
        self.0
            .send(Outgoing::Frame(encode_frame(id, data)))
            .await
            .wrap_err("the relay connection closed")
    }
}

pub fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.kill_on_drop(true).stdin(Stdio::null());
    command
}

pub fn use_caches(command: &mut Command, caches: &[String]) {
    if !caches.is_empty() {
        command.args(["--option", "extra-substituters", &caches.join(" ")]);
    }
    command.args(["--option", "narinfo-cache-negative-ttl", "0"]);
}

pub fn substitute(caches: &[String], paths: &[&str]) -> Command {
    let mut command = command("nix");
    command.args(["build", "--no-link", "--max-jobs", "0", "--builders", ""]);
    use_caches(&mut command, caches);
    command.args(paths);
    command
}

pub async fn run<F>(mut command: Command, out: &Outbox, log: F) -> Result<Vec<u8>>
where
    F: Fn(String) -> Option<WorkerMessage> + Send + Sync,
{
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let description = describe(&command);
    let mut child = command
        .spawn()
        .wrap_err_with(|| format!("starting {description}"))?;
    let mut stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let read_stdout = async {
        let mut buf = Vec::new();
        if let Some(stdout) = &mut stdout {
            stdout.read_to_end(&mut buf).await?;
        }
        Ok::<_, std::io::Error>(buf)
    };
    let read_stderr = async {
        if let Some(stderr) = stderr {
            let mut lines = BufReader::new(stderr).lines();
            while let Some(line) = lines.next_line().await? {
                if let Some(message) = log(line)
                    && out.send(message).await.is_err()
                {
                    tracing::debug!("relay connection closed while streaming logs");
                }
            }
        }
        Ok::<_, std::io::Error>(())
    };
    let (stdout, ()) = tokio::try_join!(read_stdout, read_stderr)?;
    let status = child.wait().await?;
    if !status.success() {
        bail!("{description} failed with {status}");
    }
    Ok(stdout)
}

pub async fn output(mut command: Command) -> Result<String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let description = describe(&command);
    let output = command
        .output()
        .await
        .wrap_err_with(|| format!("starting {description}"))?;
    if !output.status.success() {
        bail!(
            "{description} failed with {}:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn config(name: &str) -> Result<String> {
    let mut command = self::command("nix");
    command.args(["config", "show", name]);
    Ok(output(command).await?.trim().to_owned())
}

pub async fn invalid_paths(paths: &[String]) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut command = self::command("nix-store");
    command
        .args(["--check-validity", "--print-invalid"])
        .args(paths);
    Ok(output(command).await?.lines().map(str::to_owned).collect())
}

fn describe(command: &Command) -> String {
    let command = command.as_std();
    let mut description = command.get_program().to_string_lossy().into_owned();
    if let Some(arg) = command.get_args().next() {
        description.push(' ');
        description.push_str(&arg.to_string_lossy());
    }
    description
}
