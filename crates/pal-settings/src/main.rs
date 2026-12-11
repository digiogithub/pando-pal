//! `pal-settings`: the Pando Pal settings window (libcosmic, separate process).
//!
//! Started by `pal settings` or the tray "Settings…" item. Edits `config.toml` through
//! `pal-config`, then notifies the daemon (`reload_config` over IPC); the Memory page lists,
//! deletes and exports memory entries over IPC. Logs go to stderr (`PAL_LOG`).

mod app;
mod model;
mod preview;

use std::process::ExitCode;

use cosmic::iced::Size;
use pal_config::Config;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    let filter = EnvFilter::try_from_env("PAL_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let flags = match pal_config::default_path() {
        Ok(path) => match Config::load_or_create(&path) {
            Ok(config) => app::Flags {
                config,
                config_path: path,
                load_error: None,
            },
            Err(e) => {
                tracing::warn!("{e}");
                app::Flags {
                    config: Config::default(),
                    config_path: path,
                    load_error: Some(e.to_string()),
                }
            }
        },
        Err(e) => {
            eprintln!("pal-settings: {e}");
            return ExitCode::from(1);
        }
    };
    tracing::info!(path = %flags.config_path.display(), "pal-settings starting");

    let settings = cosmic::app::Settings::default().size(Size::new(880.0, 680.0));
    match cosmic::app::run::<app::App>(settings, flags) {
        Ok(()) => {
            tracing::info!("pal-settings closed");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::from(1)
        }
    }
}
