use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use nix_relay_protocol::{
    BuildId, ClientEvent, ClientMessage, Outcome, PushId, RelayMessage, StorePath, UploadId,
    VERSION, WorkerInfo, WorkerMessage, decode_frame, encode_frame,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::mpsc;

use crate::scheduler::{Action, Scheduler, WorkerId};

const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
}

pub enum Event {
    WorkerJoined {
        id: WorkerId,
        info: WorkerInfo,
        tx: mpsc::Sender<Outgoing>,
    },
    Worker {
        id: WorkerId,
        message: WorkerMessage,
    },
    WorkerData {
        id: WorkerId,
        data: Vec<u8>,
    },
    WorkerLeft {
        id: WorkerId,
    },
    ClientJoined {
        build: BuildId,
        tx: mpsc::Sender<Outgoing>,
    },
    Client {
        build: BuildId,
        message: ClientMessage,
    },
    ClientData {
        build: BuildId,
        data: Vec<u8>,
    },
    ClientLeft {
        build: BuildId,
    },
}

struct Connected {
    name: String,
    tx: mpsc::Sender<Outgoing>,
    cache_host: bool,
}

struct Push {
    worker: WorkerId,
    push: PushId,
    cache_host: WorkerId,
}

pub struct Relay {
    cache_url: String,
    ids: Arc<AtomicU64>,
    scheduler: Scheduler,
    workers: HashMap<WorkerId, Connected>,
    clients: HashMap<BuildId, mpsc::Sender<Outgoing>>,
    pushes: HashMap<UploadId, Push>,
    uploads: HashMap<(WorkerId, PushId), UploadId>,
}

impl Relay {
    pub fn new(cache_url: String, cache_host: String, ids: Arc<AtomicU64>) -> Self {
        Self {
            scheduler: Scheduler::new(cache_url.clone(), cache_host),
            cache_url,
            ids,
            workers: HashMap::new(),
            clients: HashMap::new(),
            pushes: HashMap::new(),
            uploads: HashMap::new(),
        }
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        while let Some(event) = events.recv().await {
            let actions = self.handle(event).await;
            self.apply(actions).await;
        }
    }

