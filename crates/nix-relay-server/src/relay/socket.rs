use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{Sink, SinkExt, StreamExt, stream::SplitStream};
use nix_relay_protocol::{BuildId, VERSION, WorkerMessage};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::mpsc;

use super::Event;
use crate::scheduler::WorkerId;

const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
}

pub async fn send(tx: &mpsc::Sender<Outgoing>, message: &(impl Serialize + Sync)) {
    match serde_json::to_string(message) {
        Ok(text) => {
            if tx.send(Outgoing::Text(text)).await.is_err() {
                tracing::debug!("connection closed before a message could be sent");
            }
        }
        Err(error) => tracing::error!(%error, "failed to serialize message"),
    }
}

pub async fn serve_worker(socket: WebSocket, events: mpsc::Sender<Event>, id: WorkerId) {
    let (sink, mut stream) = socket.split();
    let info = match next_text::<WorkerMessage>(&mut stream).await {
        Some(WorkerMessage::Register { version, info }) if version == VERSION => info,
        Some(WorkerMessage::Register { version, info }) => {
            tracing::warn!(worker = %info.name, version, "rejected worker with a different protocol version");
            return;
        }
        Some(
            WorkerMessage::Upload { .. }
            | WorkerMessage::EvalLog { .. }
            | WorkerMessage::Evaluated { .. }
            | WorkerMessage::Need { .. }
            | WorkerMessage::Planned { .. }
            | WorkerMessage::BuildLog { .. }
            | WorkerMessage::Built { .. }
            | WorkerMessage::Stopped { .. }
            | WorkerMessage::Push { .. }
            | WorkerMessage::PushDone { .. }
            | WorkerMessage::Missing { .. }
            | WorkerMessage::Imported { .. }
            | WorkerMessage::Locate { .. }
            | WorkerMessage::Have { .. }
            | WorkerMessage::Shared { .. }
            | WorkerMessage::Load { .. },
        )
        | None => {
            tracing::warn!("worker connection closed before it registered");
            return;
        }
    };
    let (tx, rx) = mpsc::channel(256);
    let writer = tokio::spawn(write(sink, rx));
    if events
        .send(Event::WorkerJoined { id, info, tx })
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = match read(&mut stream).await {
            Read::Text(text) => match serde_json::from_str(&text) {
                Ok(message) => Event::Worker { id, message },
                Err(error) => {
                    tracing::warn!(%error, "ignoring malformed worker message");
                    continue;
                }
            },
            Read::Binary(data) => Event::WorkerData { id, data },
            Read::Other => continue,
            Read::Closed => break,
        };
        if events.send(event).await.is_err() {
            break;
        }
    }
    writer.abort();
    let _ = events.send(Event::WorkerLeft { id }).await;
}

pub async fn serve_client(socket: WebSocket, events: mpsc::Sender<Event>, build: BuildId) {
    let (sink, mut stream) = socket.split();
    let (tx, rx) = mpsc::channel(256);
    let writer = tokio::spawn(write(sink, rx));
    if events
        .send(Event::ClientJoined { build, tx })
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = match read(&mut stream).await {
            Read::Text(text) => match serde_json::from_str(&text) {
                Ok(message) => Event::Client { build, message },
                Err(error) => {
                    tracing::warn!(%error, "ignoring malformed client message");
                    continue;
                }
            },
            Read::Binary(data) => Event::ClientData { build, data },
            Read::Other => continue,
            Read::Closed => break,
        };
        if events.send(event).await.is_err() {
            break;
        }
    }
    writer.abort();
    let _ = events.send(Event::ClientLeft { build }).await;
}

enum Read {
    Text(String),
    Binary(Vec<u8>),
    Other,
    Closed,
}

async fn read(stream: &mut SplitStream<WebSocket>) -> Read {
    match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => Read::Text(text.as_str().to_owned()),
        Ok(Some(Ok(Message::Binary(data)))) => Read::Binary(data.to_vec()),
        Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => Read::Other,
        Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) | Err(_) => Read::Closed,
    }
}

async fn next_text<T: DeserializeOwned>(stream: &mut SplitStream<WebSocket>) -> Option<T> {
    loop {
        match read(stream).await {
            Read::Text(text) => return serde_json::from_str(&text).ok(),
            Read::Binary(_) | Read::Other => {}
            Read::Closed => return None,
        }
    }
}

async fn write<E>(
    mut sink: impl Sink<Message, Error = E> + Unpin,
    mut rx: mpsc::Receiver<Outgoing>,
) {
    let mut ping = tokio::time::interval(PING_INTERVAL);
    loop {
        let message = tokio::select! {
            biased;
            _ = ping.tick() => Message::Ping(Vec::new().into()),
            outgoing = rx.recv() => match outgoing {
                Some(Outgoing::Text(text)) => Message::Text(text.into()),
                Some(Outgoing::Binary(data)) => Message::Binary(data.into()),
                None => break,
            },
        };
        if sink.feed(message).await.is_err() || (rx.is_empty() && sink.flush().await.is_err()) {
            break;
        }
    }
    let _ = sink.close().await;
}

#[cfg(test)]
mod tests;
