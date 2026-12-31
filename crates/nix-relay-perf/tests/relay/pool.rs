use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    error::Error,
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt, StreamExt, stream::SplitStream};
use nix_relay_protocol::{
    BuildId, BuildRequest, BuildResult, ClientEvent, ClientMessage, DrvPath, EvalResult,
    InputOutputs, Job, Outcome, Plan, PlannedDerivation, PlannedOutput, Priority, RelayMessage,
    UploadId, Usage, VERSION, WorkerInfo, WorkerMessage,
};
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, oneshot},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite::Message,
};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CACHE_HOST: &str = "cache";
const JOBS: usize = 8;

pub struct Pool {
    address: String,
    shared: Arc<Shared>,
    _state: TempDir,
}

struct Shared {
    plans: HashMap<String, Plan>,
    log: Vec<String>,
    permits: Semaphore,
}

impl Pool {
    pub async fn start(plans: Vec<(&str, Plan)>, permits: usize, log: Vec<String>) -> Result<Self> {
        let state = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("ws://{}", listener.local_addr()?);
        let directory = state.path().to_owned();
        tokio::spawn(async move {
            let url = "http://cache".to_owned();
            nix_relay_server::serve(listener, url, CACHE_HOST.to_owned(), Some(&directory)).await
        });
        let plans = plans
            .into_iter()
            .map(|(name, plan)| (name.to_owned(), plan));
        let shared = Arc::new(Shared {
            plans: plans.collect(),
            log,
            permits: Semaphore::new(permits),
        });
        for name in [CACHE_HOST, "second", "third"] {
            let socket = join(&address, name).await?;
            tokio::spawn(work(socket, shared.clone()));
        }
        Ok(Self {
            address,
            shared,
            _state: state,
        })
    }

    pub fn allow(&self, builds: usize) {
        self.shared.permits.add_permits(builds);
    }

    pub async fn client(&self) -> Result<Client> {
        let (socket, _) =
            connect_async_with_config(format!("{}/client", self.address), None, true).await?;
        Ok(Client { socket })
    }

    pub async fn submit(&self, plan: &str) -> Result<Client> {
        let mut client = self.client().await?;
        client
            .send(&ClientMessage::Submit {
                version: VERSION,
                machine: "laptop".to_owned(),
                priority: Priority::OnDemand,
                request: BuildRequest::Flake {
                    source: plan.to_owned(),
                    source_info: serde_json::Map::new(),
                    subdir: String::new(),
                    attributes: Vec::new(),
                    outputs: None,
                    sources: Vec::new(),
                },
            })
            .await?;
        Ok(client)
    }
}

pub struct Client {
    pub socket: Socket,
}

impl Client {
    pub async fn send(&mut self, message: &ClientMessage) -> Result<()> {
        let text = serde_json::to_string(message)?;
        Ok(self.socket.send(Message::Text(text.into())).await?)
    }

    pub async fn event(&mut self) -> Result<ClientEvent> {
        while let Some(message) = self.socket.next().await {
            if let Message::Text(text) = message? {
                return Ok(serde_json::from_str(&text)?);
            }
        }
        Err("the relay closed the connection".into())
    }

    pub async fn planned(&mut self) -> Result<usize> {
        loop {
            if let ClientEvent::Planned { derivations } = self.event().await? {
                return Ok(derivations);
            }
        }
    }

    pub async fn built(&mut self, steps: usize) -> Result<()> {
        let mut built = 0;
        while built < steps {
            if let ClientEvent::Built { .. } = self.event().await? {
                built += 1;
            }
        }
        Ok(())
    }

    pub async fn finished(&mut self) -> Result<Finished> {
        let (mut built, mut lines) = (0, 0);
        loop {
            let event = self.event().await?;
            if let ClientEvent::Built { .. } = event {
                built += 1;
            } else if let ClientEvent::Log { .. } = event {
                lines += 1;
            } else if let ClientEvent::Finished { outcome } = event {
                return match outcome {
                    Outcome::Succeeded { .. } => Ok(Finished { built, lines }),
                    Outcome::Failed { error } => Err(error.into()),
                };
            }
        }
    }
}

pub struct Finished {
    pub built: usize,
    pub lines: usize,
}

async fn join(address: &str, name: &str) -> Result<Socket> {
    let (mut socket, _) =
        connect_async_with_config(format!("{address}/worker"), None, true).await?;
    let register = WorkerMessage::Register {
        version: VERSION,
        info: WorkerInfo {
            name: name.to_owned(),
            machine: name.to_owned(),
            systems: vec!["x86_64-linux".to_owned()],
            features: vec!["big-parallel".to_owned()],
            jobs: JOBS,
            cores: JOBS,
            memory: 32 << 30,
        },
    };
    let register = serde_json::to_string(&register)?;
    socket.send(Message::Text(register.into())).await?;
    while let Some(message) = socket.next().await {
        if let Message::Text(_) = message? {
            return Ok(socket);
        }
    }
    Err("the relay refused a worker".into())
}

