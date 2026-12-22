mod build;
mod config;
mod flake;

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use color_eyre::eyre::Result;
use nix_relay_protocol::Outcome;

use crate::config::Config;

#[derive(Parser)]
#[command(
    version,
    about = "Build Nix flakes on a nix-relay build pool",
    args_override_self = true
)]
struct Cli {
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Build {
        #[arg(default_value = ".")]
        installable: String,
    },
}

#[tokio::main]
async fn main() -> Result<ExitCode> {
    color_eyre::install()?;
    let cli = Cli::parse();
    match cli.command {
        Command::Build { installable } => {
            let config = Config::load(cli.config.as_deref())?;
            let request = flake::request(&installable).await?;
            match build::remote(&config.relay, request).await? {
                Outcome::Succeeded { .. } => Ok(ExitCode::SUCCESS),
                Outcome::Failed { error } => {
                    eprintln!("error: {error}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
    }
}
