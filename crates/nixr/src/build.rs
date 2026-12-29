use std::{
    collections::{BTreeMap, HashSet},
    process::Stdio,
};

use color_eyre::eyre::{Result, WrapErr, bail};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use nix_relay_protocol::{
    BuildRequest, ClientEvent, ClientMessage, MAX_MESSAGE, Outcome, Priority, VERSION, machine_id,
    store_path_name,
};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{self, Message, protocol::WebSocketConfig},
};

const CHUNK: usize = 256 * 1024;

pub async fn remote(relay: &str, priority: Priority, request: BuildRequest) -> Result<Outcome> {
    let mut url = relay.trim_end_matches('/').to_owned();
    url.push_str("/client");
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = connect_async_with_config(url.as_str(), Some(config), false)
        .await
        .wrap_err_with(|| format!("connecting to {url}"))?;
    let (mut sink, mut stream) = ws.split();
    send(
        &mut sink,
        &ClientMessage::Submit {
            version: VERSION,
            machine: machine_id().wrap_err("reading /etc/machine-id")?,
            priority,
            request,
        },
    )
    .await?;

    let mut total = 0;
    let mut built = 0;
    while let Some(message) = stream.next().await {
        let text = match message? {
            Message::Text(text) => text,
            Message::Close(_) => break,
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {
                continue;
            }
        };
        match serde_json::from_str::<ClientEvent>(&text)? {
            ClientEvent::Evaluating { worker } => eprintln!("evaluating on {worker}"),
            ClientEvent::Upload { paths } => {
                eprintln!("uploading {} source paths", paths.len());
                upload(&mut sink, &paths).await?;
                send(&mut sink, &ClientMessage::UploadDone).await?;
            }
            ClientEvent::Planned { derivations } => {
                let more = if total > 0 { "more " } else { "" };
                total += derivations;
                match derivations {
                    0 => {}
                    1 => eprintln!("building 1 {more}derivation"),
                    n => eprintln!("building {n} {more}derivations"),
                }
            }
            ClientEvent::Started { drv, worker } => {
                eprintln!("building {} on {worker}", store_path_name(&drv));
            }
            ClientEvent::Log { line, .. } => eprintln!("{line}"),
            ClientEvent::Built { drv } => {
                built += 1;
                eprintln!("[{built}/{total}] built {}", store_path_name(&drv));
            }
            ClientEvent::Query { query, paths } => {
                let paths = have(paths).await;
                send(&mut sink, &ClientMessage::Have { query, paths }).await?;
            }
            ClientEvent::Share { share, paths } => match closure(&paths).await {
                Ok(paths) => send(&mut sink, &ClientMessage::Push { push: share, paths }).await?,
                Err(error) => {
                    let error = Some(format!("{error:#}"));
                    send(&mut sink, &ClientMessage::Shared { share, error }).await?;
                }
            },
            ClientEvent::Missing { push, paths } => {
                if !paths.is_empty() {
                    eprintln!("uploading {} store paths the cache is missing", paths.len());
                    if let Err(error) = upload(&mut sink, &paths).await {
                        eprintln!("warning: uploading store paths failed: {error:#}");
                    }
                    send(&mut sink, &ClientMessage::PushDone { push }).await?;
                }
            }
            ClientEvent::Pushed { push, error } => {
                send(&mut sink, &ClientMessage::Shared { share: push, error }).await?;
            }
            ClientEvent::Finished { outcome } => {
                if let Outcome::Succeeded { outputs, cache } = &outcome {
                    keep_alive(&mut stream, fetch(outputs, cache)).await?;
                }
                let _ = sink.close().await;
                return Ok(outcome);
            }
        }
    }
    bail!("the relay closed the connection before the build finished")
}

async fn keep_alive<S, F>(stream: &mut S, work: F) -> Result<()>
where
    S: Stream<Item = Result<Message, tungstenite::Error>> + Unpin + Send,
    F: Future<Output = Result<()>> + Send,
{
    tokio::pin!(work);
    let mut open = true;
    loop {
        tokio::select! {
            result = &mut work => return result,
            message = stream.next(), if open => open = matches!(message, Some(Ok(_))),
        }
    }
}

async fn fetch(outputs: &BTreeMap<String, String>, cache: &str) -> Result<()> {
    let copy = Command::new("nix")
        .args([
            "copy",
            "--from",
            cache,
            "--option",
            "narinfo-cache-negative-ttl",
            "0",
        ])
        .args(outputs.values())
        .stdin(Stdio::null())
        .output()
        .await
        .wrap_err("running nix copy")?;
    for (name, path) in outputs {
        let mut link = Command::new("nix");
        link.args(["build", "--out-link", &crate::flake::out_link(name), path]);
        if let Err(error) = run(link).await {
            if copy.status.success() {
                return Err(error);
            }
            return Err(error).wrap_err(format!(
                "copying the outputs from {cache} also failed:\n{}",
                String::from_utf8_lossy(&copy.stderr).trim_end()
            ));
        }
    }
    Ok(())
}

async fn upload<S>(sink: &mut S, paths: &[String]) -> Result<()>
where
    S: Sink<Message, Error = tungstenite::Error> + Unpin + Send,
{
    let mut child = Command::new("nix-store")
        .arg("--export")
        .args(paths)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .wrap_err("starting nix-store --export")?;
    if let Some(mut stdout) = child.stdout.take() {
        let mut buf = vec![0; CHUNK];
        loop {
            let read = stdout.read(&mut buf).await?;
            let Some(chunk) = buf.get(..read) else {
                break;
            };
            if chunk.is_empty() {
                break;
            }
            sink.send(Message::Binary(chunk.to_vec().into())).await?;
        }
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!("nix-store --export failed with {status}");
    }
    Ok(())
}

async fn have(paths: Vec<String>) -> Vec<String> {
    match store(&["--check-validity", "--print-invalid"], &paths).await {
        Ok(invalid) => {
            let invalid: HashSet<String> = invalid.into_iter().collect();
            paths
                .into_iter()
                .filter(|path| !invalid.contains(path))
                .collect()
        }
        Err(error) => {
            eprintln!("warning: {error:#}");
            Vec::new()
        }
    }
}

async fn closure(paths: &[String]) -> Result<Vec<String>> {
    store(&["--query", "--requisites"], paths).await
}

async fn store(args: &[&str], paths: &[String]) -> Result<Vec<String>> {
    let output = Command::new("nix-store")
        .args(args)
        .args(paths)
        .stdin(Stdio::null())
        .output()
        .await
        .wrap_err("running nix-store")?;
    if !output.status.success() {
        bail!(
            "nix-store {} failed with {}:\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

async fn send<S>(sink: &mut S, message: &ClientMessage) -> Result<()>
where
    S: Sink<Message, Error = tungstenite::Error> + Unpin + Send,
{
    sink.send(Message::Text(serde_json::to_string(message)?.into()))
        .await?;
    Ok(())
}

async fn run(mut command: Command) -> Result<()> {
    let status = command.stdin(Stdio::null()).status().await?;
    if !status.success() {
        bail!("{:?} failed with {status}", command.as_std());
    }
    Ok(())
}
