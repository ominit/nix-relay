use std::time::Duration;

use nix_relay_protocol::transfer::compress;

use super::*;

#[tokio::test]
async fn a_reader_that_stalls_does_not_hold_up_the_sender() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel(1);
    let (mut sink, mut reader) = tokio::io::duplex(1024);
    let forwarding = async {
        let result = forward(rx, dir.path(), &mut sink).await;
        drop(sink);
        result
    };
    let sending = async move {
        for index in 0..=255 {
            tx.send(compress(&[index; 5000]).unwrap()).await.unwrap();
        }
        drop(tx);
        let mut received = Vec::new();
        reader.read_to_end(&mut received).await.unwrap();
        received
    };
    let both = async { tokio::join!(forwarding, sending) };
    let (result, received) = tokio::time::timeout(Duration::from_secs(30), both)
        .await
        .unwrap();
    result.unwrap();
    let sent: Vec<u8> = (0..=255).flat_map(|index| [index; 5000]).collect();
    assert!(received == sent);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_reader_that_goes_away_ends_the_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel(1);
    let (mut sink, reader) = tokio::io::duplex(1024);
    drop(reader);
    tx.send(compress(&[0; 5000]).unwrap()).await.unwrap();
    let forwarding = forward(rx, dir.path(), &mut sink);
    let result = tokio::time::timeout(Duration::from_secs(30), forwarding).await;
    assert!(result.unwrap().is_err());
}
