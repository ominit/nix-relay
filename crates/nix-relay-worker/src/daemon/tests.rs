use super::*;

#[tokio::test]
async fn an_error_leaves_the_connection_ready_for_the_next_request() {
    let mut replies = Request::new(LOG_ERROR);
    replies.string(b"Error");
    replies.number(0);
    replies.string(b"Error");
    replies.string(b"it lacks a signature");
    replies.number(0);
    replies.number(1);
    replies.number(0);
    replies.string(b"while recording it");
    replies.number(LOG_LAST);
    let mut daemon = Daemon {
        _child: None,
        stdin: tokio::io::sink(),
        stdout: replies.0.as_slice(),
        realisation_with_path: true,
    };
    let error = daemon.send(Request::new(REGISTER_DRV_OUTPUT)).await;
    assert_eq!(error.unwrap_err().to_string(), "it lacks a signature");
    daemon
        .send(Request::new(REGISTER_DRV_OUTPUT))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_size_of_each_path_is_read_up_to_the_end_of_its_answer() {
    let mut replies = Request(Vec::new());
    for size in [4096, 7] {
        replies.number(LOG_LAST);
        replies.number(1);
        replies.string(b"/nix/store/a.drv");
        replies.string(b"hash");
        replies.strings(&BTreeSet::from(["/nix/store/b".to_owned()]));
        replies.number(1_700_000_000);
        replies.number(size);
        replies.number(0);
        replies.strings(&BTreeSet::from(["signature".to_owned()]));
        replies.string(b"");
    }
    let mut daemon = Daemon {
        _child: None,
        stdin: tokio::io::sink(),
        stdout: replies.0.as_slice(),
        realisation_with_path: true,
    };
    assert_eq!(daemon.nar_size("/nix/store/a").await.unwrap(), 4096);
    assert_eq!(daemon.nar_size("/nix/store/c").await.unwrap(), 7);
}
