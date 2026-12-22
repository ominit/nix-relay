use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use color_eyre::eyre::{Result, WrapErr, bail, ensure, eyre};
pub use nix_relay_protocol::InputOutputs;

mod aterm;
mod resolve;

pub use resolve::Resolved;

pub const STORE: &str = "/nix/store/";
const MAX_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub path: String,
    pub hash_algo: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derivation {
    pub outputs: BTreeMap<String, Output>,
    pub input_drvs: BTreeMap<String, InputOutputs>,
    pub input_srcs: BTreeSet<String>,
    pub system: String,
    pub builder: Vec<u8>,
    pub args: Vec<Vec<u8>>,
    pub env: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl Derivation {
    pub async fn read(path: &Path) -> Result<Self> {
        let shown = path.display();
        ensure!(
            path.extension().is_some_and(|extension| extension == "drv"),
            "{shown} is not a derivation"
        );
        let metadata = tokio::fs::symlink_metadata(path)
            .await
            .wrap_err_with(|| format!("reading {shown}"))?;
        ensure!(metadata.is_file(), "{shown} is not a regular file");
        ensure!(
            metadata.len() <= MAX_SIZE,
            "{shown} is too big to be a derivation"
        );
        let bytes = tokio::fs::read(path)
            .await
            .wrap_err_with(|| format!("reading {shown}"))?;
        aterm::parse(&bytes).wrap_err_with(|| format!("parsing {shown}"))
    }

    pub fn static_outputs(&self) -> BTreeMap<String, String> {
        self.outputs
            .iter()
            .filter(|(_, output)| !output.path.is_empty())
            .map(|(name, output)| (name.clone(), output.path.clone()))
            .collect()
    }

    pub fn is_impure(&self) -> bool {
        self.outputs.values().any(|output| output.hash == "impure")
    }

    pub fn has_unknown_outputs(&self) -> bool {
        self.outputs.values().any(|output| output.path.is_empty())
    }

    pub fn has_dynamic_inputs(&self) -> bool {
        self.input_drvs
            .values()
            .any(|wanted| !wanted.dynamic.is_empty())
    }

    pub fn required_features(&self) -> Vec<String> {
        match self.structured_attrs() {
            Some(attrs) => attrs
                .get("requiredSystemFeatures")
                .and_then(serde_json::Value::as_array)
                .map(|features| {
                    features
                        .iter()
                        .filter_map(|f| f.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            None => String::from_utf8_lossy(self.env("requiredSystemFeatures").unwrap_or_default())
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        }
    }

    pub fn prefer_local_build(&self) -> bool {
        match self.structured_attrs() {
            Some(attrs) => attrs
                .get("preferLocalBuild")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            None => self.env("preferLocalBuild") == Some(b"1"),
        }
    }

    fn env(&self, name: &str) -> Option<&[u8]> {
        self.env.get(name.as_bytes()).map(Vec::as_slice)
    }

    fn structured_attrs(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        serde_json::from_slice(self.env("__json")?).ok()
    }
}

#[cfg(test)]
mod tests;
