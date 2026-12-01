use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
    BuildId, ClientEvent, ClientMessage, Outcome, PushId, QueryId, RelayMessage, ShareId,
    StorePath, UploadId, VERSION, WorkerInfo, WorkerMessage, decode_frame, encode_frame,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::mpsc;

use crate::scheduler::{Action, Scheduler, WorkerId};

const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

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
    QueryTimeout {
        build: BuildId,
        query: QueryId,
    },
}

struct Connected {
    name: String,
    machine: String,
    tx: mpsc::Sender<Outgoing>,
    cache_host: bool,
}

struct Client {
    tx: mpsc::Sender<Outgoing>,
    machine: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Holder {
    Worker(WorkerId),
    Client(BuildId),
}

enum Notice {
    Query {
        query: QueryId,
        paths: Vec<StorePath>,
    },
    Share {
        share: ShareId,
        paths: Vec<StorePath>,
    },
    Missing {
        push: PushId,
        paths: Vec<StorePath>,
    },
    Pushed {
        push: PushId,
        error: Option<String>,
    },
}

impl Holder {
    fn tell(self, notice: Notice) -> Action {
        match self {
            Self::Worker(id) => Action::Worker(
                id,
                match notice {
                    Notice::Query { query, paths } => RelayMessage::Query { query, paths },
                    Notice::Share { share, paths } => RelayMessage::Share { share, paths },
                    Notice::Missing { push, paths } => RelayMessage::Missing { push, paths },
                    Notice::Pushed { push, error } => RelayMessage::Pushed { push, error },
                },
            ),
            Self::Client(build) => Action::Client(
                build,
                match notice {
                    Notice::Query { query, paths } => ClientEvent::Query { query, paths },
                    Notice::Share { share, paths } => ClientEvent::Share { share, paths },
                    Notice::Missing { push, paths } => ClientEvent::Missing { push, paths },
                    Notice::Pushed { push, error } => ClientEvent::Pushed { push, error },
                },
            ),
        }
    }
}

struct Push {
    holder: Holder,
    push: PushId,
    cache_host: WorkerId,
}

struct Locate {
    worker: WorkerId,
    query: QueryId,
    wanted: HashSet<StorePath>,
    asked: HashSet<Holder>,
    found: BTreeMap<StorePath, Holder>,
    shares: HashMap<ShareId, (Holder, Vec<StorePath>)>,
    located: Vec<StorePath>,
}

pub struct Relay {
    cache_url: String,
    ids: Arc<AtomicU64>,
    events: mpsc::WeakSender<Event>,
    scheduler: Scheduler,
    workers: HashMap<WorkerId, Connected>,
    clients: HashMap<BuildId, Client>,
    pushes: HashMap<UploadId, Push>,
    uploads: HashMap<(Holder, PushId), UploadId>,
    locates: HashMap<BuildId, Locate>,
}

impl Relay {
    pub fn new(
        cache_url: String,
        cache_host: String,
        ids: Arc<AtomicU64>,
        events: mpsc::WeakSender<Event>,
    ) -> Self {
        Self {
            scheduler: Scheduler::new(cache_url.clone(), cache_host),
            cache_url,
            ids,
            events,
            workers: HashMap::new(),
            clients: HashMap::new(),
            pushes: HashMap::new(),
            uploads: HashMap::new(),
            locates: HashMap::new(),
        }
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        while let Some(event) = events.recv().await {
            let actions = self.handle(event).await;
            self.apply(actions).await;
        }
    }

    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    async fn handle(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::WorkerJoined { id, info, tx } => {
                let cache_host = self.scheduler.is_cache_host(&info.machine);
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
                        machine: info.machine.clone(),
                        tx,
                        cache_host,
                    },
                );
                self.scheduler.add_worker(id, info)
            }
            Event::WorkerLeft { id } => {
                let mut actions = self.drop_pushes(Holder::Worker(id));
                self.locates.retain(|_, locate| locate.worker != id);
                if let Some(worker) = self.workers.remove(&id) {
                    tracing::info!(worker = %worker.name, "worker left");
                }
                actions.extend(self.holder_left(Holder::Worker(id)));
                actions.extend(self.scheduler.remove_worker(id));
                actions
            }
            Event::Worker { id, message } => self.worker_message(id, message),
            Event::WorkerData { id, data } => {
                if let Some((push, data)) = decode_frame(&data)
                    && let Some(&upload) = self.uploads.get(&(Holder::Worker(id), push))
                {
                    self.forward(upload, data).await;
                }
                Vec::new()
            }
            Event::ClientJoined { build, tx } => {
                self.clients.insert(build, Client { tx, machine: None });
                Vec::new()
            }
            Event::ClientLeft { build } => {
                let mut actions = self.drop_pushes(Holder::Client(build));
                self.clients.remove(&build);
                self.locates.remove(&build);
                actions.extend(self.scheduler.client_gone(build));
                actions
            }
            Event::Client { build, message } => self.client_message(build, message),
            Event::ClientData { build, data } => {
                let holder = Holder::Client(build);
                if let Some(&upload) = self
                    .pushes
                    .iter()
                    .find(|(_, push)| push.holder == holder)
                    .map(|(upload, _)| upload)
                {
                    self.forward(upload, &data).await;
                } else if let Some(worker) = self.scheduler.eval_worker(build)
                    && let Some(worker) = self.workers.get(&worker)
                {
                    let frame = encode_frame(build, &data);
                    if worker.tx.send(Outgoing::Binary(frame)).await.is_err() {
                        tracing::debug!(build, "eval worker went away during upload");
                    }
                }
                Vec::new()
            }
            Event::QueryTimeout { build, query } => {
                match self.locates.get_mut(&build) {
                    Some(locate) if locate.query == query && !locate.asked.is_empty() => {
                        tracing::debug!(
                            build,
                            unanswered = locate.asked.len(),
                            "stores did not answer in time"
                        );
                        locate.asked.clear();
                    }
                    Some(_) | None => return Vec::new(),
                }
                self.advance(build)
            }
        }
    }

    fn client_message(&mut self, build: BuildId, message: ClientMessage) -> Vec<Action> {
        let holder = Holder::Client(build);
        match message {
            ClientMessage::Submit {
                version,
                machine,
                request,
            } => {
                if version != VERSION {
                    let error = format!(
                        "nixr speaks protocol version {version}, but the relay speaks {VERSION}"
                    );
                    return vec![Action::Client(
                        build,
                        ClientEvent::Finished {
                            outcome: Outcome::Failed { error },
                        },
                    )];
                }
                tracing::info!(build, ?request, "build submitted");
                if let Some(client) = self.clients.get_mut(&build) {
                    client.machine = Some(machine);
                }
                self.scheduler.submit(build, request)
            }
            ClientMessage::UploadDone => self.scheduler.upload_done(build),
            ClientMessage::Have { query, paths } => self.have(holder, query, paths),
            ClientMessage::Push { push, paths } => self.start_push(holder, push, paths),
            ClientMessage::PushDone { push } => self.push_done(holder, push),
            ClientMessage::Shared { share, error } => self.shared(holder, share, error),
        }
    }

    fn worker_message(&mut self, id: WorkerId, message: WorkerMessage) -> Vec<Action> {
        let holder = Holder::Worker(id);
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
            WorkerMessage::Push { push, paths } => self.start_push(holder, push, paths),
            WorkerMessage::PushDone { push } => self.push_done(holder, push),
            WorkerMessage::Missing { upload, paths } => match self.pushes.get(&upload) {
                Some(push) if push.cache_host == id => vec![push.holder.tell(Notice::Missing {
                    push: push.push,
                    paths,
                })],
                Some(_) | None => Vec::new(),
            },
            WorkerMessage::Imported { upload, error } => {
                match self.pushes.get(&upload) {
                    Some(push) if push.cache_host == id => {}
                    Some(_) | None => return Vec::new(),
                }
                self.finish_push(upload)
                    .map(|push| {
                        vec![push.holder.tell(Notice::Pushed {
                            push: push.push,
                            error,
                        })]
                    })
                    .unwrap_or_default()
            }
            WorkerMessage::Locate { build, paths } => self.locate(id, build, paths),
            WorkerMessage::Have { query, paths } => self.have(holder, query, paths),
            WorkerMessage::Shared { share, error } => self.shared(holder, share, error),
        }
    }

    fn holders(&self, build: BuildId) -> Vec<Holder> {
        let mut workers: Vec<(&WorkerId, &Connected)> = self.workers.iter().collect();
        workers.sort_by_key(|&(&id, _)| id);
        let mut machines = HashSet::new();
        let mut holders = Vec::new();
        for (&id, worker) in workers {
            if !worker.cache_host && machines.insert(worker.machine.as_str()) {
                holders.push(Holder::Worker(id));
            }
        }
        if let Some(Client {
            machine: Some(machine),
            ..
        }) = self.clients.get(&build)
            && !self.scheduler.is_cache_host(machine)
            && machines.insert(machine.as_str())
        {
            holders.push(Holder::Client(build));
        }
        holders
    }

    fn locate(&mut self, worker: WorkerId, build: BuildId, paths: Vec<StorePath>) -> Vec<Action> {
        if self.scheduler.eval_worker(build) != Some(worker) {
            return Vec::new();
        }
        let holders = self.holders(build);
        let query = self.next_id();
        let mut actions: Vec<Action> = holders
            .iter()
            .map(|holder| {
                holder.tell(Notice::Query {
                    query,
                    paths: paths.clone(),
                })
            })
            .collect();
        if !holders.is_empty()
            && let Some(events) = self.events.upgrade()
        {
            tokio::spawn(async move {
                tokio::time::sleep(QUERY_TIMEOUT).await;
                let _ = events.send(Event::QueryTimeout { build, query }).await;
            });
        }
        self.locates.insert(
            build,
            Locate {
                worker,
                query,
                wanted: paths.into_iter().collect(),
                asked: holders.into_iter().collect(),
                found: BTreeMap::new(),
                shares: HashMap::new(),
                located: Vec::new(),
            },
        );
        actions.extend(self.advance(build));
        actions
    }

    fn have(&mut self, holder: Holder, query: QueryId, paths: Vec<StorePath>) -> Vec<Action> {
        let Some((&build, locate)) = self
            .locates
            .iter_mut()
            .find(|(_, locate)| locate.query == query)
        else {
            return Vec::new();
        };
        if !locate.asked.remove(&holder) {
            return Vec::new();
        }
        for path in paths {
            if locate.wanted.contains(&path) {
                locate.found.entry(path).or_insert(holder);
            }
        }
        self.advance(build)
    }

    fn shared(&mut self, holder: Holder, share: ShareId, error: Option<String>) -> Vec<Action> {
        let Some((&build, locate)) = self
            .locates
            .iter_mut()
            .find(|(_, locate)| locate.shares.contains_key(&share))
        else {
            return Vec::new();
        };
        let Some((_, paths)) = locate
            .shares
            .remove(&share)
            .filter(|(owner, _)| *owner == holder)
        else {
            return Vec::new();
        };
        match error {
            None => locate.located.extend(paths),
            Some(error) => tracing::warn!(build, share, %error, "sharing paths failed"),
        }
        self.advance(build)
    }

    fn holder_left(&mut self, gone: Holder) -> Vec<Action> {
        let mut builds = Vec::new();
        for (&build, locate) in &mut self.locates {
            locate.asked.remove(&gone);
            locate.found.retain(|_, holder| *holder != gone);
            locate.shares.retain(|_, (holder, _)| *holder != gone);
            builds.push(build);
        }
        builds
            .into_iter()
            .flat_map(|build| self.advance(build))
            .collect()
    }

    fn advance(&mut self, build: BuildId) -> Vec<Action> {
        let Some(locate) = self.locates.get_mut(&build) else {
            return Vec::new();
        };
        if !locate.asked.is_empty() || !locate.shares.is_empty() {
            return Vec::new();
        }
        if locate.found.is_empty() {
            let worker = locate.worker;
            let paths = std::mem::take(&mut locate.located);
            self.locates.remove(&build);
            if !paths.is_empty() {
                tracing::info!(build, paths = paths.len(), "found paths outside the caches");
            }
            return vec![Action::Worker(
                worker,
                RelayMessage::Located { build, paths },
            )];
        }
        let mut by_holder: BTreeMap<Holder, Vec<StorePath>> = BTreeMap::new();
        for (path, holder) in std::mem::take(&mut locate.found) {
            by_holder.entry(holder).or_default().push(path);
        }
        let mut actions = Vec::new();
        for (holder, paths) in by_holder {
            let share = self.ids.fetch_add(1, Ordering::Relaxed);
            locate.shares.insert(share, (holder, paths.clone()));
            actions.push(holder.tell(Notice::Share { share, paths }));
        }
        actions
    }

    fn start_push(&mut self, holder: Holder, push: PushId, paths: Vec<StorePath>) -> Vec<Action> {
        let Some(cache_host) = self
            .workers
            .iter()
            .filter(|(_, connected)| connected.cache_host)
            .map(|(&id, _)| id)
            .min()
        else {
            return vec![holder.tell(Notice::Pushed {
                push,
                error: Some("no cache host is connected to the relay".to_owned()),
            })];
        };
        let upload = self.next_id();
        self.pushes.insert(
            upload,
            Push {
                holder,
                push,
                cache_host,
            },
        );
        self.uploads.insert((holder, push), upload);
        vec![Action::Worker(
            cache_host,
            RelayMessage::Import { upload, paths },
        )]
    }

    fn push_done(&self, holder: Holder, push: PushId) -> Vec<Action> {
        self.uploads
            .get(&(holder, push))
            .and_then(|&upload| {
                let push = self.pushes.get(&upload)?;
                Some(vec![Action::Worker(
                    push.cache_host,
                    RelayMessage::UploadDone { upload },
                )])
            })
            .unwrap_or_default()
    }

    async fn forward(&self, upload: UploadId, data: &[u8]) {
        if let Some(push) = self.pushes.get(&upload)
            && let Some(cache_host) = self.workers.get(&push.cache_host)
            && cache_host
                .tx
                .send(Outgoing::Binary(encode_frame(upload, data)))
                .await
                .is_err()
        {
            tracing::debug!(upload, "cache host went away during a push");
        }
    }

    fn finish_push(&mut self, upload: UploadId) -> Option<Push> {
        let push = self.pushes.remove(&upload)?;
        self.uploads.remove(&(push.holder, push.push));
        Some(push)
    }

    fn drop_pushes(&mut self, gone: Holder) -> Vec<Action> {
        let mut actions = Vec::new();
        for (upload, push) in self
            .pushes
            .extract_if(|_, push| push.holder == gone || Holder::Worker(push.cache_host) == gone)
        {
            self.uploads.remove(&(push.holder, push.push));
            actions.push(if push.holder == gone {
                Action::Worker(push.cache_host, RelayMessage::UploadDone { upload })
            } else {
                push.holder.tell(Notice::Pushed {
                    push: push.push,
                    error: Some("the cache host disconnected during the push".to_owned()),
                })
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
                    if let Some(client) = self.clients.get(&build) {
                        send(&client.tx, &event).await;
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
            | WorkerMessage::Imported { .. }
            | WorkerMessage::Locate { .. }
            | WorkerMessage::Have { .. }
            | WorkerMessage::Shared { .. },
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
