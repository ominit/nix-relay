use std::collections::{BTreeMap, BTreeSet, HashMap};

use nix_relay_protocol::Realised;
use sha2::{Digest, Sha256};

use super::{Derivation, InputOutputs, Result, STORE, aterm, bail, eyre};

const NIX32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
const PLACEHOLDER: usize = 53;

pub struct Resolved {
    pub path: String,
    pub name: String,
    pub contents: Vec<u8>,
    pub references: BTreeSet<String>,
    pub outputs: BTreeMap<String, String>,
    pub impure: bool,
}

impl Derivation {
    pub fn needs_resolution(&self) -> bool {
        self.has_unknown_outputs() || self.has_dynamic_inputs()
    }

    pub fn resolve(&self, drv_path: &str, realised: &[Realised]) -> Result<Resolved> {
        let paths: HashMap<(&str, &str), &str> = realised
            .iter()
            .map(|r| ((r.drv.as_str(), r.output.as_str()), r.path.as_str()))
            .collect();
        let mut rewrites = HashMap::new();
        let mut input_srcs = self.input_srcs.clone();
        for (input, outputs) in &self.input_drvs {
            realise(input, outputs, None, &paths, &mut |placeholder, path| {
                rewrites.insert(placeholder, path.to_owned());
                input_srcs.insert(path.to_owned());
            })?;
        }

        let rewrite = |value: &[u8]| rewrite(value, &rewrites);
        let mut resolved = Self {
            outputs: self.outputs.clone(),
            input_drvs: BTreeMap::new(),
            input_srcs,
            system: self.system.clone(),
            builder: rewrite(&self.builder),
            args: self.args.iter().map(|arg| rewrite(arg)).collect(),
            env: self
                .env
                .iter()
                .map(|(key, value)| (rewrite(key), rewrite(value)))
                .collect(),
        };

        let name = drv_name(drv_path)?;
        resolved.fill_in_outputs(name);
        let contents = aterm::unparse(&resolved);
        let file_name = format!("{name}.drv");
        let kind = resolved
            .input_srcs
            .iter()
            .fold("text".to_owned(), |kind, reference| {
                format!("{kind}:{reference}")
            });
        Ok(Resolved {
            path: store_path(&kind, &Sha256::digest(&contents), &file_name),
            name: file_name,
            contents,
            references: resolved.input_srcs.clone(),
            outputs: resolved.static_outputs(),
            impure: resolved.is_impure(),
        })
    }

    fn fill_in_outputs(&mut self, name: &str) {
        let deferred: Vec<String> = self
            .outputs
            .iter()
            .filter(|(_, output)| output.path.is_empty() && output.hash_algo.is_empty())
            .map(|(output, _)| output.clone())
            .collect();
        if deferred.is_empty() {
            return;
        }
        for output in &deferred {
            if let Some(value) = self.env.get_mut(output.as_bytes()) {
                value.clear();
            }
        }
        let hash = Sha256::digest(aterm::unparse(self));
        for output in deferred {
            let path = store_path(
                &format!("output:{output}"),
                &hash,
                &output_path_name(name, &output),
            );
            self.env
                .insert(output.clone().into_bytes(), path.clone().into_bytes());
            if let Some(output) = self.outputs.get_mut(&output) {
                output.path = path;
            }
        }
    }
}

fn realise(
    drv: &str,
    wanted: &InputOutputs,
    computed: Option<&[u8]>,
    paths: &HashMap<(&str, &str), &str>,
    found: &mut impl FnMut(Vec<u8>, &str),
) -> Result<()> {
    let hash = |output: &str| placeholder_hash(drv, output, computed);
    let find = |output: &str| {
        paths
            .get(&(drv, output))
            .copied()
            .ok_or_else(|| eyre!("the path of {drv}^{output} is not known yet"))
    };
    for output in &wanted.outputs {
        let mut placeholder = b"/".to_vec();
        placeholder.extend_from_slice(nix32(&hash(output)?).as_bytes());
        found(placeholder, find(output)?);
    }
    for (output, inner) in &wanted.dynamic {
        realise(find(output)?, inner, Some(&hash(output)?), paths, found)?;
    }
    Ok(())
}

fn placeholder_hash(drv: &str, output: &str, computed: Option<&[u8]>) -> Result<Vec<u8>> {
    let clear = match computed {
        Some(parent) => format!("nix-computed-output:{}:{output}", nix32(&compress(parent))),
        None => {
            let (hash, _) = split(drv)?;
            format!(
                "nix-upstream-output:{hash}:{}",
                output_path_name(drv_name(drv)?, output)
            )
        }
    };
    Ok(Sha256::digest(clear).to_vec())
}

pub fn output_placeholder(drv: &str, outputs: &[&str]) -> Result<String> {
    let mut computed: Option<Vec<u8>> = None;
    for output in outputs {
        computed = Some(placeholder_hash(drv, output, computed.as_deref())?);
    }
    Ok(format!("/{}", nix32(&computed.unwrap_or_default())))
}

fn rewrite(value: &[u8], rewrites: &HashMap<Vec<u8>, String>) -> Vec<u8> {
    let mut result = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'/'
            && let Some((candidate, after)) = rest.split_at_checked(PLACEHOLDER)
            && let Some(path) = rewrites.get(candidate)
        {
            result.extend_from_slice(path.as_bytes());
            rest = after;
        } else {
            result.push(byte);
            rest = tail;
        }
    }
    result
}

pub fn store_path(kind: &str, hash: &[u8], name: &str) -> String {
    let hash = hash.iter().fold(String::with_capacity(64), |hex, byte| {
        format!("{hex}{byte:02x}")
    });
    let store = STORE.trim_end_matches('/');
    let digest = Sha256::digest(format!("{kind}:sha256:{hash}:{store}:{name}"));
    format!("{STORE}{}-{name}", nix32(&compress(&digest)))
}

fn split(path: &str) -> Result<(&str, &str)> {
    path.rsplit('/')
        .next()
        .and_then(|base| base.split_once('-'))
        .ok_or_else(|| eyre!("{path} is not a store path"))
}

fn drv_name(path: &str) -> Result<&str> {
    let (_, name) = split(path)?;
    match name.strip_suffix(".drv") {
        Some(name) => Ok(name),
        None => bail!("{path} is not a derivation"),
    }
}

pub(super) fn output_path_name(name: &str, output: &str) -> String {
    if output == "out" {
        name.to_owned()
    } else {
        format!("{name}-{output}")
    }
}

fn compress(hash: &[u8]) -> [u8; 20] {
    let mut compressed = [0; 20];
    for chunk in hash.chunks(20) {
        for (target, byte) in compressed.iter_mut().zip(chunk) {
            *target ^= byte;
        }
    }
    compressed
}

pub fn nix32(bytes: &[u8]) -> String {
    let length = (bytes.len() * 8).div_ceil(5);
    (0..length)
        .rev()
        .filter_map(|n| {
            let bit = n * 5;
            let low = u16::from(bytes.get(bit / 8).copied().unwrap_or_default());
            let high = u16::from(bytes.get(bit / 8 + 1).copied().unwrap_or_default());
            let digit = ((low | (high << 8)) >> (bit % 8)) & 0x1f;
            NIX32.get(usize::from(digit)).copied().map(char::from)
        })
        .collect()
}

#[cfg(test)]
mod tests;
