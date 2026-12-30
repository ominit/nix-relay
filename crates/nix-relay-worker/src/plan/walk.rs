use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

use color_eyre::eyre::{Result, eyre};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared, try_join_all},
};
use nix_relay_protocol::{InputOutputs, Realised};

use super::Caches;
use crate::evaluator::Derivations;
use nix_relay_store::drv::Derivation;

type Known = Result<Arc<BTreeMap<String, String>>, Arc<str>>;

pub struct Walk {
    caches: Arc<Caches>,
    evaluated: Arc<Derivations>,
    drvs: Mutex<HashMap<String, Arc<Derivation>>>,
    outputs: Mutex<HashMap<String, Shared<BoxFuture<'static, Known>>>>,
}

impl Walk {
    pub fn new(caches: Arc<Caches>, evaluated: Arc<Derivations>) -> Self {
        Self {
            caches,
            evaluated,
            drvs: Mutex::default(),
            outputs: Mutex::default(),
        }
    }

    pub async fn derivation(&self, path: &str) -> Result<Arc<Derivation>> {
        if let Some(derivation) = self.evaluated.get(path) {
            return Ok(derivation.clone());
        }
        if let Some(derivation) = self
            .drvs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
        {
            return Ok(derivation.clone());
        }
        let derivation = Arc::new(Derivation::read(&self.caches.file(path)?).await?);
        self.drvs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned(), derivation.clone());
        Ok(derivation)
    }

    pub async fn outputs(self: &Arc<Self>, drv: &str) -> Result<Arc<BTreeMap<String, String>>> {
        self.shared_outputs(drv)
            .await
            .map_err(|error| eyre!("{error}"))
    }

    fn shared_outputs(self: &Arc<Self>, drv: &str) -> Shared<BoxFuture<'static, Known>> {
        self.outputs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(drv.to_owned())
            .or_insert_with(|| {
                let task = tokio::spawn(self.clone().find_outputs(drv.to_owned()));
                async move {
                    match task.await {
                        Ok(Ok(outputs)) => Ok(Arc::new(outputs)),
                        Ok(Err(error)) => Err(format!("{error:#}").into()),
                        Err(error) => Err(error.to_string().into()),
                    }
                }
                .boxed()
                .shared()
            })
            .clone()
    }

    fn find_outputs(
        self: Arc<Self>,
        path: String,
    ) -> BoxFuture<'static, Result<BTreeMap<String, String>>> {
        async move {
            let derivation = self.derivation(&path).await?;
            let mut outputs = derivation.static_outputs();
            if outputs.len() == derivation.outputs.len() || derivation.is_impure() {
                return Ok(outputs);
            }
            let Some(inputs) = self.inputs(&derivation.input_drvs).await? else {
                return Ok(outputs);
            };
            let resolved = derivation.resolve(&path, &inputs)?;
            outputs.extend(resolved.outputs);
            let unknown = derivation
                .outputs
                .keys()
                .filter(|output| !outputs.contains_key(*output));
            let found = futures_util::future::join_all(unknown.map(|output| {
                let resolved = &resolved.path;
                async {
                    let path = self.caches.realisation(resolved, output).await?;
                    Some((output.clone(), path))
                }
            }))
            .await;
            outputs.extend(found.into_iter().flatten());
            Ok(outputs)
        }
        .boxed()
    }

    pub async fn inputs(
        self: &Arc<Self>,
        inputs: &BTreeMap<String, InputOutputs>,
    ) -> Result<Option<Vec<Realised>>> {
        let found = try_join_all(
            inputs
                .iter()
                .map(|(drv, wanted)| self.input(drv.clone(), wanted)),
        )
        .await?;
        Ok(found
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .map(|found| found.into_iter().flatten().collect()))
    }

    fn input<'a>(
        self: &'a Arc<Self>,
        drv: String,
        wanted: &'a InputOutputs,
    ) -> BoxFuture<'a, Result<Option<Vec<Realised>>>> {
        async move {
            let outputs = self.outputs(&drv).await?;
            let mut found = Vec::new();
            for output in wanted.names() {
                let Some(path) = outputs.get(output) else {
                    return Ok(None);
                };
                found.push(Realised {
                    drv: drv.clone(),
                    output: output.clone(),
                    path: path.clone(),
                });
                if let Some(inner) = wanted.dynamic.get(output) {
                    if !self.caches.fetch(path).await {
                        return Ok(None);
                    }
                    match self.input(path.clone(), inner).await? {
                        Some(inner) => found.extend(inner),
                        None => return Ok(None),
                    }
                }
            }
            Ok(Some(found))
        }
        .boxed()
    }
}
