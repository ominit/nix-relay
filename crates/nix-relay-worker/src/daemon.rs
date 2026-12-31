use std::{
    collections::BTreeSet,
    io,
    process::Stdio,
    sync::{Mutex, MutexGuard, PoisonError},
};

use color_eyre::eyre::{Result, WrapErr, bail, ensure};
use nix_relay_protocol::{Realised, StorePath};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    process::{Child, ChildStdin, ChildStdout},
};

use nix_relay_store::drv::Resolved;

use crate::nix;

const SOCKET: &str = "/nix/var/nix/daemon-socket/socket";
const CLIENT_MAGIC: u64 = 0x6e69_7863;
const DAEMON_MAGIC: u64 = 0x6478_696f;
const PROTOCOL: u64 = (1 << 8) | 38;
const REALISATION_WITH_PATH: &str = "realisation-with-path-not-hash";

const ADD_TO_STORE: u64 = 7;
const SET_OPTIONS: u64 = 19;
const QUERY_PATH_INFO: u64 = 26;
const QUERY_VALID_PATHS: u64 = 31;
const ADD_MULTIPLE_TO_STORE: u64 = 44;
const REGISTER_DRV_OUTPUT: u64 = 42;
const QUERY_REALISATION: u64 = 43;

const LOG_LAST: u64 = 0x616c_7473;
const LOG_NEXT: u64 = 0x6f6c_6d67;
const LOG_ERROR: u64 = 0x6378_7470;
const LOG_START_ACTIVITY: u64 = 0x5354_5254;
const LOG_STOP_ACTIVITY: u64 = 0x5354_4f50;
const LOG_RESULT: u64 = 0x5253_4c54;

const MAX_STRING: u64 = 64 * 1024 * 1024;
const MOST_IDLE: usize = 8;

type Connection = Daemon<BufReader<OwnedReadHalf>, OwnedWriteHalf>;

static IDLE: Mutex<Vec<Connection>> = Mutex::new(Vec::new());

pub async fn add_derivation(resolved: &Resolved) -> Result<()> {
    let mut daemon = Daemon::open().await?;
    let mut request = Request::new(ADD_TO_STORE);
    request.string(resolved.name.as_bytes());
    request.string(b"text:sha256");
    request.strings(&resolved.references);
    request.number(0);
    request.frame(&resolved.contents);
    daemon.send(request).await?;
    let path = daemon.string().await?;
    ensure!(
        path == resolved.path,
        "Nix stored the resolved derivation as {path}, but {} was expected",
        resolved.path
    );
    Ok(())
}

pub async fn register_realisations(realised: &[Realised]) -> Result<()> {
    let mut daemon = Daemon::connect().await?;
    ensure!(
        daemon.realisation_with_path,
        "this version of Nix can't record content-addressed outputs"
    );
    for Realised { drv, output, path } in realised {
        daemon.forget_collected(drv, output).await;
        let mut request = Request::new(REGISTER_DRV_OUTPUT);
        request.string(drv.as_bytes());
        request.string(output.as_bytes());
        request.string(path.as_bytes());
        request.number(0);
        if let Err(error) = daemon.send(request).await {
            tracing::warn!(%drv, output, %path, "recording a content-addressed output failed: {error:#}");
        }
    }
    Ok(())
}

pub async fn forget_collected(drv: &str, outputs: &[String]) -> Result<()> {
    let mut daemon = Daemon::reuse().await?;
    for output in outputs {
        daemon.forget_collected(drv, output).await;
    }
    daemon.keep();
    Ok(())
}

pub async fn missing_paths(paths: BTreeSet<StorePath>) -> Result<BTreeSet<StorePath>> {
    if paths.is_empty() {
        return Ok(paths);
    }
    let mut daemon = Daemon::reuse().await?;
    let missing = daemon.missing(paths).await?;
    daemon.keep();
    Ok(missing)
}

pub async fn nar_size(
    paths: impl IntoIterator<Item = &StorePath, IntoIter: Send> + Send,
) -> Result<u64> {
    let mut daemon = Daemon::reuse().await?;
    let mut total = 0_u64;
    for path in paths {
        total = total.saturating_add(daemon.nar_size(path).await?);
    }
    daemon.keep();
    Ok(total)
}

pub struct Import(Daemon<BufReader<ChildStdout>, ChildStdin>);