    async fn handle(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::WorkerJoined { id, info, tx } => {
                let cache_host = self.scheduler.is_cache_host(&info.name);
                tracing::info!(worker = %info.name, jobs = info.jobs, cache_host, "worker joined");
                let welcome = RelayMessage::Welcome {
                    cache_url: self.cache_url.clone(),
                    cache_host,
                };
                send(&tx, &welcome).await;
                self.workers.insert(
                    id,
                    Connected {
                        name: info.name.clone(),
                        tx,
                        cache_host,
                    },
                );
                self.scheduler.add_worker(id, info)
            }
            Event::WorkerLeft { id } => {
                let mut actions = self.drop_pushes(id);
                if let Some(worker) = self.workers.remove(&id) {
                    tracing::info!(worker = %worker.name, "worker left");
                }
                actions.extend(self.scheduler.remove_worker(id));
                actions
            }
            Event::Worker { id, message } => self.worker_message(id, message),
            Event::WorkerData { id, data } => {
                if let Some((push, data)) = decode_frame(&data)
                    && let Some(&upload) = self.uploads.get(&(id, push))
                    && let Some(push) = self.pushes.get(&upload)
                    && let Some(cache_host) = self.workers.get(&push.cache_host)
                    && cache_host
                        .tx
                        .send(Outgoing::Binary(encode_frame(upload, data)))
                        .await
                        .is_err()
                {
                    tracing::debug!(upload, "cache host went away during a push");
                }
                Vec::new()
            }
            Event::ClientJoined { build, tx } => {
                self.clients.insert(build, tx);
                Vec::new()
            }
            Event::ClientLeft { build } => {
                self.clients.remove(&build);
                self.scheduler.client_gone(build)
            }
            Event::Client { build, message } => match message {
                ClientMessage::Submit { version, request } => {
                    if version == VERSION {
                        tracing::info!(build, ?request, "build submitted");
                        self.scheduler.submit(build, request)
                    } else {
                        let error = format!(
                            "nixr speaks protocol version {version}, but the relay speaks {VERSION}"
                        );
                        vec![Action::Client(
                            build,
                            ClientEvent::Finished {
                                outcome: Outcome::Failed { error },
                            },
                        )]
                    }
                }
                ClientMessage::UploadDone => self.scheduler.upload_done(build),
            },
            Event::ClientData { build, data } => {
                if let Some(worker) = self.scheduler.eval_worker(build)
                    && let Some(worker) = self.workers.get(&worker)
                {
                    let frame = encode_frame(build, &data);
                    if worker.tx.send(Outgoing::Binary(frame)).await.is_err() {
                        tracing::debug!(build, "eval worker went away during upload");
                    }
                }
                Vec::new()
            }
        }
    }

    fn worker_message(&mut self, id: WorkerId, message: WorkerMessage) -> Vec<Action> {
        match message {
            WorkerMessage::Register { .. } => Vec::new(),
            WorkerMessage::Upload { build, paths } => {
                self.scheduler.upload_requested(id, build, paths)
            }
            WorkerMessage::EvalLog { build, line } => self.scheduler.eval_log(id, build, line),
            WorkerMessage::Evaluated { build, result } => {
                self.scheduler.evaluated(id, build, result)
            }
            WorkerMessage::BuildLog { drv, line } => self.scheduler.build_log(&drv, &line),
            WorkerMessage::Built { drv, result } => self.scheduler.built(id, &drv, result),
            WorkerMessage::Push { push, paths } => self.start_push(id, push, paths),
            WorkerMessage::PushDone { push } => self
                .uploads
                .get(&(id, push))
                .and_then(|&upload| {
                    let push = self.pushes.get(&upload)?;
                    Some(vec![Action::Worker(
                        push.cache_host,
                        RelayMessage::UploadDone { upload },
                    )])
                })
                .unwrap_or_default(),
            WorkerMessage::Missing { upload, paths } => match self.pushes.get(&upload) {
                Some(push) if push.cache_host == id => vec![Action::Worker(
                    push.worker,
                    RelayMessage::Missing {
                        push: push.push,
                        paths,
                    },
                )],
                Some(_) | None => Vec::new(),
            },
            WorkerMessage::Imported { upload, error } => {
                match self.pushes.get(&upload) {
                    Some(push) if push.cache_host == id => {}
                    Some(_) | None => return Vec::new(),
                }
                self.finish_push(upload)
                    .map(|push| {
                        vec![Action::Worker(
                            push.worker,
                            RelayMessage::Pushed {
                                push: push.push,
                                error,
                            },
                        )]
                    })
                    .unwrap_or_default()
            }
        }
    }

    fn start_push(&mut self, worker: WorkerId, push: PushId, paths: Vec<StorePath>) -> Vec<Action> {
        let Some(cache_host) = self
            .workers
            .iter()
            .filter(|(_, connected)| connected.cache_host)
            .map(|(&id, _)| id)
            .min()
        else {
            return vec![Action::Worker(
                worker,
                RelayMessage::Pushed {
                    push,
                    error: Some("no cache host is connected to the relay".to_owned()),
                },
            )];
        };
        let upload = self.ids.fetch_add(1, Ordering::Relaxed);
        self.pushes.insert(
            upload,
            Push {
                worker,
                push,
                cache_host,
            },
        );
        self.uploads.insert((worker, push), upload);
        vec![Action::Worker(
            cache_host,
            RelayMessage::Import { upload, paths },
        )]
    }

    fn finish_push(&mut self, upload: UploadId) -> Option<Push> {
        let push = self.pushes.remove(&upload)?;
        self.uploads.remove(&(push.worker, push.push));
        Some(push)
    }

    fn drop_pushes(&mut self, id: WorkerId) -> Vec<Action> {
        let mut actions = Vec::new();
        for (upload, push) in self
            .pushes
            .extract_if(|_, push| push.worker == id || push.cache_host == id)
        {
            self.uploads.remove(&(push.worker, push.push));
            actions.push(if push.worker == id {
                Action::Worker(push.cache_host, RelayMessage::UploadDone { upload })
            } else {
                Action::Worker(
                    push.worker,
                    RelayMessage::Pushed {
                        push: push.push,
                        error: Some("the cache host disconnected during the push".to_owned()),
                    },
                )
            });
        }
        actions
    }

    async fn apply(&self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Worker(id, message) => {
                    if let Some(worker) = self.workers.get(&id) {
                        send(&worker.tx, &message).await;
                    }
                }
                Action::Client(build, event) => {
                    if let ClientEvent::Finished { outcome } = &event {
                        match outcome {
                            Outcome::Succeeded { .. } => tracing::info!(build, "build succeeded"),
                            Outcome::Failed { error } => {
                                tracing::info!(build, %error, "build failed");
                            }
                        }
                    }
                    if let Some(tx) = self.clients.get(&build) {
                        send(tx, &event).await;
                    }
                }
            }
        }
    }
}

