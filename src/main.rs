//! clime-monitor: shows climed's latest temperature and humidity on an Onion Omega2+ OLED
//! Expansion, with an animated alert when the temperature is out of range. Subscribes to climed's
//! MQTT topics through an in-process tailscale-rs node, so the Omega needs no `tailscaled`.

mod app;
mod config;
mod display;
mod mqtt;
mod state;
#[cfg(feature = "tailscale")]
mod tailnet;
mod transport;
mod ui;

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use crate::{app::ScreenFactory, config::Config, display::Terminal};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Config file.
    #[arg(long, short, global = true, env = "CLIME_MONITOR_CONFIG", default_value = config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Subscribe to climed and drive the display (default).
    Run {
        /// Draw in this terminal instead of on the OLED.
        #[arg(long)]
        terminal: bool,
    },
    /// Simulated readings cycling through normal, too hot and too cold. No network or config.
    Demo {
        /// Draw in this terminal instead of on the OLED.
        #[arg(long)]
        terminal: bool,
    },
    /// Validate the config and print the effective settings (secrets redacted).
    Check,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Run { terminal: false });

    // Logs would scroll the terminal preview away, so they're off there unless RUST_LOG asks.
    let to_terminal = matches!(
        command,
        Command::Run { terminal: true } | Command::Demo { terminal: true }
    );
    let default_filter = if to_terminal { "off" } else { "info" };
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter)))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(std::io::stderr)
        .init();

    match command {
        Command::Run { terminal } => {
            let Some(config) = load_config(&cli.config) else {
                return ExitCode::FAILURE;
            };
            tracing::info!(version = env!("CARGO_PKG_VERSION"), source = %config.mqtt.topic_prefix, "starting");
            let Some(screen) = screen_factory(terminal, &config.display) else {
                return ExitCode::FAILURE;
            };
            app::run(config, screen, shutdown_signal()).await;
            ExitCode::SUCCESS
        }
        Command::Demo { terminal } => {
            let display_cfg = Config::load(&cli.config).map(|c| c.display).unwrap_or_default();
            let Some(screen) = screen_factory(terminal, &display_cfg) else {
                return ExitCode::FAILURE;
            };
            app::demo(screen, shutdown_signal()).await;
            ExitCode::SUCCESS
        }
        Command::Check => {
            let Some(config) = load_config(&cli.config) else {
                return ExitCode::FAILURE;
            };
            println!("{config:#?}");
            ExitCode::SUCCESS
        }
    }
}

fn screen_factory(terminal: bool, cfg: &config::DisplayConfig) -> Option<ScreenFactory> {
    if terminal {
        return Some(Box::new(|| Ok(Box::new(Terminal::new()))));
    }
    #[cfg(target_os = "linux")]
    {
        let cfg = cfg.clone();
        Some(Box::new(move || Ok(Box::new(display::Oled::open(&cfg)?))))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cfg;
        eprintln!("the OLED is only supported on Linux; use --terminal");
        None
    }
}

fn load_config(path: &std::path::Path) -> Option<Config> {
    match Config::load(path) {
        Ok(config) => {
            tracing::info!(path = %path.display(), "configuration loaded");
            Some(config)
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to load configuration");
            eprintln!("error: {e}");
            None
        }
    }
}

/// Resolves on SIGTERM (procd stop) or SIGINT (Ctrl-C).
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = term.recv() => {}
                r = tokio::signal::ctrl_c() => { let _ = r; }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "cannot install SIGTERM handler");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}
