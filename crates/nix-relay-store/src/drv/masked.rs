use std::collections::BTreeMap;

use super::{Derivation, InputOutputs, Result, aterm, eyre, output_path_name, store_path};
use crate::hash::{hex, sha256};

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

    fn mask_inputs(
        &self,
        input: &mut impl FnMut(&str) -> Result<Masked>,
    ) -> Result<Option<BTreeMap<String, InputOutputs>>> {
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
        Ok(Some(inputs))
    }

    pub fn masked(&self, mut input: impl FnMut(&str) -> Result<Masked>) -> Result<Masked> {
        if self.is_fixed() {
            return Ok(Masked::Fixed(
                self.outputs
                    .iter()
                    .map(|(name, output)| {
                        let hash = sha256(format!(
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
            Some(inputs) => Masked::Derivation(hex(&sha256(aterm::unparse(self, &inputs)))),
            None => Masked::Unknown,
        })
    }

    pub fn fill_in_output_paths(
        &mut self,
        name: &str,
        mut input: impl FnMut(&str) -> Result<Masked>,
    ) -> Result<()> {
        let Some(inputs) = self.mask_inputs(&mut input)? else {
            return Ok(());
        };
        let hash = sha256(aterm::unparse(self, &inputs));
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
        aterm::unparse(self, &self.input_drvs)
    }
}

pub fn placeholder(output: &str) -> String {
    format!("/{}", super::nix32(&sha256(format!("nix-output:{output}"))))
}
