use std::collections::BTreeSet;

use color_eyre::eyre::{Result, bail};

use crate::{
    drv::store_path,
    hash::{Algorithm, Digest},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

pub fn fixed_output_path(
    name: &str,
    method: Method,
    digest: &Digest,
    references: &BTreeSet<String>,
) -> Result<String> {
    let kind = |kind: &str| {
        references.iter().fold(kind.to_owned(), |kind, reference| {
            format!("{kind}:{reference}")
        })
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
