#![warn(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![deny(unsafe_code)]

//! Rust Connect - A modern, API-first reimplementation of KDE Connect

use clap::{CommandFactory, FromArgMatches};
use rust_connect::cli::Cli;
use rust_connect::{daemon::Daemon, utils::Result};

#[tokio::main]
async fn main() -> Result<()> {
    rust_connect::init_crypto_provider();

    let asked = rust_connect::l10n::help::translated(Cli::command()).get_matches();
    let cli = Cli::from_arg_matches(&asked).unwrap_or_else(|wrong| wrong.exit());

    // Client mode: a subcommand drives the running daemon's REST API.
    if let Some(command) = &cli.command {
        let mut out = std::io::stdout();
        if let Err(e) = rust_connect::cli::run(&cli, command, &mut out) {
            // `| head -1` has read enough.
            if e.is_closed_pipe() {
                return Ok(());
            }
            eprintln!("{e}");
            std::process::exit(e.exit_code());
        }
        return Ok(());
    }

    let daemon = Daemon::new_with_overrides(
        cli.config.as_deref(),
        cli.port,
        cli.api_port,
        cli.log_level.as_deref(),
        cli.device_name.as_deref(),
        cli.no_api,
        cli.idle_timeout,
    )
    .await?;
    daemon.run().await
}
