mod pool;

use baseline_perf::section_async;
use futures_util::SinkExt;
use nix_relay_protocol::{ClientEvent, ClientMessage};
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::Message;

use pool::{Pool, unrelated, workspace};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finish_a_3000_step_build() {
    let plans = vec![("all", workspace(&[("unit", 3000)]))];
    let pool = Pool::start(plans, Semaphore::MAX_PERMITS, Vec::new())
        .await
        .unwrap();
    let finished = section_async(async { pool.submit("all").await?.finished().await })
        .await
        .unwrap();
    assert_eq!(finished.built, 3000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_through_a_queue_of_20000_steps() {
    let plans = vec![("all", unrelated(20_000))];
    let pool = Pool::start(plans, 0, Vec::new()).await.unwrap();
    let mut client = pool.submit("all").await.unwrap();
    assert_eq!(client.planned().await.unwrap(), 20_000);
    section_async(async {
        pool.allow(500);
        client.built(500).await
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_and_restart_builds_that_share_steps() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let plans = names.map(|name| (name, workspace(&[("shared", 1000), (name, 1200)])));
    let pool = Pool::start(plans.into(), 0, Vec::new()).await.unwrap();
    let mut clients = Vec::new();
    for name in names {
        let mut client = pool.submit(name).await.unwrap();
        assert_eq!(client.planned().await.unwrap(), 2200);
        clients.push(client);
    }
    section_async(async {
        for name in names.repeat(4) {
            drop(clients.remove(0));
            let mut client = pool.submit(name).await.unwrap();
            client.planned().await.unwrap();
            clients.push(client);
        }
    })
    .await;
    pool.allow(Semaphore::MAX_PERMITS);
    for mut client in clients {
        assert!(client.finished().await.unwrap().built >= 1200);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forward_100000_log_lines() {
    let line = "   Compiling some-dependency v1.2.3 (/build/source/crates/some-dependency)";
    let plans = vec![("all", unrelated(100))];
    let log = vec![line.to_owned(); 1000];
    let pool = Pool::start(plans, Semaphore::MAX_PERMITS, log)
        .await
        .unwrap();
    let finished = section_async(async { pool.submit("all").await?.finished().await })
        .await
        .unwrap();
    assert_eq!(finished.lines, 100_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_512_mib_to_the_cache_host() {
    const CHUNK: usize = 256 * 1024;
    let pool = Pool::start(Vec::new(), 0, Vec::new()).await.unwrap();
    let mut client = pool.client().await.unwrap();
    let paths = vec!["/nix/store/big".to_owned()];
    let push = ClientMessage::Push { push: 1, paths };
    client.send(&push).await.unwrap();
    let missing = client.event().await.unwrap();
    assert!(matches!(missing, ClientEvent::Missing { push: 1, .. }));
    let chunk = vec![7; CHUNK];
    let pushed = section_async(async {
        for _ in 0..2048 {
            let frame = Message::Binary(chunk.clone().into());
            client.socket.send(frame).await.unwrap();
        }
        let done = ClientMessage::PushDone { push: 1 };
        client.send(&done).await.unwrap();
        client.event().await.unwrap()
    })
    .await;
    assert_eq!(
        pushed,
        ClientEvent::Pushed {
            push: 1,
            error: None
        }
    );
}
