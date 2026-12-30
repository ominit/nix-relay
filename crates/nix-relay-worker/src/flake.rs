use std::{collections::BTreeMap, path::Path};

use base64::{Engine, prelude::BASE64_STANDARD};
use color_eyre::eyre::{Result, WrapErr};
use nix_relay_protocol::{StorePath, nix_string};
use serde_json::{Map, Value, json};

use nix_relay_store::drv;

pub async fn stored_inputs(
    source: &str,
    subdir: &str,
    sources: &[StorePath],
) -> Result<BTreeMap<String, StorePath>> {
    let path = Path::new(source).join(subdir).join("flake.lock");
    match tokio::fs::read(&path).await {
        Ok(lock) => {
            let lock = serde_json::from_slice(&lock)
                .wrap_err_with(|| format!("parsing {}", path.display()))?;
            Ok(locked_paths(&lock, sources))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
    }
}

fn locked_paths(lock: &Value, sources: &[StorePath]) -> BTreeMap<String, StorePath> {
    lock.get("nodes")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .filter_map(|node| node.pointer("/locked/narHash")?.as_str())
        .filter_map(|nar_hash| Some((nar_hash.to_owned(), source_path(nar_hash)?)))
        .filter(|(_, path)| sources.contains(path))
        .collect()
}

fn source_path(nar_hash: &str) -> Option<StorePath> {
    let hash = BASE64_STANDARD
        .decode(nar_hash.strip_prefix("sha256-")?)
        .ok()?;
    Some(drv::store_path("source", &hash, "source"))
}

pub fn expr(
    source: &str,
    source_info: &Map<String, Value>,
    subdir: &str,
    attributes: &[Vec<String>],
    explicit_outputs: bool,
    stored: &BTreeMap<String, StorePath>,
) -> String {
    let args = json!({
        "source": source,
        "sourceInfo": source_info,
        "subdir": subdir,
        "attributes": attributes,
        "explicitOutputs": explicit_outputs,
        "stored": stored,
    });
    format!(
        "({}) (builtins.fromJSON {})",
        include_str!("eval.nix"),
        nix_string(&args.to_string())
    )
}

#[cfg(test)]
mod tests;
