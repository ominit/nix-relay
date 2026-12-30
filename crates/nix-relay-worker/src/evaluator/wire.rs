use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
};

use nix_relay_protocol::{DrvPath, StorePath};
use serde::{Deserialize, Serialize};

pub const JSON: u8 = 0;
pub const DERIVATION: u8 = 1;
pub const DATA: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Language {
    pub system: String,
    pub pipe_operators: bool,
    pub import_from_derivation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub drv: DrvPath,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Evaluate {
        expr: String,
        outputs: Option<String>,
        language: Language,
    },
    Realised {
        paths: Vec<StorePath>,
    },
    Closure {
        paths: Vec<DrvPath>,
    },
    Export {
        paths: BTreeSet<StorePath>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Evaluated {
        drv: DrvPath,
        outputs: BTreeSet<String>,
    },
    Realise {
        outputs: Vec<Output>,
    },
    Closure {
        paths: BTreeSet<StorePath>,
    },
    Exported,
    Failed {
        error: String,
    },
}

pub enum Frame {
    Answer(Answer),
    Derivation { path: DrvPath, contents: Vec<u8> },
    Data(Vec<u8>),
}

impl Frame {
    pub fn parse(kind: u8, payload: Vec<u8>) -> Option<Self> {
        match kind {
            JSON => serde_json::from_slice(&payload).ok().map(Self::Answer),
            DERIVATION => {
                let split = payload.iter().position(|byte| *byte == 0)?;
                let (path, contents) = payload.split_at_checked(split)?;
                Some(Self::Derivation {
                    path: String::from_utf8(path.to_vec()).ok()?,
                    contents: contents.get(1..)?.to_vec(),
                })
            }
            DATA => Some(Self::Data(payload)),
            _ => None,
        }
    }
}

pub fn write(out: &mut impl Write, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    out.write_all(&[kind])?;
    out.write_all(&(length as u64).to_le_bytes())?;
    for part in parts {
        out.write_all(part)?;
    }
    Ok(())
}

pub fn read_request(input: &mut impl Read) -> io::Result<Option<Request>> {
    let mut kind = [0];
    if input.read(&mut kind)? == 0 {
        return Ok(None);
    }
    let mut length = [0; 8];
    input.read_exact(&mut length)?;
    let mut payload = Vec::new();
    input
        .take(u64::from_le_bytes(length))
        .read_to_end(&mut payload)?;
    Ok(Some(serde_json::from_slice(&payload)?))
}
