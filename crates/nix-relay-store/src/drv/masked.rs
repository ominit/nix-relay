use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::{Derivation, InputOutputs, Result, aterm, eyre, output_path_name, store_path};
use crate::hash::hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Masked {
    Unknown,
    Derivation(String),
    Fixed(BTreeMap<String, String>),
}

impl Derivation {
    pub fn is_fixed(&self) -> bool {
        self.outputs
            .values()
            .all(|output| !output.hash.is_empty() && output.hash != "impure")
    }

    fn mask_inputs(&self, input: &mut impl FnMut(&str) -> Result<Masked>) -> Result<Option<Self>> {
        let mut inputs: BTreeMap<String, InputOutputs> = BTreeMap::new();
        for (drv, wanted) in &self.input_drvs {
            if !wanted.dynamic.is_empty() {
                return Ok(None);
            }
            match input(drv)? {
                Masked::Unknown => return Ok(None),
                Masked::Derivation(hash) => inputs
                    .entry(hash)
                    .or_default()
                    .outputs
                    .extend(wanted.outputs.iter().cloned()),
                Masked::Fixed(hashes) => {
                    for output in &wanted.outputs {
                        let hash = hashes
                            .get(output)
                            .ok_or_else(|| eyre!("no hash for output '{output}' of {drv}"))?;
                        inputs
                            .entry(hash.clone())
                            .or_default()
                            .outputs
                            .insert("out".to_owned());
                    }
                }
            }
        }
        Ok(Some(Self {
            input_drvs: inputs,
            ..self.clone()
        }))
    }

    pub fn masked(&self, mut input: impl FnMut(&str) -> Result<Masked>) -> Result<Masked> {
        if self.is_fixed() {
            return Ok(Masked::Fixed(
                self.outputs
                    .iter()
                    .map(|(name, output)| {
                        let hash = Sha256::digest(format!(
                            "fixed:out:{}:{}:{}",
                            output.hash_algo, output.hash, output.path
                        ));
                        (name.clone(), hex(&hash))
                    })
                    .collect(),
            ));
        }
        if self.has_unknown_outputs() {
            return Ok(Masked::Unknown);
        }
        Ok(match self.mask_inputs(&mut input)? {
            Some(masked) => Masked::Derivation(hex(&Sha256::digest(aterm::unparse(&masked)))),
            None => Masked::Unknown,
        })
    }

    pub fn fill_in_output_paths(
        &mut self,
        name: &str,
        mut input: impl FnMut(&str) -> Result<Masked>,
    ) -> Result<()> {
        let Some(masked) = self.mask_inputs(&mut input)? else {
            return Ok(());
        };
        let hash = Sha256::digest(aterm::unparse(&masked));
        for (output, value) in &mut self.outputs {
            let path = store_path(
                &format!("output:{output}"),
                &hash,
                &output_path_name(name, output),
            );
            self.env
                .insert(output.clone().into_bytes(), path.clone().into_bytes());
            value.path = path;
        }
        Ok(())
    }

    pub fn contents(&self) -> Vec<u8> {
        aterm::unparse(self)
    }
}

pub fn placeholder(output: &str) -> String {
    format!(
        "/{}",
        super::nix32(&Sha256::digest(format!("nix-output:{output}")))
    )
}
