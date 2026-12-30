use std::time::Duration;

use tokio::sync::Barrier;

use super::*;

async fn cache_that_misses_once_asked_for(paths: usize) -> String {
    let asked = Arc::new(Barrier::new(paths));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let asked = asked.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.is_empty() {
                        asked.wait().await;
                        let missing = b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
                        write.write_all(missing).await.unwrap();
                    }
                }
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn inputs_are_looked_up_before_the_answer_for_their_dependent() {
    let dir = tempfile::tempdir().unwrap();
    write_drv(dir.path(), "leaf", &[], "");
    write_drv(dir.path(), "mid", &[("leaf", &["out"])], "");
    let root = write_drv(dir.path(), "root", &[("mid", &["out"])], "");
    let url = cache_that_misses_once_asked_for(3).await;
    let planner = planner(dir.path(), &[url]);
    let plan = planner.plan(
        vec![(root, BTreeSet::from(["out".to_owned()]))],
        Known::default(),
        &NoLocator,
    );
    let plan = tokio::time::timeout(Duration::from_secs(10), plan)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(names(&plan), ["mid", "leaf", "root"]);
}

#[tokio::test]
async fn stored_outputs_are_not_looked_up() {
    let dir = tempfile::tempdir().unwrap();
    write_drv(dir.path(), "leaf", &[], "");
    let root = write_drv(dir.path(), "root", &[("leaf", &["out"])], "");
    let url = cache_that_misses_once_asked_for(1).await;
    let known = Known {
        stored: Arc::new(HashSet::from([out("leaf")])),
        ..Known::default()
    };
    let plan = planner(dir.path(), &[url])
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            known,
            &NoLocator,
        )
        .await
        .unwrap();
    assert_eq!(names(&plan), ["root"]);
}
