use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use nix_relay_protocol::{
    BuildId, ClientEvent, ClientMessage, Outcome, PushId, QueryId, Realised, RelayMessage,
    StorePath, UploadId, VERSION, WorkerInfo, WorkerMessage, decode_frame, encode_frame,
};
use tokio::sync::mpsc;

use self::{
    holder::{Holder, Notice},
    locate::Locates,
    push::{Import, Pushes},
    socket::{Outgoing, send},
};
use crate::{
    history::History,
    measurements::{Measurements, unix_ms},
    scheduler::{Action, Scheduler, WorkerId},
};

mod holder;
mod locate;
mod push;
mod socket;

pub use socket::{serve_client, serve_worker};

const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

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

pub struct Relay {
    cache_url: String,
    ids: Arc<AtomicU64>,
    events: mpsc::WeakSender<Event>,
    scheduler: Scheduler,
    measurements: Option<Measurements>,
    started: Instant,
    workers: HashMap<WorkerId, Connected>,
    clients: HashMap<BuildId, Client>,
    pushes: Pushes,
    locates: Locates,
}

impl Relay {
    pub fn new(
        cache_url: String,
        cache_host: String,
        history: History,
        measurements: Option<Measurements>,
        ids: Arc<AtomicU64>,
        events: mpsc::WeakSender<Event>,
    ) -> Self {
        Self {
            scheduler: Scheduler::new(cache_url.clone(), cache_host, history),
            measurements,
            started: Instant::now(),
            cache_url,
            locates: Locates::new(ids.clone()),
            ids,
            events,
            workers: HashMap::new(),
            clients: HashMap::new(),
            pushes: Pushes::default(),
        }
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        while let Some(event) = events.recv().await {
            let now = unix_ms();
            if let Some(measurements) = &mut self.measurements {
                measurements.before(&event, now);
            }
            self.scheduler.set_time(self.started.elapsed());
            let actions = self.handle(event).await;
            let notes = self.scheduler.take_notes();
            if let Some(measurements) = &mut self.measurements {
                measurements.after(notes, &actions, now);
            }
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
                let mut actions = self.pushes.left(Holder::Worker(id));
                if let Some(worker) = self.workers.remove(&id) {
                    tracing::info!(worker = %worker.name, "worker left");
                }
                actions.extend(self.locates.worker_left(id));
                actions.extend(self.scheduler.remove_worker(id));
                actions
            }
            Event::Worker { id, message } => self.worker_message(id, message),
            Event::WorkerData { id, data } => {
                if let Some((push, data)) = decode_frame(&data)
                    && let Some(target) = self.pushes.target(Holder::Worker(id), push)
                {
                    self.forward(target, data).await;
                }
                Vec::new()
            }
            Event::ClientJoined { build, tx } => {
                self.clients.insert(build, Client { tx, machine: None });
                Vec::new()
            }
            Event::ClientLeft { build } => {
                let mut actions = self.pushes.left(Holder::Client(build));
                self.clients.remove(&build);
                self.locates.client_left(build);
                actions.extend(self.scheduler.client_gone(build));
                actions
            }
            Event::Client { build, message } => self.client_message(build, message),
            Event::ClientData { build, data } => {
                if let Some(target) = self.pushes.active(Holder::Client(build)) {
                    self.forward(target, &data).await;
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
            Event::QueryTimeout { build, query } => self.locates.timed_out(build, query),
        }
    }

    fn client_message(&mut self, build: BuildId, message: ClientMessage) -> Vec<Action> {
        let holder = Holder::Client(build);
        match message {
            ClientMessage::Submit {
                version,
                machine,
                priority,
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
                tracing::info!(build, ?priority, ?request, "build submitted");
                if let Some(client) = self.clients.get_mut(&build) {
                    client.machine = Some(machine);
                }
                self.scheduler.submit(build, priority, request)
            }
            ClientMessage::UploadDone => self.scheduler.upload_done(build),
            ClientMessage::Have { query, paths } => self.locates.have(holder, query, paths),
            ClientMessage::Push { push, paths } => self.start_push(holder, push, paths, Vec::new()),
            ClientMessage::PushDone { push } => self.pushes.done(holder, push),
            ClientMessage::Shared { share, error } => self.locates.shared(holder, share, error),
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
            WorkerMessage::Need { build, need, plan } => {
                self.scheduler.needed(id, build, need, plan)
            }
            WorkerMessage::Planned { build, drv, result } => {
                self.scheduler.planned(id, build, drv, result)
            }
            WorkerMessage::BuildLog { drv, line } => self.scheduler.build_log(&drv, &line),
            WorkerMessage::Built { drv, result } => self.scheduler.built(id, &drv, result),
            WorkerMessage::Stopped { drv } => self.scheduler.stopped(id, &drv),
            WorkerMessage::Push {
                push,
                paths,
                realised,
            } => self.start_push(holder, push, paths, realised),
            WorkerMessage::PushDone { push } => self.pushes.done(holder, push),
            WorkerMessage::Missing { upload, paths } => self.pushes.missing(id, upload, paths),
            WorkerMessage::Imported { upload, error } => self.pushes.imported(id, upload, error),
            WorkerMessage::Locate { build, paths } => self.locate(id, build, paths),
            WorkerMessage::Have { query, paths } => self.locates.have(holder, query, paths),
            WorkerMessage::Shared { share, error } => self.locates.shared(holder, share, error),
            WorkerMessage::Load { outside } => self.scheduler.loaded(id, outside),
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
        if !holders.is_empty()
            && let Some(events) = self.events.upgrade()
        {
            tokio::spawn(async move {
                tokio::time::sleep(QUERY_TIMEOUT).await;
                let _ = events.send(Event::QueryTimeout { build, query }).await;
            });
        }
        self.locates.start(worker, build, query, holders, paths)
    }

    fn start_push(
        &mut self,
        holder: Holder,
        push: PushId,
        paths: Vec<StorePath>,
        realised: Vec<Realised>,
    ) -> Vec<Action> {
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
        let import = Import {
            upload,
            paths,
            realised,
        };
        self.pushes.start(holder, push, cache_host, import)
    }

    async fn forward(&self, (upload, cache_host): (UploadId, WorkerId), data: &[u8]) {
        if let Some(cache_host) = self.workers.get(&cache_host)
            && cache_host
                .tx
                .send(Outgoing::Binary(encode_frame(upload, data)))
                .await
                .is_err()
        {
            tracing::debug!(upload, "cache host went away during a push");
        }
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
