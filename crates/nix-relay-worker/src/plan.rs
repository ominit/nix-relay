use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use color_eyre::eyre::{Result, bail};
use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use nix_relay_protocol::{InputOutputs, Plan, PlannedDerivation, PlannedOutput, Realised};
use tokio::task::JoinSet;

use self::{ahead::look_ahead, walk::Walk};
pub use self::{
    caches::{Caches, cache_urls},
    walk::Known,
};

mod ahead;
mod caches;
mod walk;

pub type Roots = Vec<(String, BTreeSet<String>)>;

pub trait Locator {
    fn locate(&self, paths: Vec<String>) -> impl Future<Output = Vec<String>> + Send;
}

pub struct NoLocator;

impl Locator for NoLocator {
    fn locate(&self, _: Vec<String>) -> impl Future<Output = Vec<String>> + Send {
        std::future::ready(Vec::new())
    }
}

pub struct Planner {
    pub caches: Arc<Caches>,
}

struct Check {
    drv: String,
    paths: Option<Vec<String>>,
    available: bool,
}

impl Planner {
    pub fn new(caches: Caches) -> Self {
        Self {
            caches: Arc::new(caches),
        }
    }

    pub async fn plan_dynamic(&self, drv: String, outputs: BTreeSet<String>) -> Result<Plan> {
        if !self.caches.fetch(&drv).await {
            bail!("{drv} is in no cache");
        }
        self.plan(vec![(drv, outputs)], Known::default(), &NoLocator)
            .await
    }

    pub async fn plan(
        &self,
        roots: Roots,
        known: Known,
        locator: &(impl Locator + Sync),
    ) -> Result<Plan> {
        let walk = Arc::new(Walk::new(self.caches.clone(), known));
        let mut outputs = BTreeMap::new();
        for (drv, names) in &roots {
            let derivation = walk.derivation(drv).await?;
            for name in names {
                if !derivation.outputs.contains_key(name) {
                    bail!("{drv} has no output {name}");
                }
            }
            let paths = walk.outputs(drv).await?;
            outputs.extend(names.iter().map(|name| {
                let output = PlannedOutput {
                    drv: drv.clone(),
                    path: paths.get(name).cloned(),
                };
                (name.clone(), output)
            }));
        }

        let in_plan = self.missing(&walk, roots, locator).await?;
        let mut derivations = Vec::with_capacity(in_plan.len());
        let mut available = BTreeSet::new();
        let mut experimental = HashMap::new();
        for drv in &in_plan {
            derivations
                .push(planned(&walk, drv, &in_plan, &mut available, &mut experimental).await?);
        }
        Ok(Plan {
            outputs,
            derivations,
            available: available.into_iter().collect(),
        })
    }

    async fn missing(
        &self,
        walk: &Arc<Walk>,
        roots: Roots,
        locator: &(impl Locator + Sync),
    ) -> Result<BTreeSet<String>> {
        let mut ahead = JoinSet::new();
        ahead.spawn(look_ahead(walk.clone(), roots.clone()));
        let mut needed: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut in_plan: BTreeSet<String> = BTreeSet::new();
        let mut checks = FuturesUnordered::new();
        let mut queue = roots;
        let mut unresolved: Vec<(String, Vec<String>)> = Vec::new();
        let mut makers: BTreeMap<String, Vec<InputOutputs>> = BTreeMap::new();
        loop {
            while let Some((drv, names)) = queue.pop() {
                let known = needed.entry(drv.clone()).or_default();
                let new: BTreeSet<String> = names.difference(known).cloned().collect();
                if new.is_empty() {
                    continue;
                }
                known.extend(new.iter().cloned());
                if !in_plan.contains(&drv) {
                    checks.push(self.check(walk, drv, new));
                }
            }
            let results = match checks.next().await.transpose()? {
                Some(Check {
                    drv,
                    paths: Some(paths),
                    available: false,
                }) => {
                    unresolved.push((drv, paths));
                    continue;
                }
                Some(check) => vec![(check.drv, check.available)],
                None if unresolved.is_empty() => return Ok(in_plan),
                None => {
                    let wanted: BTreeSet<String> = unresolved
                        .iter()
                        .flat_map(|(_, paths)| paths.iter().cloned())
                        .collect();
                    let located: HashSet<String> = locator
                        .locate(wanted.into_iter().collect())
                        .await
                        .into_iter()
                        .collect();
                    unresolved
                        .drain(..)
                        .map(|(drv, paths)| {
                            let available = paths.iter().all(|path| located.contains(path));
                            (drv, available)
                        })
                        .collect()
                }
            };
            for (drv, available) in results {
                if available {
                    for wanted in makers.remove(&drv).unwrap_or_default() {
                        self.enqueue(walk, drv.clone(), &wanted, &mut queue, &mut makers)
                            .await?;
                    }
                } else if in_plan.insert(drv.clone()) {
                    for (input, wanted) in &walk.derivation(&drv).await?.input_drvs {
                        self.enqueue(walk, input.clone(), wanted, &mut queue, &mut makers)
                            .await?;
                    }
                }
            }
        }
    }