impl Import {
    pub async fn start() -> Result<Self> {
        let mut daemon = Daemon::connect().await?;
        let mut request = Request::new(ADD_MULTIPLE_TO_STORE);
        request.number(0);
        request.number(1);
        daemon.write(request).await?;
        Ok(Self(daemon))
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        if !data.is_empty() {
            self.0.stdin.write_u64_le(data.len() as u64).await?;
            self.0.stdin.write_all(data).await?;
        }
        Ok(())
    }

    pub async fn finish(mut self) -> Result<()> {
        self.0.stdin.write_u64_le(0).await?;
        self.0.stdin.flush().await?;
        self.0.finish_logs().await
    }
}

fn idle() -> MutexGuard<'static, Vec<Connection>> {
    IDLE.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Request(Vec<u8>);

impl Request {
    fn new(operation: u64) -> Self {
        let mut request = Self(Vec::new());
        request.number(operation);
        request
    }

    fn number(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, value: &[u8]) {
        self.number(value.len() as u64);
        self.0.extend_from_slice(value);
        self.0.resize(self.0.len().next_multiple_of(8), 0);
    }

    fn strings(&mut self, values: &BTreeSet<String>) {
        self.number(values.len() as u64);
        for value in values {
            self.string(value.as_bytes());
        }
    }

    fn frame(&mut self, data: &[u8]) {
        self.number(data.len() as u64);
        self.0.extend_from_slice(data);
        self.number(0);
    }
}

impl Daemon<BufReader<OwnedReadHalf>, OwnedWriteHalf> {
    async fn open() -> Result<Self> {
        let (stdout, stdin) = UnixStream::connect(SOCKET)
            .await
            .wrap_err("connecting to the Nix daemon")?
            .into_split();
        let mut daemon = Self::greet(None, BufReader::new(stdout), stdin).await?;
        daemon.leave_garbage().await?;
        Ok(daemon)
    }

    async fn reuse() -> Result<Self> {
        loop {
            let last = idle().pop();
            match last {
                Some(daemon) if daemon.is_open() => return Ok(daemon),
                Some(_) => {}
                None => return Self::open().await,
            }
        }
    }

    fn keep(self) {
        let mut idle = idle();
        if idle.len() < MOST_IDLE {
            idle.push(self);
        }
    }

    fn is_open(&self) -> bool {
        self.stdout.buffer().is_empty()
            && self
                .stdout
                .get_ref()
                .try_read(&mut [0])
                .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    }
}

struct Daemon<R, W> {
    _child: Option<Child>,
    stdin: W,
    stdout: R,
    realisation_with_path: bool,
}

impl Daemon<BufReader<ChildStdout>, ChildStdin> {
    async fn connect() -> Result<Self> {
        let mut child = nix::command("nix")
            .args(["--option", "require-sigs", "false", "daemon", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .wrap_err("starting nix daemon --stdio")?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            bail!("nix daemon --stdio has no pipes");
        };
        Self::greet(Some(child), BufReader::new(stdout), stdin).await
    }
}

impl<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send> Daemon<R, W> {
    async fn greet(child: Option<Child>, stdout: R, stdin: W) -> Result<Self> {
        let mut daemon = Self {
            _child: child,
            stdin,
            stdout,
            realisation_with_path: false,
        };
        daemon
            .handshake()
            .await
            .wrap_err("talking to the Nix daemon")?;
        Ok(daemon)
    }

    async fn handshake(&mut self) -> Result<()> {
        let mut hello = Request::new(CLIENT_MAGIC);
        hello.number(PROTOCOL);
        self.write(hello).await?;
        ensure!(
            self.number().await? == DAEMON_MAGIC,
            "it did not answer like a Nix daemon"
        );
        let version = self.number().await?;
        ensure!(
            version >= PROTOCOL,
            "it speaks protocol {}.{}, but 1.38 is needed",
            version >> 8,
            version & 0xff
        );

        let mut features = Request(Vec::new());
        features.strings(&BTreeSet::from([REALISATION_WITH_PATH.to_owned()]));
        features.number(0);
        features.number(0);
        self.write(features).await?;
        for _ in 0..self.number().await? {
            self.realisation_with_path |= self.string().await? == REALISATION_WITH_PATH;
        }
        self.string().await?;
        self.number().await?;
        self.finish_logs().await
    }

    async fn leave_garbage(&mut self) -> Result<()> {
        let mut request = Request::new(SET_OPTIONS);
        for _ in 0..12 {
            request.number(0);
        }
        request.number(1);
        request.string(b"min-free");
        request.string(b"0");
        self.send(request).await
    }

