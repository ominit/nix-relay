use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    Router,
    extract::{State, WebSocketUpgrade},
    response::Response,
    routing::get,
    serve::ListenerExt,
};
use color_eyre::eyre::Result;
use nix_relay_protocol::MAX_MESSAGE;
use tokio::{net::TcpListener, sync::mpsc};

use crate::{
    history::History,
    measurements::{Measurements, unix_ms},
    relay::{self, Event, Relay},
};

#[derive(Clone)]
struct AppState {
    events: mpsc::Sender<Event>,
    ids: Arc<AtomicU64>,
}

impl AppState {
    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }
}

pub async fn serve(
    listener: TcpListener,
    cache_url: String,
    cache_host: String,
    state_directory: Option<&Path>,
) -> Result<()> {
    let history = History::open(state_directory);
    let measurements = state_directory.and_then(|dir| Measurements::open(dir, unix_ms()));
    let ids = Arc::new(AtomicU64::new(1));
    let (events, rx) = mpsc::channel(1024);
    let relay = Relay::new(
        cache_url,
        cache_host,
        history,
        measurements,
        ids.clone(),
        events.downgrade(),
    );
    tokio::spawn(relay.run(rx));

    let app = Router::new()
        .route("/worker", get(worker))
        .route("/client", get(client))
        .with_state(AppState { events, ids });
    let listener = listener.tap_io(|connection| {
        if let Err(error) = connection.set_nodelay(true) {
            tracing::warn!(%error, "could not turn off delayed sending");
        }
    });
    axum::serve(listener, app).await?;
    Ok(())
}

async fn worker(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    let id = state.next_id();
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| relay::serve_worker(socket, state.events, id))
}

async fn client(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    let id = state.next_id();
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| relay::serve_client(socket, state.events, id))
}
