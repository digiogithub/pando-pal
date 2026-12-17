//! `pal`: Pando Pal daemon and its command-line client.

mod autostart;
mod client;
mod conversation;
mod daemon;
mod decision;
mod director;
mod doctor;
mod ipc;
mod keys;
mod pando_serve;
mod presentation;
mod reload;
mod scene;
mod services;
mod settings;
mod speaker;
mod tray;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ipc::{Response, TurnReport};
use tracing_subscriber::EnvFilter;

use crate::ipc::Command;

/// `pal --version`: crate version and git revision (see `build.rs`).
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("PAL_GIT_REV"), ")");

#[derive(Debug, Parser)]
#[command(
    name = "pal",
    version = VERSION,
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
    /// Open the settings window (starts `pal-settings`, detached).
    Settings,
    /// Choose the folder whose Pando Pal uses (`pando serve` runs there, with its config).
    Folder {
        #[command(subcommand)]
        op: Option<FolderOp>,
    },
    /// Presentation mode: "siguiente", "anterior", "pantalla en negro"… said alone become
    /// keys for the focused presentation app; answers are not spoken. No argument = status.
    Presentation {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Tell the daemon to re-read config.toml (colour, context, pause learning and Pando
    /// apply live; voice, memory on/off and decision need a daemon restart).
    ReloadConfig,
    /// Manage voice models.
    Models,
    /// List Pando's chat models (ids for `model` in config.toml; `*` = the current one).
    LlmModels {
        /// Only models whose id, name or provider contain these words.
        filter: Vec<String>,
        /// Print the raw JSON list.
        #[arg(long)]
        json: bool,
    },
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
    /// Debug: speak a text through TTS (waits until playback ends).
    Say {
        /// Text to speak.
        text: String,
    },
    /// Run a full conversation turn from text, skipping speech recognition: local intent
    /// or Pando, spoken answer. Prints the answer and the timings.
    Ask {
        /// What to ask.
        text: String,
        /// Do not speak the answer (only print it).
        #[arg(long)]
        silent: bool,
        /// Agent turn: Pando's tools run without a per-call approval (needs `[agent] enabled`).
        #[arg(long)]
        agent: bool,
        /// Print the raw JSON report.
        #[arg(long)]
        json: bool,
    },
    /// Fast memory: list facts and shortcuts, forget one, or export everything as JSON.
    Memory {
        #[command(subcommand)]
        op: MemoryOp,
    },
    /// Voice profile: only your voice may use the wake phrase and the presentation
    /// commands (with `[speaker] check = true`).
    Speaker {
        #[command(subcommand)]
        op: Option<SpeakerOp>,
    },
    /// Start `pal daemon` at login (per user: ~/.config/autostart/pando-pal.desktop).
    Autostart {
        #[command(subcommand)]
        op: AutostartOp,
    },
}

#[derive(Debug, Subcommand)]
enum AutostartOp {
    /// Install the autostart entry for this user.
    Enable,
    /// Remove the autostart entry.
    Disable,
    /// Say whether autostart is enabled.
    Status,
}

#[derive(Debug, Subcommand)]
enum FolderOp {
    /// List the folders (`*` = in use). The default.
    List,
    /// Stop Pal's Pando and start it in this folder.
    Use {
        /// Folder name or path, as listed.
        folder: String,
    },
    /// Stop Pal's Pando and use one that is already running.
    Off,
}

#[derive(Debug, Subcommand)]
enum SpeakerOp {
    /// Profile, model and check state. The default.
    Status,
    /// Download the speaker model (28 MB, checked) into ~/.local/share/pando-pal/speaker/.
    Download,
    /// Record the profile: read 6 sentences aloud, one per Enter.
    Enroll,
    /// Say one sentence and see whether Pal recognises your voice.
    Test,
    /// Delete the profile.
    Forget,
}

#[derive(Debug, Subcommand)]
enum MemoryOp {
    /// List facts and shortcuts.
    List,
    /// Forget a fact: words it contains ("proyecto") or `#<id>` from `list`.
    Forget {
        /// Words or `#<id>`.
        key: String,
    },
    /// Print facts and shortcuts as JSON.
    Export,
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
    let is_presentation = matches!(cmd, Command::Presentation { .. });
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
                    println!("  voice      {}", s.voice);
                    println!("  pando      {}", s.pando);
                    if !s.pando_folder.is_empty() {
                        println!("  folder     {}", s.pando_folder);
                    }
                    println!("  memory     {}", s.memory);
                    println!("  decision   {}", s.decision);
                    if !s.agent.is_empty() {
                        println!("  agent      {}", s.agent);
                    }
                    if !s.presentation.is_empty() && s.presentation != "off" {
                        println!("  present    {}", s.presentation);
                    }
                    if !s.speaker.is_empty() {
                        println!("  speaker    {}", s.speaker);
                    }
                    println!("  talk       {}", s.conversation);
                    if !s.last_transcript.is_empty() {
                        println!("  heard      {:?}", s.last_transcript);
                    }
                    println!("  latency    {}", s.last_latency.summary());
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
                } else if is_presentation {
                    println!("presentation {}", s.presentation);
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

/// One `speaker` request; the report, or the exit code of the failure.
fn speaker_op(op: &str) -> Result<pal_ipc::SpeakerReport, ExitCode> {
    match client::send(Command::Speaker { op: op.to_owned() }) {
        Ok(resp) if resp.ok => serde_json::from_str(resp.text.as_deref().unwrap_or_default())
            .map_err(|e| {
                eprintln!("pal: {e}");
                ExitCode::from(4)
            }),
        Ok(resp) => {
            eprintln!("pal: {}", resp.error.unwrap_or_default());
            Err(ExitCode::from(5))
        }
        Err(e) => {
            eprintln!("pal: {e}");
            Err(ExitCode::from(e.exit_code()))
        }
    }
}

fn print_speaker(r: &pal_ipc::SpeakerReport) {
    if !r.message.is_empty() {
        println!("{}", r.message);
    }
    if let Some(score) = r.score {
        println!("  score      {score} % (min {} %)", r.min_score);
    }
}

/// `pal speaker …`.
fn speaker_cli(op: SpeakerOp) -> ExitCode {
    let run = || -> Result<(), ExitCode> {
        match op {
            SpeakerOp::Status => {
                let r = speaker_op("status")?;
                println!("  check      {}", if r.check { "on" } else { "off" });
                println!("  min score  {} %", r.min_score);
                match r.profile {
                    Some(n) => println!("  profile    {n} samples ({})", r.created),
                    None => println!("  profile    none (pal speaker enroll)"),
                }
                if r.ready {
                    println!("  model      loaded");
                } else {
                    println!("  model      unavailable: {}", r.why);
                }
                if r.pending > 0 {
                    println!("  pending    {} samples not saved", r.pending);
                }
            }
            SpeakerOp::Download => {
                println!("Downloading the speaker model (28 MB)…");
                print_speaker(&speaker_op("download")?);
            }
            SpeakerOp::Enroll => {
                let r = speaker_op("discard")?;
                if !r.ready {
                    eprintln!("pal: speaker check unavailable: {}", r.why);
                    if r.why.contains("not found") {
                        eprintln!("pal: run `pal speaker download` first");
                    }
                    return Err(ExitCode::from(5));
                }
                println!(
                    "Read each sentence aloud in your normal voice, at your usual distance from the microphone."
                );
                let total = pal_ipc::SPEAKER_PHRASES.len();
                for (i, phrase) in pal_ipc::SPEAKER_PHRASES.iter().enumerate() {
                    loop {
                        println!("\n{}/{total}: «{phrase}»", i + 1);
                        print!("Press Enter, then read it… ");
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                        let mut line = String::new();
                        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
                            let _ = speaker_op("discard");
                            return Err(ExitCode::from(1));
                        }
                        println!("listening");
                        match speaker_op("sample") {
                            Ok(r) => {
                                print_speaker(&r);
                                break;
                            }
                            Err(_) => println!("Again."),
                        }
                    }
                }
                print_speaker(&speaker_op("save")?);
                println!("Turn the check on with [speaker] check = true (or in Settings → Voice).");
            }
            SpeakerOp::Test => {
                println!("Say a sentence…");
                print_speaker(&speaker_op("test")?);
            }
            SpeakerOp::Forget => print_speaker(&speaker_op("forget")?),
        }
        Ok(())
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}

/// `pal folder`: the folders in config.toml, the active one marked.
fn folder_list() -> ExitCode {
    let serve = match read_config() {
        Ok(c) => c.map(|c| c.pando_serve).unwrap_or_default(),
        Err(e) => {
            eprintln!("pal: {e}");
            return ExitCode::from(1);
        }
    };
    let mark = |on: bool| if on { "*" } else { " " };
    for f in &serve.folders {
        let on = serve.active.as_ref() == Some(&f.path);
        println!("{} {:<24} {}", mark(on), f.name, f.path.display());
    }
    println!(
        "{} {:<24} use a Pando that is already running",
        mark(serve.active.is_none()),
        "(off)"
    );
    if serve.folders.is_empty() {
        println!("Add folders in `pal settings`, Pando page.");
    }
    ExitCode::SUCCESS
}

/// config.toml, read only (never created); `None` when there is none yet.
fn read_config() -> Result<Option<pal_config::Config>, pal_config::ConfigError> {
    let path = pal_config::default_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => pal_config::Config::parse(&text, &path).map(Some),
        Err(_) => Ok(None),
    }
}

/// `pal llm-models`: Pando's chat models through the daemon, current `model` marked.
fn llm_models(filter: &str, json: bool) -> ExitCode {
    let text = match client::send(Command::PandoModels) {
        Ok(Response {
            text: Some(text), ..
        }) => text,
        Ok(_) => String::from("[]"),
        Err(e) => {
            eprintln!("pal: {e}");
            return ExitCode::from(e.exit_code());
        }
    };
    let models = match pal_ipc::parse_models(&text) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("pal: {e}");
            return ExitCode::from(4);
        }
    };
    let shown: Vec<_> = models.into_iter().filter(|m| m.matches(filter)).collect();
    if json {
        match serde_json::to_string_pretty(&shown) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("pal: {e}"),
        }
        return ExitCode::SUCCESS;
    }
    let current = read_config().ok().flatten().and_then(|c| c.model);
    for m in &shown {
        let mark = if current.as_deref() == Some(m.id.as_str()) {
            "*"
        } else {
            " "
        };
        println!("{mark} {:<52} {}", m.id, m.name);
    }
    if shown.is_empty() {
        println!("(no matching models)");
    }
    ExitCode::SUCCESS
}

