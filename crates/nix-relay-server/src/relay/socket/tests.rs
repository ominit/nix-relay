use std::convert::Infallible;

use futures_util::sink::unfold;

use super::*;

#[tokio::test(start_paused = true)]
async fn pings_go_out_while_the_queue_stays_full() {
    let (tx, rx) = mpsc::channel(256);
    let sending = async move {
        for _ in 0..1000 {
            tx.send(Outgoing::Binary(vec![0])).await.unwrap();
        }
    };
    let mut data = 0;
    let mut pings = 0;
    let sink = unfold(
        (&mut data, &mut pings),
        |(data, pings), message| async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Message::Ping(_) = message {
                *pings += 1;
            } else {
                *data += 1;
            }
            Ok::<_, Infallible>((data, pings))
        },
    );
    tokio::join!(write(Box::pin(sink), rx), sending);
    assert_eq!(data, 1000);
    assert!(pings >= 50, "{pings}");
}
