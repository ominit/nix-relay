use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

pub mod transfer;

pub const VERSION: u32 = 6;
pub const MAX_MESSAGE: usize = 1024 * 1024 * 1024;

const MACHINE_KEY: &[u8] = b"nix-relay machine";

pub type BuildId = u64;
pub type UploadId = u64;
pub type PushId = u64;
pub type QueryId = u64;
pub type ShareId = u64;
pub type NeedId = u64;
pub type StorePath = String;
pub type DrvPath = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BuildRequest {
    Flake {
        source: StorePath,
        source_info: serde_json::Map<String, serde_json::Value>,
        subdir: String,
        attributes: Vec<Vec<String>>,
        outputs: Option<String>,
        sources: Vec<StorePath>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Background,
    OnDemand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Submit {
        version: u32,
        machine: String,
        priority: Priority,
        request: BuildRequest,
    },
    UploadDone,
    Have {
        query: QueryId,
        paths: Vec<StorePath>,
    },
    Push {
        push: PushId,
        paths: Vec<StorePath>,
    },
    PushDone {
        push: PushId,
    },
    Shared {
        share: ShareId,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientEvent {
    Evaluating {
        worker: String,
    },
    Upload {
        paths: Vec<StorePath>,
    },
    Planned {
        derivations: usize,
    },
    Started {
        drv: DrvPath,
        worker: String,
    },
    Log {
        drv: Option<DrvPath>,
        line: String,
    },
    Built {
        drv: DrvPath,
    },
    Finished {
        outcome: Outcome,
    },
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    Succeeded {
        outputs: BTreeMap<String, StorePath>,
        cache: String,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerInfo {
    pub name: String,
    pub machine: String,
    pub systems: Vec<String>,
    pub features: Vec<String>,
    pub jobs: usize,
    pub cores: usize,
    pub memory: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    Register {
        version: u32,
        info: WorkerInfo,
    },
    Upload {
        build: BuildId,
        paths: Vec<StorePath>,
    },
    EvalLog {
        build: BuildId,
        line: String,
    },
    Evaluated {
        build: BuildId,
        result: EvalResult,
    },
    Need {
        build: BuildId,
        need: NeedId,
        plan: Plan,
    },
    Planned {
        build: BuildId,
        drv: DrvPath,
        result: EvalResult,
    },
    BuildLog {
        drv: DrvPath,
        line: String,
    },
    Built {
        drv: DrvPath,
        result: BuildResult,
    },
    Stopped {
        drv: DrvPath,
    },
    Push {
        push: PushId,
        paths: Vec<StorePath>,
        realised: Vec<Realised>,
    },
    PushDone {
        push: PushId,
    },
    Missing {
        upload: UploadId,
        paths: Vec<StorePath>,
    },
    Imported {
        upload: UploadId,
        error: Option<String>,
    },
    Locate {
        build: BuildId,
        paths: Vec<StorePath>,
    },
    Have {
        query: QueryId,
        paths: Vec<StorePath>,
    },
    Shared {
        share: ShareId,
        error: Option<String>,
    },
    Load {
        outside: Option<Load>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    pub millicores: u64,
    pub memory: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayMessage {
    Welcome {
        cache_url: String,
        cache_host: bool,
    },
    Eval {
        build: BuildId,
        request: BuildRequest,
    },
    Plan {
        build: BuildId,
        drv: DrvPath,
        outputs: BTreeSet<String>,
    },
    Needed {
        need: NeedId,
        outputs: BTreeMap<String, StorePath>,
    },
    UploadDone {
        upload: UploadId,
    },
    Build {
        job: Job,
    },
    Stop {
        drv: DrvPath,
    },
    Protect {
        build: BuildId,
        paths: Vec<StorePath>,
    },
    Release {
        build: BuildId,
    },
    Import {
        upload: UploadId,
        paths: Vec<StorePath>,
        realised: Vec<Realised>,
    },
    Missing {
        push: PushId,
        paths: Vec<StorePath>,
    },
    Pushed {
        push: PushId,
        error: Option<String>,
    },
    Located {
        build: BuildId,
        paths: Vec<StorePath>,
    },
    Query {
        query: QueryId,
        paths: Vec<StorePath>,
    },
    Share {
        share: ShareId,
        paths: Vec<StorePath>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub drv: DrvPath,
    pub outputs: BTreeMap<String, StorePath>,
    pub fetch: Vec<StorePath>,
    pub resolve: Option<Vec<Realised>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Realised {
    pub drv: DrvPath,
    pub output: String,
    pub path: StorePath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EvalResult {
    Planned { plan: Plan },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BuildResult {
    Succeeded {
        outputs: BTreeMap<String, StorePath>,
        usage: Option<Box<Usage>>,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub fetch: Duration,
    pub build: Duration,
    pub push: Duration,
    pub output_size: Option<u64>,
    pub cpu_user: Option<Duration>,
    pub cpu_system: Option<Duration>,
    pub sampled: Option<Sampled>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sampled {
    pub peak_millicores: u64,
    pub peak_memory: Option<u64>,
    pub read: Option<u64>,
    pub written: Option<u64>,
    pub cpu_wait: Option<Duration>,
    pub memory_wait: Option<Duration>,
    pub io_wait: Option<Duration>,
    pub slowed: Option<Duration>,
    pub others_percent: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub outputs: BTreeMap<String, PlannedOutput>,
    pub derivations: Vec<PlannedDerivation>,
    pub available: Vec<StorePath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedOutput {
    pub drv: DrvPath,
    pub path: Option<StorePath>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputOutputs {
    pub outputs: BTreeSet<String>,
    pub dynamic: BTreeMap<String, Self>,
}

impl InputOutputs {
    pub fn names(&self) -> BTreeSet<&String> {
        self.outputs.iter().chain(self.dynamic.keys()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedDerivation {
    pub drv: DrvPath,
    pub recipe: String,
    pub system: String,
    pub features: Vec<String>,
    pub outputs: BTreeMap<String, StorePath>,
    pub inputs: BTreeMap<DrvPath, InputOutputs>,
    pub known: Vec<Realised>,
    pub resolve: bool,
}

pub fn encode_frame(id: u64, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + data.len());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.extend_from_slice(data);
    frame
}

pub fn decode_frame(frame: &[u8]) -> Option<(u64, &[u8])> {
    let (id, data) = frame.split_first_chunk::<8>()?;
    Some((u64::from_be_bytes(*id), data))
}

pub fn machine_id() -> std::io::Result<String> {
    let id = std::fs::read_to_string("/etc/machine-id")?;
    let mut mac = Hmac::<Sha256>::new_from_slice(id.trim().as_bytes())
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    mac.update(MACHINE_KEY);
    Ok(mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn hostname() -> std::io::Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/hostname")?
        .trim()
        .to_owned())
}

pub fn store_path_name(path: &str) -> &str {
    let base = path.rsplit('/').next().unwrap_or(path);
    let name = base.split_once('-').map_or(base, |(_, name)| name);
    name.strip_suffix(".drv").unwrap_or(name)
}

pub fn nix_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '$' if chars.peek() == Some(&'{') => quoted.push_str("\\$"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests;
