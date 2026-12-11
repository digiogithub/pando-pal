//! `pal`: Pando Pal daemon and its command-line client.

mod client;
mod daemon;
mod director;
mod doctor;
mod ipc;
mod scene;
mod tray;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use crate::ipc::Command;

#[derive(Debug, Parser)]
#[command(
    name = "pal",
    version,
    about = "Pando Pal: a small animated desktop companion for Pando"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run the companion (overlay, voice, IPC server). One instance per user session.
    Daemon,
    /// Start or stop talking (bind this to a COSMIC custom shortcut).
    Talk,
    /// Show or hide the companion.
    Toggle,
    /// Show the companion.
    Show,
    /// Hide the companion.
    Hide,
    /// Open the settings window.
    Settings,
    /// Manage voice models.
    Models,
    /// Print the daemon state (exit code 3 when it is not running).
    Status {
        /// Print the raw JSON state.
        #[arg(long)]
        json: bool,
    },
    /// Check the environment: config, daemon, Pando, models, audio.
    Doctor,
    /// Debug: force the character state (idle, perched, dragging, falling, listening,
    /// thinking, speaking, sleeping, offline, surprised); `auto` returns control.
    State {
        /// State name, or `auto`.
        name: String,
    },
    /// Change the character colour (alamo, coral, menta, cielo, lila, grafito) and save it.
    Colour {
        /// Colour name.
        name: String,
    },
}

fn init_logging() {
    let filter = EnvFilter::try_from_env("PAL_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

fn client(cmd: Command, json: bool) -> ExitCode {
    let is_status = cmd == Command::Status;
    match client::send(cmd) {
        Ok(resp) => {
            if let Some(s) = resp.state {
                if json {
                    match serde_json::to_string_pretty(&s) {
                        Ok(text) => println!("{text}"),
                        Err(e) => {
                            eprintln!("pal: {e}");
                            return ExitCode::from(1);
                        }
                    }
                } else if is_status {
                    println!("pal daemon running (pid {}, v{})", s.pid, s.version);
                    println!("  visible    {}", s.visible);
                    println!("  mode       {}", s.mode.as_str());
                    let forced = if s.forced_state { " (forced)" } else { "" };
                    println!("  character  {}{forced}", s.character);
                    println!("  motion     {}", s.motion);
                    println!("  colour     {}", s.colour);
                    println!("  overlay    {}", s.overlay);
                    println!("  tracker    {}", s.tracker);
                    println!("  tray       {}", s.tray);
                    if s.outputs.is_empty() {
                        println!("  outputs    none");
                    }
                    for o in &s.outputs {
                        println!(
                            "  output     {} {}x{}+{}+{} scale {}",
                            o.name, o.width, o.height, o.x, o.y, o.scale
                        );
                    }
                    println!("  uptime     {}s", s.uptime_secs);
                    println!("  config     {}", s.config_path.display());
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("pal: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn not_implemented(what: &str) -> ExitCode {
    eprintln!("pal {what}: not implemented yet");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Daemon => {
            init_logging();
            match daemon::run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    tracing::error!("{e:#}");
                    ExitCode::from(1)
                }
            }
        }
        Cmd::Doctor => match doctor::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("pal doctor: {e:#}");
                ExitCode::from(1)
            }
        },
        Cmd::Talk => client(Command::Talk, false),
        Cmd::Toggle => client(Command::Toggle, false),
        Cmd::Show => client(Command::Show, false),
        Cmd::Hide => client(Command::Hide, false),
        Cmd::Status { json } => client(Command::Status, json),
        Cmd::State { name } => client(Command::State { name }, false),
        Cmd::Colour { name } => client(Command::Colour { name }, false),
        Cmd::Settings => not_implemented("settings"),
        Cmd::Models => not_implemented("models"),
    }
}