/// `ask` / `say` / `memory`: print what the daemon answered.
fn client_output(cmd: Command, json: bool) -> ExitCode {
    match client::send(cmd) {
        Ok(Response { turn: Some(t), .. }) => {
            print_turn(&t, json);
            if t.error.is_some() && t.answer.is_empty() {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Ok(Response {
            text: Some(text), ..
        }) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pal: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn print_turn(t: &TurnReport, json: bool) {
    if json {
        match serde_json::to_string_pretty(t) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("pal: {e}"),
        }
        return;
    }
    println!("{}", t.answer);
    eprintln!("route    {}", t.route);
    if t.interrupted {
        eprintln!("         (interrupted)");
    }
    if let Some(e) = &t.error {
        eprintln!("error    {e}");
    }
    if let Some(d) = &t.decision {
        let mut line = format!("{} (candidate {}", d.outcome, d.candidate);
        if let Some(c) = &d.choice {
            line.push_str(&format!(", chose {c}"));
        }
        if let Some(p) = d.p {
            line.push_str(&format!(", p={p:.2}"));
        }
        line.push_str(&format!(", {} ms)", d.ms));
        if let Some(why) = &d.detail {
            line.push_str(&format!(": {why}"));
        }
        eprintln!("decision {line}");
    }
    eprintln!("latency  {}", t.latency.summary());
}

fn not_implemented(what: &str) -> ExitCode {
    eprintln!("pal {what}: not implemented yet");
    ExitCode::from(2)
}

/// The AppImage's `AppRun` runs the desktop entry's `Exec` (`pal daemon`) and appends the
/// user's arguments, so `Pando_Pal.AppImage status` arrives as `pal daemon status`. Inside an
/// AppImage (`$APPIMAGE` set), drop that injected `daemon` when more arguments follow;
/// launching the AppImage without arguments still runs the daemon.
fn appimage_args(mut args: Vec<std::ffi::OsString>, in_appimage: bool) -> Vec<std::ffi::OsString> {
    if in_appimage && args.len() > 2 && args[1] == "daemon" {
        args.remove(1);
    }
    args
}

fn main() -> ExitCode {
    let args = appimage_args(
        std::env::args_os().collect(),
        std::env::var_os("APPIMAGE").is_some(),
    );
    let cli = Cli::parse_from(args);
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
        Cmd::Say { text } => client_output(Command::Say { text }, false),
        Cmd::Ask {
            text,
            silent,
            agent,
            json,
        } => client_output(
            Command::Ask {
                text,
                silent,
                agent,
            },
            json,
        ),
        Cmd::Memory { op } => {
            let (op, key) = match op {
                MemoryOp::List => ("list", None),
                MemoryOp::Forget { key } => ("forget", Some(key)),
                MemoryOp::Export => ("export", None),
            };
            client_output(
                Command::Memory {
                    op: op.to_owned(),
                    key,
                },
                false,
            )
        }
        Cmd::Speaker { op } => speaker_cli(op.unwrap_or(SpeakerOp::Status)),
        Cmd::Settings => match settings::spawn() {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("pal settings: {e}");
                ExitCode::from(1)
            }
        },
        Cmd::Presentation { state } => client(
            Command::Presentation {
                on: state.map(|s| s == "on"),
            },
            false,
        ),
        Cmd::Folder { op } => match op.unwrap_or(FolderOp::List) {
            FolderOp::List => folder_list(),
            FolderOp::Use { folder } => {
                client_output(Command::PandoFolder { name: Some(folder) }, false)
            }
            FolderOp::Off => client_output(Command::PandoFolder { name: None }, false),
        },
        Cmd::ReloadConfig => client_output(Command::ReloadConfig, false),
        Cmd::Autostart { op } => {
            let op = match op {
                AutostartOp::Enable => "enable",
                AutostartOp::Disable => "disable",
                AutostartOp::Status => "status",
            };
            match autostart::run(op) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("pal autostart: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Cmd::Models => not_implemented("models"),
        Cmd::LlmModels { filter, json } => llm_models(&filter.join(" "), json),
    }
}

#[cfg(test)]
mod tests {
    use super::appimage_args;
    use std::ffi::OsString;

    fn v(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn appimage_drops_injected_daemon() {
        assert_eq!(
            appimage_args(v(&["pal", "daemon", "status"]), true),
            v(&["pal", "status"])
        );
        assert_eq!(
            appimage_args(v(&["pal", "daemon", "daemon"]), true),
            v(&["pal", "daemon"])
        );
        assert_eq!(
            appimage_args(v(&["pal", "daemon"]), true),
            v(&["pal", "daemon"])
        );
    }

    #[test]
    fn outside_appimage_args_are_untouched() {
        let a = v(&["pal", "daemon", "status"]);
        assert_eq!(appimage_args(a.clone(), false), a);
    }

    #[test]
    fn version_has_git_rev() {
        assert!(super::VERSION.starts_with(env!("CARGO_PKG_VERSION")));
        assert!(super::VERSION.ends_with(')'));
    }
}