    async fn check(&self, walk: &Arc<Walk>, drv: String, names: BTreeSet<String>) -> Result<Check> {
        let outputs = walk.outputs(&drv).await?;
        let paths: Option<Vec<String>> = names
            .iter()
            .map(|name| outputs.get(name).cloned())
            .collect();
        let available = match &paths {
            Some(paths) => walk.all_available(paths).await,
            None => false,
        };
        Ok(Check {
            drv,
            paths,
            available,
        })
    }

    fn enqueue<'a>(
        &'a self,
        walk: &'a Arc<Walk>,
        drv: String,
        wanted: &'a InputOutputs,
        queue: &'a mut Roots,
        makers: &'a mut BTreeMap<String, Vec<InputOutputs>>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut names = wanted.outputs.clone();
            for (output, inner) in &wanted.dynamic {
                match walk.outputs(&drv).await?.get(output) {
                    Some(path) if self.caches.fetch(path).await => {
                        self.enqueue(walk, path.clone(), inner, queue, makers)
                            .await?;
                    }
                    Some(_) | None => {
                        names.insert(output.clone());
                        makers.entry(drv.clone()).or_default().push(InputOutputs {
                            dynamic: BTreeMap::from([(output.clone(), inner.clone())]),
                            ..InputOutputs::default()
                        });
                    }
                }
            }
            if !names.is_empty() {
                queue.push((drv, names));
            }
            Ok(())
        })
    }
}

async fn planned(
    walk: &Arc<Walk>,
    drv: &str,
    in_plan: &BTreeSet<String>,
    available: &mut BTreeSet<String>,
    experimental: &mut HashMap<String, BTreeSet<&'static str>>,
) -> Result<PlannedDerivation> {
    let derivation = walk.derivation(drv).await?;
    let mut resolve = derivation.needs_resolution();
    let mut known = Vec::new();
    for (input, wanted) in &derivation.input_drvs {
        resolve |= collect_known(walk, input, wanted, in_plan, &mut known).await?;
    }
    available.extend(known.iter().map(|realised| realised.path.clone()));
    let mut inputs = derivation.input_drvs.clone();
    if !resolve {
        known.clear();
        inputs.retain(|input, _| in_plan.contains(input));
    }
    let mut features = derivation.required_features();
    for feature in needs_experimental(walk, drv, experimental).await? {
        if !features.iter().any(|f| f == feature) {
            features.push(feature.to_owned());
        }
    }
    Ok(PlannedDerivation {
        drv: drv.to_owned(),
        recipe: derivation.recipe(),
        system: derivation.system.clone(),
        features,
        outputs: derivation.static_outputs(),
        inputs,
        known,
        resolve,
    })
}

async fn needs_experimental(
    walk: &Arc<Walk>,
    drv: &str,
    seen: &mut HashMap<String, BTreeSet<&'static str>>,
) -> Result<BTreeSet<&'static str>> {
    let mut stack = vec![drv.to_owned()];
    loop {
        let Some(current) = stack.last().cloned() else {
            bail!("{drv} was not visited");
        };
        let derivation = walk.derivation(&current).await?;
        let mut needs: BTreeSet<&'static str> = [
            (derivation.has_unknown_outputs(), "ca-derivations"),
            (derivation.has_dynamic_inputs(), "dynamic-derivations"),
            (derivation.is_impure(), "impure-derivations"),
        ]
        .into_iter()
        .filter_map(|(needed, feature)| needed.then_some(feature))
        .collect();
        let visited = stack.len();
        for input in derivation.input_drvs.keys() {
            if let Some(input) = seen.get(input) {
                needs.extend(input);
            } else if walk.derivation(input).await?.needs_resolution() {
                stack.push(input.clone());
            }
        }
        if stack.len() == visited {
            seen.insert(current, needs.clone());
            stack.pop();
            if stack.is_empty() {
                return Ok(needs);
            }
        }
    }
}

fn collect_known<'a>(
    walk: &'a Arc<Walk>,
    drv: &'a str,
    wanted: &'a InputOutputs,
    in_plan: &'a BTreeSet<String>,
    known: &'a mut Vec<Realised>,
) -> BoxFuture<'a, Result<bool>> {
    Box::pin(async move {
        let derivation = walk.derivation(drv).await?;
        let mut floating = derivation.has_unknown_outputs();
        if in_plan.contains(drv) {
            return Ok(floating);
        }
        let outputs = walk.outputs(drv).await?;
        for output in wanted.names() {
            let Some(path) = outputs.get(output) else {
                continue;
            };
            known.push(Realised {
                drv: drv.to_owned(),
                output: output.clone(),
                path: path.clone(),
            });
            if let Some(inner) = wanted.dynamic.get(output) {
                floating |= collect_known(walk, path, inner, in_plan, known).await?;
            }
        }
        Ok(floating)
    })
}

pub fn roots(json: &str) -> Result<Roots> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Built {
        drv_path: serde_json::Value,
        outputs: BTreeMap<String, Option<String>>,
    }
    let built: Vec<Built> = serde_json::from_str(json)?;
    built
        .into_iter()
        .map(|b| {
            let Some(drv) = b.drv_path.as_str() else {
                bail!(
                    "building the output of another derivation directly is not supported: {}",
                    b.drv_path
                );
            };
            Ok((drv.to_owned(), b.outputs.into_keys().collect()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
