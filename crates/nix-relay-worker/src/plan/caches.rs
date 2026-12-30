use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use color_eyre::eyre::{Result, eyre};
use nix_relay_store::drv::STORE;
use tokio::sync::Semaphore;

use crate::{
    nix,
    trust::{Keys, Trace},
};

const CONCURRENT_LOOKUPS: usize = 256;
const CONCURRENT_FETCHES: usize = 8;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub url: String,
    pub trusted: bool,
}

pub struct Caches {
    caches: Vec<Cache>,
    keys: Option<Keys>,
    store: PathBuf,
    http: reqwest::Client,
    lookups: Semaphore,
    fetches: Semaphore,
    found: Mutex<HashSet<String>>,
}

impl Caches {
    pub fn new(caches: Vec<Cache>, keys: Option<Keys>, store: impl Into<PathBuf>) -> Result<Self> {
        Ok(Self {
            caches,
            keys,
            store: store.into(),
            http: reqwest::Client::builder().timeout(LOOKUP_TIMEOUT).build()?,
            lookups: Semaphore::new(CONCURRENT_LOOKUPS),
            fetches: Semaphore::new(CONCURRENT_FETCHES),
            found: Mutex::default(),
        })
    }

    pub fn file(&self, path: &str) -> Result<PathBuf> {
        store_name(path)
            .map(|name| self.store.join(name))
            .ok_or_else(|| eyre!("{path} is not a store path"))
    }

    pub async fn available(&self, path: &str) -> bool {
        if self.found().contains(path) {
            return true;
        }
        let Some(hash) = store_name(path).and_then(|name| name.get(..32)) else {
            return false;
        };
        for (index, Cache { url, .. }) in self.caches.iter().enumerate() {
            let Ok(_permit) = self.lookups.acquire().await else {
                return false;
            };
            match self.http.head(format!("{url}/{hash}.narinfo")).send().await {
                Ok(response) if response.status().is_success() => {
                    if index > 0 {
                        self.found().insert(path.to_owned());
                    }
                    return true;
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(%url, %error, "narinfo lookup failed"),
            }
        }
        false
    }

    fn found(&self) -> MutexGuard<'_, HashSet<String>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn realisation(&self, drv: &str, output: &str) -> Option<String> {
        let drv = drv.strip_prefix(STORE)?;
        for Cache { url, trusted } in &self.caches {
            let _permit = self.lookups.acquire().await.ok()?;
            let response = match self
                .http
                .get(format!("{url}/build-trace-v2/{drv}/{output}.doi"))
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => response,
                Ok(_) => continue,
                Err(error) => {
                    tracing::debug!(%url, %error, "build trace lookup failed");
                    continue;
                }
            };
            let trace: Trace = match response
                .bytes()
                .await
                .map(|body| serde_json::from_slice(&body))
            {
                Ok(Ok(trace)) => trace,
                Ok(Err(error)) => {
                    tracing::warn!(%url, drv, %error, "unreadable build trace");
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%url, %error, "build trace lookup failed");
                    continue;
                }
            };
            if let Some(keys) = &self.keys
                && !trusted
                && !keys.trust(drv, output, &trace)
            {
                tracing::warn!(%url, drv, "ignoring a build trace without a trusted signature");
                continue;
            }
            let path = format!("{STORE}{}", trace.out_path);
            if store_name(&path).is_some() {
                return Some(path);
            }
            tracing::warn!(%url, drv, %path, "ignoring a build trace that is not for a store path");
        }
        None
    }

    pub async fn has_outputs(&self, drv: &str, outputs: &[String]) -> bool {
        for output in outputs {
            let Some(path) = self.realisation(drv, output).await else {
                return false;
            };
            if !self.available(&path).await {
                return false;
            }
        }
        true
    }

    pub async fn fetch(&self, path: &str) -> bool {
        let Ok(file) = self.file(path) else {
            return false;
        };
        if tokio::fs::try_exists(file).await.unwrap_or(false) {
            return true;
        }
        if !self.available(path).await {
            return false;
        }
        let Ok(_permit) = self.fetches.acquire().await else {
            return false;
        };
        let urls: Vec<String> = self.caches.iter().map(|cache| cache.url.clone()).collect();
        match nix::output(nix::substitute(&urls, &[path])).await {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(path, "fetching a derivation failed: {error:#}");
                false
            }
        }
    }
}

pub fn cache_urls(cache_url: &str, substituters: &str) -> Vec<Cache> {
    let mut caches: Vec<Cache> = Vec::new();
    let substituters = substituters.split_whitespace().map(|url| {
        let (url, options) = url.split_once('?').unwrap_or((url, ""));
        let trusted = options
            .split('&')
            .any(|option| matches!(option, "trusted=1" | "trusted=true"));
        (url, trusted)
    });
    for (url, trusted) in std::iter::once((cache_url, true)).chain(substituters) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        let url = url.trim_end_matches('/');
        if !caches.iter().any(|known| known.url == url) {
            caches.push(Cache {
                url: url.to_owned(),
                trusted,
            });
        }
    }
    caches
}

fn store_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix(STORE)?;
    let (hash, rest) = name.split_once('-')?;
    let valid = hash.len() == 32
        && !rest.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-._?=".contains(&byte));
    valid.then_some(name)
}
