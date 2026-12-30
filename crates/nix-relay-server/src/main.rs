use std::{io::IsTerminal, net::SocketAddr, path::Path};

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr};
use nix_relay_protocol::machine_id;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    version,
    about = "Relay that hands Nix builds from nixr to connected workers"
)]
struct Args {
    #[arg(long, default_value = "[::]:7375")]
    listen: SocketAddr,
    #[arg(long)]
    cache_url: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let args = Args::parse();

    let cache_host = machine_id().wrap_err("reading /etc/machine-id")?;
    let state_directory = std::env::var_os("STATE_DIRECTORY");
    let listener = TcpListener::bind(args.listen)
        .await
        .wrap_err_with(|| format!("binding {}", args.listen))?;
    tracing::info!(listen = %args.listen, "relay listening");
    nix_relay_server::serve(
        listener,
        args.cache_url,
        cache_host,
        state_directory.as_deref().map(Path::new),
    )
    .await
}