async fn work(socket: Socket, shared: Arc<Shared>) -> Result<()> {
    let (mut sink, stream) = socket.split();
    let (out, mut outgoing) = mpsc::channel::<WorkerMessage>(1024);
    let writer = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            let text = serde_json::to_string(&message)?;
            sink.feed(Message::Text(text.into())).await?;
            if outgoing.is_empty() {
                sink.flush().await?;
            }
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    });
    let result = answer(stream, &out, &shared).await;
    writer.abort();
    result
}

async fn answer(
    mut stream: SplitStream<Socket>,
    out: &mpsc::Sender<WorkerMessage>,
    shared: &Arc<Shared>,
) -> Result<()> {
    let mut stops: HashMap<DrvPath, oneshot::Sender<()>> = HashMap::new();
    while let Some(message) = stream.next().await {
        let Message::Text(text) = message? else {
            continue;
        };
        let message: RelayMessage = serde_json::from_str(&text)?;
        if let RelayMessage::Eval { build, request } = message {
            out.send(evaluated(shared, build, request)?).await?;
        } else if let RelayMessage::Import { upload, paths, .. } = message {
            let missing = WorkerMessage::Missing { upload, paths };
            out.send(missing).await?;
        } else if let RelayMessage::UploadDone { upload } = message {
            out.send(imported(upload)).await?;
        } else if let RelayMessage::Build { job } = message {
            let (stop, stopped) = oneshot::channel();
            stops.insert(job.drv.clone(), stop);
            tokio::spawn(build(job, stopped, out.clone(), shared.clone()));
        } else if let RelayMessage::Stop { drv } = message
            && let Some(stop) = stops.remove(&drv)
        {
            let _ = stop.send(());
        }
    }
    Ok(())
}

const fn imported(upload: UploadId) -> WorkerMessage {
    WorkerMessage::Imported {
        upload,
        error: None,
    }
}

fn evaluated(shared: &Shared, build: BuildId, request: BuildRequest) -> Result<WorkerMessage> {
    let BuildRequest::Flake { source, .. } = request;
    let plan = shared.plans.get(&source).ok_or("an unknown plan")?.clone();
    let result = EvalResult::Planned { plan };
    Ok(WorkerMessage::Evaluated { build, result })
}

async fn build(
    job: Job,
    mut stopped: oneshot::Receiver<()>,
    out: mpsc::Sender<WorkerMessage>,
    shared: Arc<Shared>,
) -> Result<()> {
    let drv = job.drv;
    tokio::select! {
        permit = shared.permits.acquire() => permit?.forget(),
        Ok(()) = &mut stopped => {
            return Ok(out.send(WorkerMessage::Stopped { drv }).await?);
        }
    }
    for line in &shared.log {
        let line = line.clone();
        let drv = drv.clone();
        out.send(WorkerMessage::BuildLog { drv, line }).await?;
    }
    let time = Duration::from_millis(500 + drv.len() as u64 * 100);
    let usage = Usage {
        fetch: Duration::from_millis(20),
        build: time,
        push: Duration::from_millis(50),
        output_size: Some(1 << 20),
        cpu_user: Some(time),
        cpu_system: Some(Duration::from_millis(100)),
        sampled: None,
    };
    let result = BuildResult::Succeeded {
        outputs: job.outputs,
        usage: Some(Box::new(usage)),
    };
    Ok(out.send(WorkerMessage::Built { drv, result }).await?)
}

pub fn workspace(names: &[(&str, usize)]) -> Plan {
    let mut derivations: Vec<PlannedDerivation> = Vec::new();
    for &(name, steps) in names {
        let first = derivations.len();
        for index in 0..steps {
            let inputs = [40, 60, 150, 600]
                .iter()
                .filter_map(|&back| derivations.get(first + index.checked_sub(back)?))
                .map(|input| (input.drv.clone(), out()))
                .collect();
            derivations.push(step(&format!("{name}-{index}"), inputs));
        }
    }
    plan(derivations)
}

pub fn unrelated(steps: usize) -> Plan {
    let steps = 0..steps;
    plan(
        steps
            .map(|index| step(&format!("step-{index}"), BTreeMap::new()))
            .collect(),
    )
}

fn plan(derivations: Vec<PlannedDerivation>) -> Plan {
    let outputs = derivations.last().map(|last| {
        let output = PlannedOutput {
            drv: last.drv.clone(),
            path: last.outputs.get("out").cloned(),
        };
        ("out".to_owned(), output)
    });
    Plan {
        outputs: outputs.into_iter().collect(),
        derivations,
        available: Vec::new(),
    }
}

fn out() -> InputOutputs {
    InputOutputs {
        outputs: BTreeSet::from(["out".to_owned()]),
        dynamic: BTreeMap::new(),
    }
}

fn step(name: &str, inputs: BTreeMap<DrvPath, InputOutputs>) -> PlannedDerivation {
    let path = format!("/nix/store/{:0>32}-{name}", name.replace('-', "0"));
    PlannedDerivation {
        drv: format!("{path}.drv"),
        recipe: name.to_owned(),
        system: "x86_64-linux".to_owned(),
        features: Vec::new(),
        outputs: BTreeMap::from([("out".to_owned(), path)]),
        inputs,
        known: Vec::new(),
        resolve: false,
    }
}
