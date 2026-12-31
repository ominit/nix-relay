use std::{collections::BTreeSet, error::Error, path::Path};

use axum::{
    Router,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use baseline_perf::section_async;
use nix_relay_protocol::transfer::compress;
use nix_relay_worker::{
    plan::{Caches, Known, NoLocator, Planner, cache_urls},
    spool,
};
use tokio::{net::TcpListener, sync::mpsc};

const STEPS: usize = 2000;

fn store_name(index: usize) -> String {
    format!("{index:0>32}-unit-{index}")
}

fn write_derivations(store: &Path, content_addressed: bool) -> Result<String, Box<dyn Error>> {
    let env: Vec<String> = (0..60)
        .map(|index| format!("(\"variable{index:02}\",\"{}\")", "some value ".repeat(4)))
        .collect();
    let env = env.join(",");
    for index in 0..STEPS {
        let mut inputs: Vec<String> = [1, 2, 3, 7, 50]
            .iter()
            .filter_map(|&back| index.checked_sub(back))
            .map(|input| format!("(\"/nix/store/{}.drv\",[\"out\"])", store_name(input)))
            .collect();
        inputs.sort();
        let output = if content_addressed {
            "(\"out\",\"\",\"r:sha256\",\"\")".to_owned()
        } else {
            format!("(\"out\",\"/nix/store/{}\",\"\",\"\")", store_name(index))
        };
        let derivation = format!(
            "Derive([{output}],[{}],[],\"x86_64-linux\",\"/bin/sh\",[],[{env}])",
            inputs.join(",")
        );
        std::fs::write(store.join(format!("{}.drv", store_name(index))), derivation)?;
    }
    Ok(format!("/nix/store/{}.drv", store_name(STEPS - 1)))
}

fn answer(method: &Method, path: &str, cached: bool) -> Response {
    if !cached {
        return StatusCode::NOT_FOUND.into_response();
    }
    if *method == Method::HEAD {
        return StatusCode::OK.into_response();
    }
    let drv = path.split('/').nth(2).unwrap_or_default();
    let output = drv.trim_end_matches(".drv");
    serde_json::json!({ "outPath": output, "signatures": [] })
        .to_string()
        .into_response()
}

async fn planner(store: &Path, cached: bool) -> Result<Planner, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new().fallback(move |method: Method, uri: Uri| async move {
        answer(&method, uri.path(), cached)
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    let caches = Caches::new(cache_urls(&url, ""), None, store)?;
    Ok(Planner::new(caches))
}

async fn plan(content_addressed: bool, cached: bool) -> Result<usize, Box<dyn Error>> {
    let store = tempfile::tempdir()?;
    let root = write_derivations(store.path(), content_addressed)?;
    let planner = planner(store.path(), cached).await?;
    let roots = vec![(root, BTreeSet::from(["out".to_owned()]))];
    let plan = section_async(planner.plan(roots, Known::default(), &NoLocator)).await?;
    Ok(plan.derivations.len())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_a_workspace_that_is_not_cached() {
    assert_eq!(plan(false, false).await.unwrap(), STEPS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_a_content_addressed_workspace_that_is_cached() {
    assert_eq!(plan(true, true).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_512_mib() {
    const CHUNK: usize = 256 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let chunk = compress(&vec![7; CHUNK]).unwrap();
    let (chunks, received) = mpsc::channel(16);
    let mut sink = tokio::io::sink();
    section_async(async {
        let send = async move {
            for _ in 0..2048 {
                chunks.send(chunk.clone()).await.unwrap();
            }
        };
        let ((), imported) = tokio::join!(send, spool::forward(received, dir.path(), &mut sink));
        imported.unwrap();
    })
    .await;
}
