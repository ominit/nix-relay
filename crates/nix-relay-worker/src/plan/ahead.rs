use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
};

use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use nix_relay_protocol::{DrvPath, StorePath};
use tokio::{sync::Semaphore, task::JoinSet};

use super::{Roots, walk::Walk};

const CONCURRENT_CHECKS: usize = 192;

type Check = Shared<BoxFuture<'static, bool>>;

struct Step {
    drv: DrvPath,
    names: BTreeSet<String>,
    dependent: Option<DrvPath>,
}

pub async fn look_ahead(walk: Arc<Walk>, roots: Roots) {
    let permits = Arc::new(Semaphore::new(CONCURRENT_CHECKS));
    let mut lookups = JoinSet::new();
    let mut checks: HashMap<DrvPath, Vec<Check>> = HashMap::new();
    let mut seen: HashSet<(DrvPath, String)> = HashSet::new();
    let mut queue: VecDeque<Step> = roots
        .into_iter()
        .map(|(drv, names)| Step {
            drv,
            names,
            dependent: None,
        })
        .collect();
    while let Some(Step {
        drv,
        mut names,
        dependent,
    }) = queue.pop_front()
    {
        let Ok(permit) = permits.clone().acquire_owned().await else {
            return;
        };
        while lookups.try_join_next().is_some() {}
        if dependent
            .and_then(|dependent| checks.get(&dependent))
            .is_some_and(|checks| all_found(checks))
        {
            continue;
        }
        names.retain(|name| seen.insert((drv.clone(), name.clone())));
        if names.is_empty() {
            continue;
        }
        let Ok(derivation) = walk.derivation(&drv).await else {
            continue;
        };
        let paths: Vec<StorePath> = names
            .iter()
            .filter_map(|name| derivation.outputs.get(name))
            .filter(|output| !output.path.is_empty())
            .map(|output| output.path.clone())
            .collect();
        let started: Vec<Check> = paths.iter().map(|path| walk.available(path)).collect();
        lookups.spawn({
            let started = started.clone();
            async move {
                for check in started {
                    check.await;
                }
                drop(permit);
            }
        });
        let first = !checks.contains_key(&drv);
        if paths.len() == names.len() {
            checks.entry(drv.clone()).or_default().extend(started);
        }
        if first {
            queue.extend(derivation.input_drvs.iter().map(|(input, wanted)| Step {
                drv: input.clone(),
                names: wanted.names().into_iter().cloned().collect(),
                dependent: Some(drv.clone()),
            }));
        }
    }
    while lookups.join_next().await.is_some() {}
}

fn all_found(checks: &[Check]) -> bool {
    checks
        .iter()
        .all(|check| check.clone().now_or_never() == Some(true))
}
