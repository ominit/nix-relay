use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicU64},
    time::Duration,
};

use color_eyre::eyre::{Result, WrapErr, bail};
use futures_util::{SinkExt, StreamExt};
use nix_relay_protocol::{
    BuildId, MAX_MESSAGE, RelayMessage, VERSION, WorkerInfo, WorkerMessage, decode_frame,
};
use nix_relay_store::drv::STORE;
use tokio::{
    sync::mpsc,
    task::{AbortHandle, JoinSet},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{self, Message, protocol::WebSocketConfig},
};

use crate::{
    evaluator::Language,
    jobs::{Context, PushReply},
    load::{self, Ledger},
    nix::{self, Outbox, Outgoing},
    plan::{Caches, Planner, cache_urls},
    roots::Roots,
    trust::Keys,
};

const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Settings {
    pub relay: String,
    pub info: WorkerInfo,
    pub gc_roots: PathBuf,
    pub fallback: bool,
}

pub async fn run(settings: &Settings) -> Result<()> {
    let mut url = settings.relay.trim_end_matches('/').to_owned();
    url.push_str("/worker");
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = connect_async_with_config(url.as_str(), Some(config), true)
        .await
        .wrap_err_with(|| format!("connecting to {url}"))?;
    let (mut sink, mut stream) = ws.split();

    let register = WorkerMessage::Register {
        version: VERSION,
        info: settings.info.clone(),
    };
    sink.send(Message::Text(serde_json::to_string(&register)?.into()))
        .await?;

    let (cache_url, cache_host) = loop {
        match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => match serde_json::from_str(&text)? {
                RelayMessage::Welcome {
                    cache_url,
                    cache_host,
                } => break (cache_url, cache_host),
                RelayMessage::Eval { .. }
                | RelayMessage::Plan { .. }
                | RelayMessage::Needed { .. }
                | RelayMessage::UploadDone { .. }
                | RelayMessage::Build { .. }
                | RelayMessage::Stop { .. }
                | RelayMessage::Protect { .. }
                | RelayMessage::Release { .. }
                | RelayMessage::Import { .. }
                | RelayMessage::Missing { .. }
                | RelayMessage::Pushed { .. }
                | RelayMessage::Located { .. }
                | RelayMessage::Query { .. }
                | RelayMessage::Share { .. } => bail!("relay sent a job before welcoming us"),
            },
            Ok(Some(Ok(
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_),
            ))) => {}
            Ok(Some(Ok(Message::Close(_))) | None) => bail!("relay closed the connection"),
            Ok(Some(Err(error))) => return Err(error.into()),
            Err(_) => bail!("relay did not answer the registration"),
        }
    };
    tracing::info!(%url, %cache_url, cache_host, "connected to relay");

    let substituters = nix::config("substituters").await.unwrap_or_default();
    let keys = match nix::config("require-sigs").await?.as_str() {
        "false" => None,
        _ => Some(Keys::parse(&nix::config("trusted-public-keys").await?)?),
    };
    let caches = Caches::new(cache_urls(&cache_url, &substituters), keys, STORE)?;
    let (out, mut outgoing) = mpsc::channel::<Outgoing>(1024);
    let ctx = Arc::new(Context {
        out: Outbox::new(out),
        planner: Planner::new(caches),
        cache_url,
        cache_host,
        language: Language::detect().await?,
        roots: Roots::new(settings.gc_roots.clone()),
        pushes: Mutex::new(HashMap::new()),
        next_push: AtomicU64::new(0),
        locates: Mutex::new(HashMap::new()),
        needs: Mutex::new(HashMap::new()),
        next_need: AtomicU64::new(0),
        stops: Mutex::new(HashMap::new()),
        ledger: Arc::new(Ledger::default()),
        fallback: settings.fallback,
    });
    let cgroups = nix::config("use-cgroups")
        .await
        .is_ok_and(|on| on == "true");

    let writer = tokio::spawn(async move {
        while let Some(waiting) = outgoing.recv().await {
            if let Some(message) = encode(waiting) {
                sink.feed(message).await?;
            }
            if outgoing.is_empty() {
                sink.flush().await?;
            }
        }
        Ok::<_, tungstenite::Error>(())
    });

    let mut tasks = JoinSet::new();
    tasks.spawn(load::report(ctx.out.clone(), ctx.ledger.clone(), cgroups));
    let mut uploads: HashMap<BuildId, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut evals: HashMap<BuildId, AbortHandle> = HashMap::new();
    let (finished, mut finishes) = mpsc::unbounded_channel::<BuildId>();

    let result = loop {
        tokio::select! {
            message = tokio::time::timeout(IDLE_TIMEOUT, stream.next()) => match message {
                Ok(Some(Ok(Message::Text(text)))) => {
                    let message: RelayMessage = match serde_json::from_str(&text) {
                        Ok(message) => message,
                        Err(error) => {
                            tracing::warn!(%error, "ignoring malformed relay message");
                            continue;
                        }
                    };
                    match message {
                        RelayMessage::Welcome { .. } => {}
                        RelayMessage::Eval { build, request } => {
                            tracing::info!(build, ?request, "evaluating");
                            let (tx, rx) = mpsc::channel(16);
                            uploads.insert(build, tx);
                            let ctx = ctx.clone();
                            let finished = finished.clone();
                            let handle = tasks.spawn(async move {
                                let result = ctx.eval(build, request, rx).await;
                                let _ = ctx.out.send(WorkerMessage::Evaluated { build, result }).await;
                                if !ctx.cache_host {
                                    ctx.roots.release(&Roots::build_key(build));
                                }
                                let _ = finished.send(build);
                            });
                            evals.insert(build, handle);
                        }
                        RelayMessage::UploadDone { upload } => {
                            uploads.remove(&upload);
                        }
                        RelayMessage::Plan { build, drv, outputs } => {
                            tracing::info!(build, %drv, "planning");
                            let ctx = ctx.clone();
                            tasks.spawn(async move {
                                let result = ctx.plan_dynamic(drv.clone(), outputs).await;
                                let _ = ctx.out.send(WorkerMessage::Planned { build, drv, result }).await;
                            });
                        }
                        RelayMessage::Import { upload, paths, realised } => {
                            let (tx, rx) = mpsc::channel(16);
                            uploads.insert(upload, tx);
                            let ctx = ctx.clone();
                            let finished = finished.clone();
                            tasks.spawn(async move {
                                let error = ctx.import_push(upload, &paths, &realised, rx).await;
                                if let Some(error) = &error {
                                    tracing::warn!(upload, %error, "importing a push failed");
                                }
                                let _ = ctx.out.send(WorkerMessage::Imported { upload, error }).await;
                                let _ = finished.send(upload);
                            });
                        }
                        RelayMessage::Missing { push, paths } => ctx.reply(push, PushReply::Missing(paths)),
                        RelayMessage::Pushed { push, error } => ctx.reply(push, PushReply::Pushed(error)),
                        RelayMessage::Needed { need, outputs } => ctx.needed(need, outputs),
                        RelayMessage::Located { build, paths } => ctx.located(build, paths),
                        RelayMessage::Query { query, paths } => {
                            let ctx = ctx.clone();
                            tasks.spawn(async move {
                                let paths = ctx.have(paths).await;
                                let _ = ctx.out.send(WorkerMessage::Have { query, paths }).await;
                            });
                        }
                        RelayMessage::Share { share, paths } => {
                            tracing::info!(share, paths = paths.len(), "sharing paths with the cache host");
                            let ctx = ctx.clone();
                            tasks.spawn(async move {
                                let error = ctx.share(&paths).await;
                                if let Some(error) = &error {
                                    tracing::warn!(share, %error, "sharing paths failed");
                                }
                                let _ = ctx.out.send(WorkerMessage::Shared { share, error }).await;
                            });
                        }
                        RelayMessage::Protect { build, paths } => {
                            ctx.roots.protect(&Roots::build_key(build), &paths);
                        }
                        RelayMessage::Release { build } => {
                            if let Some(eval) = evals.remove(&build) {
                                eval.abort();
                            }
                            uploads.remove(&build);
                            ctx.roots.release(&Roots::build_key(build));
                            ctx.located(build, Vec::new());
                            ctx.forget_needs();
                        }
                        RelayMessage::Build { job } => {
                            tracing::info!(drv = %job.drv, "building");
                            let stopped = ctx.stoppable(&job.drv);
                            let ctx = ctx.clone();
                            tasks.spawn(async move {
                                let drv = job.drv.clone();
                                let message = if let Some(result) = ctx.build(job, stopped).await {
                                    tracing::info!(%drv, ?result, "built");
                                    WorkerMessage::Built { drv, result }
                                } else {
                                    tracing::info!(%drv, "stopped");
                                    WorkerMessage::Stopped { drv }
                                };
                                let _ = ctx.out.send(message).await;
                            });
                        }
                        RelayMessage::Stop { drv } => ctx.stop(&drv),
                    }
                }
                Ok(Some(Ok(Message::Binary(frame)))) => {
                    if let Some((build, data)) = decode_frame(&frame)
                        && let Some(tx) = uploads.get(&build)
                        && tx.send(data.to_vec()).await.is_err()
                    {
                        uploads.remove(&build);
                    }
                }
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)))) => {}
                Ok(Some(Ok(Message::Close(_))) | None) => break Ok(()),
                Ok(Some(Err(error))) => break Err(error.into()),
                Err(_) => break Err(color_eyre::eyre::eyre!("relay went quiet")),
            },
            Some(build) = finishes.recv() => {
                uploads.remove(&build);
                evals.remove(&build);
            }
            Some(joined) = tasks.join_next() => {
                if let Err(error) = joined {
                    tracing::error!(%error, "job task failed");
                }
            }
        }
    };
    tasks.abort_all();
    writer.abort();
    result
}

fn encode(outgoing: Outgoing) -> Option<Message> {
    match outgoing {
        Outgoing::Message(message) => match serde_json::to_string(&message) {
            Ok(text) => Some(Message::Text(text.into())),
            Err(error) => {
                tracing::error!(%error, "failed to serialize message");
                None
            }
        },
        Outgoing::Frame(frame) => Some(Message::Binary(frame.into())),
    }
}