    async fn forget_collected(&mut self, drv: &str, output: &str) {
        let forgotten = async {
            let Some(path) = self.realisation(drv, output).await? else {
                return Ok(());
            };
            if self.missing(BTreeSet::from([path])).await?.is_empty() {
                return Ok(());
            }
            let mut command = nix::command("nix");
            command.args(["store", "build-trace", "delete", &format!("{drv}^{output}")]);
            nix::output(command).await?;
            Ok::<_, color_eyre::Report>(())
        }
        .await;
        if let Err(error) = forgotten {
            tracing::warn!(%drv, output, "forgetting a collected output failed: {error:#}");
        }
    }

    async fn missing(&mut self, mut paths: BTreeSet<StorePath>) -> Result<BTreeSet<StorePath>> {
        let mut request = Request::new(QUERY_VALID_PATHS);
        request.strings(&paths);
        request.number(0);
        self.send(request).await?;
        for _ in 0..self.number().await? {
            paths.remove(&self.string().await?);
        }
        Ok(paths)
    }

    async fn nar_size(&mut self, path: &str) -> Result<u64> {
        let mut request = Request::new(QUERY_PATH_INFO);
        request.string(path.as_bytes());
        self.send(request).await?;
        ensure!(self.number().await? != 0, "{path} is not in the store");
        let (_deriver, _hash) = (self.string().await?, self.string().await?);
        self.skip_strings().await?;
        let _registered = self.number().await?;
        let size = self.number().await?;
        let _ultimate = self.number().await?;
        self.skip_strings().await?;
        let _content_address = self.string().await?;
        Ok(size)
    }

    async fn skip_strings(&mut self) -> Result<()> {
        for _ in 0..self.number().await? {
            self.string().await?;
        }
        Ok(())
    }

    async fn realisation(&mut self, drv: &str, output: &str) -> Result<Option<String>> {
        if !self.realisation_with_path {
            return Ok(None);
        }
        let mut request = Request::new(QUERY_REALISATION);
        request.string(drv.as_bytes());
        request.string(output.as_bytes());
        self.send(request).await?;
        if self.number().await? == 0 {
            return Ok(None);
        }
        let path = self.string().await?;
        self.skip_strings().await?;
        Ok(Some(path))
    }

    async fn send(&mut self, request: Request) -> Result<()> {
        self.write(request).await?;
        self.finish_logs().await
    }

    async fn write(&mut self, request: Request) -> Result<()> {
        self.stdin.write_all(&request.0).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn finish_logs(&mut self) -> Result<()> {
        loop {
            match self.number().await? {
                LOG_LAST => return Ok(()),
                LOG_NEXT => {
                    self.string().await?;
                }
                LOG_ERROR => {
                    self.string().await?;
                    self.number().await?;
                    self.string().await?;
                    let message = self.string().await?;
                    self.number().await?;
                    for _ in 0..self.number().await? {
                        self.number().await?;
                        self.string().await?;
                    }
                    bail!("{message}");
                }
                LOG_START_ACTIVITY => {
                    for _ in 0..3 {
                        self.number().await?;
                    }
                    self.string().await?;
                    self.fields().await?;
                    self.number().await?;
                }
                LOG_STOP_ACTIVITY => {
                    self.number().await?;
                }
                LOG_RESULT => {
                    self.number().await?;
                    self.number().await?;
                    self.fields().await?;
                }
                other => bail!("unknown log message {other:#x}"),
            }
        }
    }

    async fn fields(&mut self) -> Result<()> {
        for _ in 0..self.number().await? {
            match self.number().await? {
                0 => {
                    self.number().await?;
                }
                1 => {
                    self.string().await?;
                }
                other => bail!("unknown log field type {other}"),
            }
        }
        Ok(())
    }

    async fn number(&mut self) -> Result<u64> {
        Ok(self.stdout.read_u64_le().await?)
    }

    async fn string(&mut self) -> Result<String> {
        let length = self.number().await?;
        ensure!(length <= MAX_STRING, "refusing a string of {length} bytes");
        let length = usize::try_from(length)?;
        let mut bytes = vec![0; length.next_multiple_of(8)];
        self.stdout.read_exact(&mut bytes).await?;
        bytes.truncate(length);
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[cfg(test)]
mod tests;
