use std::collections::BTreeSet;

use color_eyre::eyre::{Result, bail, ensure};

use crate::{
    drv::{STORE, store_path},
    hash::{Algorithm, Digest, NIX32},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Flat,
    NixArchive,
    Text,
    Git,
}

impl Method {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "flat" => Self::Flat,
            "recursive" | "nar" => Self::NixArchive,
            "text" => Self::Text,
            "git" => Self::Git,
            _ => return None,
        })
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Self::Flat => "",
            Self::NixArchive => "r:",
            Self::Text => "text:",
            Self::Git => "git:",
        }
    }

    pub fn with_algorithm(self, algorithm: Algorithm) -> String {
        format!("{}{}", self.prefix(), algorithm.name())
    }
}

pub fn store_hash(path: &[u8]) -> Option<&[u8]> {
    let (hash, name) = path.strip_prefix(STORE.as_bytes())?.split_at_checked(32)?;
    if !hash.iter().all(|c| NIX32.contains(c)) {
        return None;
    }
    check_name(std::str::from_utf8(name.strip_prefix(b"-")?).ok()?).ok()?;
    Some(hash)
}

pub fn check_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "name must not be empty");
    ensure!(
        name.len() <= 211,
        "name '{name}' must be no longer than 211 characters"
    );
    ensure!(
        !matches!(name.split('-').next(), Some("." | "..")),
        "name '{name}' is not valid"
    );
    if let Some(c) = name
        .chars()
        .find(|c| !c.is_ascii_alphanumeric() && !"+-._?=".contains(*c))
    {
        bail!("name '{name}' contains illegal character '{c}'");
    }
    Ok(())
}

pub fn fixed_output_path(
    name: &str,
    method: Method,
    digest: &Digest,
    references: &BTreeSet<String>,
) -> Result<String> {
    check_name(name)?;
    ensure!(
        digest.bytes.len() == digest.algorithm.size(),
        "wrong hash length for '{}'",
        digest.algorithm.name()
    );
    let kind = |kind: &str| {
        let mut kind = kind.to_owned();
        for reference in references {
            kind.push(':');
            kind.push_str(reference);
        }
        kind
    };
    if method == Method::Text {
        if digest.algorithm != Algorithm::Sha256 {
            bail!("text-hashed outputs must use sha256");
        }
        return Ok(store_path(&kind("text"), &digest.bytes, name));
    }
    if method == Method::Git && !matches!(digest.algorithm, Algorithm::Sha1 | Algorithm::Sha256) {
        bail!(
            "Git file ingestion must use SHA-1 or SHA-256 hash, but instead using: {}",
            digest.algorithm.name()
        );
    }
    if method == Method::NixArchive && digest.algorithm == Algorithm::Sha256 {
        return Ok(store_path(&kind("source"), &digest.bytes, name));
    }
    if !references.is_empty() {
        bail!("fixed output derivation '{name}' is not allowed to refer to other store paths");
    }
    let inner = Algorithm::Sha256.digest(
        format!(
            "fixed:out:{}:{}:",
            method.with_algorithm(digest.algorithm),
            digest.base16()
        )
        .as_bytes(),
    );
    Ok(store_path("output:out", &inner.bytes, name))
}
