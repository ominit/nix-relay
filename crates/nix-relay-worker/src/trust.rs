use std::collections::HashMap;

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use base64::{Engine, prelude::BASE64_STANDARD};
use color_eyre::eyre::{Result, WrapErr, eyre};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(untagged)]
enum Signature {
    Text(String),
    #[serde(rename_all = "camelCase")]
    Fields {
        key_name: String,
        sig: String,
    },
}

impl Signature {
    fn parts(&self) -> Option<(&str, &str)> {
        match self {
            Self::Text(text) => text.split_once(':'),
            Self::Fields { key_name, sig } => Some((key_name, sig)),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trace {
    pub out_path: String,
    #[serde(default)]
    signatures: Vec<Signature>,
}

#[derive(Default)]
pub struct Keys(HashMap<String, Vec<u8>>);

impl Keys {
    pub fn parse(keys: &str) -> Result<Self> {
        keys.split_whitespace()
            .map(|key| {
                let (name, key) = key
                    .split_once(':')
                    .ok_or_else(|| eyre!("the public key {key} has no name"))?;
                let key = BASE64_STANDARD
                    .decode(key)
                    .wrap_err_with(|| format!("decoding the public key {name}"))?;
                Ok((name.to_owned(), key))
            })
            .collect::<Result<_>>()
            .map(Self)
    }

    pub fn trust(&self, drv: &str, output: &str, trace: &Trace) -> bool {
        let signed = json!({
            "key": { "drvPath": drv, "outputName": output },
            "value": { "outPath": trace.out_path },
        })
        .to_string();
        trace
            .signatures
            .iter()
            .filter_map(Signature::parts)
            .any(|(name, signature)| {
                let Some(key) = self.0.get(name) else {
                    return false;
                };
                BASE64_STANDARD.decode(signature).is_ok_and(|signature| {
                    UnparsedPublicKey::new(&ED25519, key)
                        .verify(signed.as_bytes(), &signature)
                        .is_ok()
                })
            })
    }
}

#[cfg(test)]
mod tests;
