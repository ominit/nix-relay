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