async fn send(tx: &mpsc::Sender<Outgoing>, message: &(impl Serialize + Sync)) {
    match serde_json::to_string(message) {
        Ok(text) => {
            if tx.send(Outgoing::Text(text)).await.is_err() {
                tracing::debug!("connection closed before a message could be sent");
            }
        }
        Err(error) => tracing::error!(%error, "failed to serialize message"),
    }
}

pub async fn serve_worker(socket: WebSocket, events: mpsc::Sender<Event>, id: WorkerId) {
    let (sink, mut stream) = socket.split();
    let info = match next_text::<WorkerMessage>(&mut stream).await {
        Some(WorkerMessage::Register { version, info }) if version == VERSION => info,
        Some(WorkerMessage::Register { version, info }) => {
            tracing::warn!(worker = %info.name, version, "rejected worker with a different protocol version");
            return;
        }
        Some(
            WorkerMessage::Upload { .. }
            | WorkerMessage::EvalLog { .. }
            | WorkerMessage::Evaluated { .. }
            | WorkerMessage::BuildLog { .. }
            | WorkerMessage::Built { .. }
            | WorkerMessage::Push { .. }
            | WorkerMessage::PushDone { .. }
            | WorkerMessage::Missing { .. }
            | WorkerMessage::Imported { .. },
        )
        | None => {
            tracing::warn!("worker connection closed before it registered");
            return;
        }
    };
    let (tx, rx) = mpsc::channel(256);
    let writer = tokio::spawn(write(sink, rx));
    if events
        .send(Event::WorkerJoined { id, info, tx })
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = match read(&mut stream).await {
            Read::Text(text) => match serde_json::from_str(&text) {
                Ok(message) => Event::Worker { id, message },
                Err(error) => {
                    tracing::warn!(%error, "ignoring malformed worker message");
                    continue;
                }
            },
            Read::Binary(data) => Event::WorkerData { id, data },
            Read::Other => continue,
            Read::Closed => break,
        };
        if events.send(event).await.is_err() {
            break;
        }
    }
    writer.abort();
    let _ = events.send(Event::WorkerLeft { id }).await;
}

pub async fn serve_client(socket: WebSocket, events: mpsc::Sender<Event>, build: BuildId) {
    let (sink, mut stream) = socket.split();
    let (tx, rx) = mpsc::channel(256);
    let writer = tokio::spawn(write(sink, rx));
    if events
        .send(Event::ClientJoined { build, tx })
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = match read(&mut stream).await {
            Read::Text(text) => match serde_json::from_str(&text) {
                Ok(message) => Event::Client { build, message },
                Err(error) => {
                    tracing::warn!(%error, "ignoring malformed client message");
                    continue;
                }
            },
            Read::Binary(data) => Event::ClientData { build, data },
            Read::Other => continue,
            Read::Closed => break,
        };
        if events.send(event).await.is_err() {
            break;
        }
    }
    writer.abort();
    let _ = events.send(Event::ClientLeft { build }).await;
}

enum Read {
    Text(String),
    Binary(Vec<u8>),
    Other,
    Closed,
}

async fn read(stream: &mut SplitStream<WebSocket>) -> Read {
    match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => Read::Text(text.as_str().to_owned()),
        Ok(Some(Ok(Message::Binary(data)))) => Read::Binary(data.to_vec()),
        Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => Read::Other,
        Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) | Err(_) => Read::Closed,
    }
}

async fn next_text<T: DeserializeOwned>(stream: &mut SplitStream<WebSocket>) -> Option<T> {
    loop {
        match read(stream).await {
            Read::Text(text) => return serde_json::from_str(&text).ok(),
            Read::Binary(_) | Read::Other => {}
            Read::Closed => return None,
        }
    }
}

async fn write(mut sink: SplitSink<WebSocket, Message>, mut rx: mpsc::Receiver<Outgoing>) {
    let mut ping = tokio::time::interval(PING_INTERVAL);
    loop {
        let message = tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(Outgoing::Text(text)) => Message::Text(text.into()),
                Some(Outgoing::Binary(data)) => Message::Binary(data.into()),
                None => break,
            },
            _ = ping.tick() => Message::Ping(Vec::new().into()),
        };
        if sink.send(message).await.is_err() {
            break;
        }
    }
    let _ = sink.close().await;
}
