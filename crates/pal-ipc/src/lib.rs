//! Pando Pal IPC: one JSON object per line over a Unix socket (CLI, settings <-> daemon).
//!
//! Every request and response carries `v` (the protocol version). The daemon answers each
//! request line with exactly one response line; a version it does not speak is answered with
//! an error response, never by closing the socket silently.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub mod client;

/// Current protocol version.
pub const PROTOCOL_VERSION: u16 = 1;

/// Upper bound for one request/response line, newline included.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// Socket file name inside `$XDG_RUNTIME_DIR`.
pub const SOCKET_NAME: &str = "pando-pal.sock";

/// Lock file name inside `$XDG_RUNTIME_DIR` (single-instance guard).
pub const LOCK_NAME: &str = "pando-pal.lock";

/// Environment override for the socket path (tests, several instances while developing).
pub const SOCKET_ENV: &str = "PANDO_PAL_SOCKET";

/// What the client asks the daemon to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Start talking (or stop, when already listening): the hotkey action.
    Talk,
    /// Flip visibility.
    Toggle,
    Show,
    Hide,
    /// Report the daemon state.
    Status,
    /// Debug: force a character state (`auto` returns control to the director).
    State {
        name: String,
    },
    /// Change the character colour live and persist it to `config.toml`.
    Colour {
        name: String,
    },
    /// Debug: speak `text` through TTS. Answered when playback ends.
    Say {
        text: String,
    },
    /// Run a full turn from text (skipping STT). Answered when the turn ends, with a
    /// [`TurnReport`]. `silent`: no TTS (the answer is only returned).
    Ask {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        silent: bool,
        /// Ask for an agent turn (refused into a chat turn when `[agent]` is off).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        agent: bool,
    },
    /// Fast memory: `op` = `list`, `forget` (needs `key`) or `export`.
    Memory {
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// Re-read `config.toml` and apply what can change live (colour, context, pause
    /// learning, Pando). Answered with the state and, in `text`, what was applied and what
    /// needs a daemon restart (voice, memory on/off, decision).
    ReloadConfig,
    /// Switch the folder Pal runs `pando serve` in: a name or path from `[pando_serve]`, or
    /// nothing to stop Pal's server and use a running Pando. Persisted to `config.toml`.
    PandoFolder {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Pando's chat models (`GET /api/v1/models`), answered in `text` as a JSON array of
    /// [`ModelChoice`] (see [`parse_models`]).
    PandoModels,
    /// Presentation mode on/off (`None` = report only). Answered with the state.
    Presentation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
    },
    /// Voice profile (speaker check). `op`: `status`; `sample` (record one sentence from the
    /// microphone for the enrolment; answered when it is recorded); `save` (the recorded
    /// samples become the profile); `discard` (drop them); `test` (record one sentence and
    /// report its score against the profile); `forget` (delete the profile); `download`
    /// (fetch the speaker model, 28 MB, SHA-256 checked, then load it). Answered in `text`.
    Speaker {
        op: String,
    },
}

/// Sentences the user reads for the voice profile, one per sample.
pub const SPEAKER_PHRASES: [&str; 6] = [
    "Hoy es un día tranquilo y leo estas palabras sin prisa.",
    "Pips, abre el proyecto y dime qué ha cambiado desde ayer.",
    "El tren de las nueve llega a la estación con diez minutos de retraso.",
    "Me gusta el café con un poco de leche y sin azúcar.",
    "Siguiente diapositiva, por favor, y luego vuelve a la anterior.",
    "Mañana revisaremos el presupuesto con el equipo de diseño.",
];

/// Fewest samples for a profile.
pub const SPEAKER_MIN_SAMPLES: usize = 3;

/// Answer of [`Command::Speaker`] (JSON in `Response::text`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeakerReport {
    /// `[speaker] check`.
    pub check: bool,
    /// `[speaker] min_score` (percent).
    pub min_score: u8,
    /// The speaker model is loaded in `pando-stt`.
    pub ready: bool,
    /// Why it is not (empty when ready).
    #[serde(default)]
    pub why: String,
    /// Samples of the stored profile (`None` = no profile).
    pub profile: Option<u32>,
    /// When the profile was recorded.
    #[serde(default)]
    pub created: String,
    /// Enrolment samples recorded and not saved yet.
    pub pending: usize,
    /// Similarity of the sample just recorded to the profile (percent).
    pub score: Option<i32>,
    /// What happened, for people.
    pub message: String,
}

impl Command {
    /// Short name for logs.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Talk => "talk",
            Command::Toggle => "toggle",
            Command::Show => "show",
            Command::Hide => "hide",
            Command::Status => "status",
            Command::State { .. } => "state",
            Command::Colour { .. } => "colour",
            Command::Say { .. } => "say",
            Command::Ask { .. } => "ask",
            Command::Memory { .. } => "memory",
            Command::ReloadConfig => "reload_config",
            Command::PandoFolder { .. } => "pando_folder",
            Command::PandoModels => "pando_models",
            Command::Presentation { .. } => "presentation",
            Command::Speaker { .. } => "speaker",
        }
    }
}

/// One request line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub v: u16,
    #[serde(flatten)]
    pub cmd: Command,
}

impl Request {
    pub fn new(cmd: Command) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            cmd,
        }
    }
}

/// What the character is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Idle,
    Listening,
    Thinking,
    Speaking,
    Sleeping,
    Offline,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Idle => "idle",
            Mode::Listening => "listening",
            Mode::Thinking => "thinking",
            Mode::Speaking => "speaking",
            Mode::Sleeping => "sleeping",
            Mode::Offline => "offline",
        }
    }
}

/// Latencies of one turn (milliseconds; `None` = that stage did not happen).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latency {
    /// End of speech (second click or VAD silence) → final transcript.
    #[serde(default)]
    pub eos_to_final_ms: Option<u64>,
    /// Final transcript (or `pal ask` text) → first sentence from Pando.
    #[serde(default)]
    pub final_to_first_sentence_ms: Option<u64>,
    /// First sentence handed to TTS → its first audio queued for playback.
    #[serde(default)]
    pub first_sentence_to_audio_ms: Option<u64>,
    /// Whole turn, from the final transcript (or `pal ask`) to the end of playback.
    #[serde(default)]
    pub total_ms: Option<u64>,
    /// System One decision of an unsure utterance (config lookup included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_ms: Option<u64>,
}

impl Latency {
    /// `eos→final 12 ms, final→sentence 6200 ms, sentence→audio 70 ms` (stages that ran).
    pub fn summary(&self) -> String {
        let parts: Vec<String> = [
            ("eos→final", self.eos_to_final_ms),
            ("decision", self.decision_ms),
            ("final→first sentence", self.final_to_first_sentence_ms),
            ("first sentence→audio", self.first_sentence_to_audio_ms),
            ("total", self.total_ms),
        ]
        .iter()
        .filter_map(|(n, v)| v.map(|v| format!("{n} {v} ms")))
        .collect();
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// One of Pando's chat models, as `pando_models` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// Id to put in `config.toml` `model` (e.g. `copilot.gpt-6-luna`).
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Provider (`copilot`, `openrouter`, `ollama`, ...).
    #[serde(default)]
    pub provider: String,
}

impl ModelChoice {
    /// Every word of `query` appears in the id, name or provider (case-insensitive).
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!("{} {} {}", self.id, self.name, self.provider).to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|w| hay.contains(w))
    }
}

/// Decodes the `text` of a `pando_models` answer.
pub fn parse_models(text: &str) -> Result<Vec<ModelChoice>, ProtoError> {
    Ok(serde_json::from_str(text)?)
}

/// How a turn went (answer of `pal ask` / `pal say`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnReport {
    /// What was asked (transcript or `pal ask` text).
    pub text: String,
    /// `local:<intent>`, `pando`, `say`, `empty`, `offline`.
    pub route: String,
    /// What Pal answered (Pando's text, or the local confirmation).
    pub answer: String,
    /// The turn was cut short (barge-in, another `ask`).
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub latency: Latency,
    /// The System One decision, when the local matcher was unsure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionReport>,
    /// An agent turn (ADR 0003): Pando's tools ran without a per-call approval.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent: bool,
    /// Tools Pando started in this turn, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

/// How a System One decision went (the utterance went to Pando unless `accepted`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionReport {
    /// `accepted`, `below_floor`, `declined`, `no_slot`, `timeout`, `unavailable`, `error`.
    pub outcome: String,
    /// The matcher's unsure candidate (`colour`, `hide`, `launch` …).
    pub candidate: String,
    /// The intent System One chose, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// p(top) used by the policy (minimum over the questions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p: Option<f64>,
    #[serde(default)]
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Why there was no usable answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One connected output, as reported by the overlay (logical pixels).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputSummary {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// Daemon state as reported by `status` (and returned by every successful command).
///
/// Fields added after M0 carry `#[serde(default)]` so older/newer peers still decode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub visible: bool,
    pub mode: Mode,
    pub colour: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub version: String,
    pub config_path: PathBuf,
    /// Overlay status: `ok`, or `unavailable: <reason>`.
    #[serde(default)]
    pub overlay: String,
    /// Window tracker status: `running (N windows)`, or `unavailable: <reason>`.
    #[serde(default)]
    pub tracker: String,
    /// Tray status: `registered`, `waiting: <reason>`, `off`.
    #[serde(default)]
    pub tray: String,
    /// Where the character is: `resting DP-1`, `perched <app_id>`, `falling`, ...
    #[serde(default)]
    pub motion: String,
    /// Character state being drawn (`idle`, `perched`, `listening`, ...).
    #[serde(default)]
    pub character: String,
    /// True while `pal state <name>` overrides the director.
    #[serde(default)]
    pub forced_state: bool,
    /// Outputs known to the overlay.
    #[serde(default)]
    pub outputs: Vec<OutputSummary>,
    /// Voice workers: `ready`, `starting`, `down: <reason>`, `fatal: <reason>`, `off: <reason>`.
    #[serde(default)]
    pub voice: String,
    /// Pando connection: `online (vX)`, `connecting`, `offline: <reason>`, ...
    #[serde(default)]
    pub pando: String,
    /// Folder of the `pando serve` run by Pal: `<name> (<path>)`, empty when Pal runs none.
    #[serde(default)]
    pub pando_folder: String,
    /// Fast memory: `ok (N facts, M shortcuts)`, `off`, `error: <reason>`.
    #[serde(default)]
    pub memory: String,
    /// Conversation phase: `idle`, `listening`, `transcribing`, `thinking`, `speaking`.
    #[serde(default)]
    pub conversation: String,
    /// Last final transcript (trimmed to 120 characters).
    #[serde(default)]
    pub last_transcript: String,
    /// Latencies of the last finished turn.
    #[serde(default)]
    pub last_latency: Latency,
    /// System One fast path: `ready (<model>)`, `off …`, `unavailable: <reason>`, plus the
    /// last decision (`last: accepted colour p=0.93 70 ms`).
    #[serde(default)]
    pub decision: String,
    /// Agent mode (ADR 0003): `off`, `on (click, pal ask --agent)` …
    #[serde(default)]
    pub agent: String,
    /// Presentation mode: `off`, `on`, `on (keys unavailable: …)`.
    #[serde(default)]
    pub presentation: String,
    /// Voice profile and speaker check, e.g. `on (profile of 6 samples, min 50 %)`.
    #[serde(default)]
    pub speaker: String,
}

/// One response line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub v: u16,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Result of `ask` / `say`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnReport>,
    /// Text output of `memory`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Response {
    pub fn ok(state: State) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            state: Some(state),
            error: None,
            turn: None,
            text: None,
        }
    }

    /// Successful command with the state and a text summary (`reload_config`).
    pub fn ok_with_text(state: State, text: String) -> Self {
        Self {
            text: Some(text),
            ..Self::ok(state)
        }
    }

    /// Successful `ask` / `say`.
    pub fn turn(report: TurnReport) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            state: None,
            error: None,
            turn: Some(report),
            text: None,
        }
    }

    /// Successful command with text output.
    pub fn text(text: String) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            state: None,
            error: None,
            turn: None,
            text: Some(text),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            state: None,
            error: Some(msg.into()),
            turn: None,
            text: None,
        }
    }
}

/// Protocol-level errors.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("malformed message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported protocol version {got} (this build speaks {PROTOCOL_VERSION})")]
    Version { got: u16 },
    #[error("message longer than {MAX_LINE_BYTES} bytes")]
    TooLong,
}

/// Serialises `msg` as one line (trailing `\n`).
pub fn encode<T: Serialize>(msg: &T) -> Result<String, ProtoError> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    Ok(line)
}

/// Peeks the version first so that a future request shape still gets a clean version error.
fn check_version(line: &str) -> Result<(), ProtoError> {
    #[derive(Deserialize)]
    struct Versioned {
        v: u16,
    }
    let Versioned { v } = serde_json::from_str(line)?;
    if v != PROTOCOL_VERSION {
        return Err(ProtoError::Version { got: v });
    }
    Ok(())
}

/// Parses one request line (with or without the trailing newline).
pub fn decode_request(line: &str) -> Result<Request, ProtoError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    check_version(line)?;
    Ok(serde_json::from_str(line)?)
}

/// Parses one response line.
pub fn decode_response(line: &str) -> Result<Response, ProtoError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    check_version(line)?;
    Ok(serde_json::from_str(line)?)
}

/// Where the socket and the lock file live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub socket: PathBuf,
    pub lock: PathBuf,
}

/// `$PANDO_PAL_SOCKET`, else `$XDG_RUNTIME_DIR/pando-pal.sock`. The lock sits next to the socket.
pub fn paths() -> Result<Paths, String> {
    let socket = match std::env::var_os(SOCKET_ENV).filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None => {
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "XDG_RUNTIME_DIR is not set".to_owned())?;
            PathBuf::from(dir).join(SOCKET_NAME)
        }
    };
    let lock = socket.with_file_name(match socket.file_name() {
        Some(n) if n != SOCKET_NAME => format!("{}.lock", n.to_string_lossy()),
        _ => LOCK_NAME.to_owned(),
    });
    Ok(Paths { socket, lock })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State {
            visible: true,
            mode: Mode::Listening,
            colour: "coral".to_owned(),
            pid: 42,
            uptime_secs: 7,
            version: "0.1.0".to_owned(),
            config_path: PathBuf::from("/home/u/.config/pando-pal/config.toml"),
            overlay: "ok".to_owned(),
            tracker: "running (3 windows)".to_owned(),
            tray: "off".to_owned(),
            motion: "perched org.mozilla.firefox".to_owned(),
            character: "listening".to_owned(),
            forced_state: false,
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                scale: 1.25,
            }],
            voice: "ready".to_owned(),
            pando: "online (v1.6.0)".to_owned(),
            memory: "ok (2 facts, 0 shortcuts)".to_owned(),
            conversation: "listening".to_owned(),
            last_transcript: "qué hora es".to_owned(),
            last_latency: Latency {
                eos_to_final_ms: Some(12),
                ..Latency::default()
            },
            decision: "ready (tev1:0.8b)".to_owned(),
            pando_folder: "work (/srv/work)".to_owned(),
            agent: "off".to_owned(),
            presentation: "off".to_owned(),
            speaker: "off".to_owned(),
        }
    }

    #[test]
    fn request_wire_format() -> Result<(), ProtoError> {
        let line = encode(&Request::new(Command::Status))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"status\"}\n");
        Ok(())
    }

    #[test]
    fn request_roundtrip_all_commands() -> Result<(), ProtoError> {
        for cmd in [
            Command::Talk,
            Command::Toggle,
            Command::Show,
            Command::Hide,
            Command::Status,
            Command::State {
                name: "thinking".to_owned(),
            },
            Command::Colour {
                name: "menta".to_owned(),
            },
            Command::Say {
                text: "Hola".to_owned(),
            },
            Command::Ask {
                text: "qué hora es".to_owned(),
                silent: true,
                agent: false,
            },
            Command::Ask {
                text: "hola".to_owned(),
                silent: false,
                agent: true,
            },
            Command::Memory {
                op: "list".to_owned(),
                key: None,
            },
            Command::Memory {
                op: "forget".to_owned(),
                key: Some("proyecto".to_owned()),
            },
            Command::ReloadConfig,
            Command::PandoModels,
        ] {
            let line = encode(&Request::new(cmd.clone()))?;
            assert!(line.ends_with('\n'));
            assert_eq!(line.matches('\n').count(), 1);
            assert_eq!(decode_request(&line)?, Request::new(cmd));
        }
        Ok(())
    }

    #[test]
    fn argument_commands_wire_format() -> Result<(), ProtoError> {
        let line = encode(&Request::new(Command::State {
            name: "auto".to_owned(),
        }))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"state\",\"name\":\"auto\"}\n");
        let line = encode(&Request::new(Command::Colour {
            name: "lila".to_owned(),
        }))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"colour\",\"name\":\"lila\"}\n");
        let line = encode(&Request::new(Command::Ask {
            text: "hola".to_owned(),
            silent: false,
            agent: false,
        }))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"ask\",\"text\":\"hola\"}\n");
        let line = encode(&Request::new(Command::Memory {
            op: "export".to_owned(),
            key: None,
        }))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"memory\",\"op\":\"export\"}\n");
        // Missing argument is a malformed request.
        assert!(decode_request("{\"v\":1,\"cmd\":\"colour\"}").is_err());
        Ok(())
    }

    #[test]
    fn pando_models_wire_format() -> Result<(), ProtoError> {
        let line = encode(&Request::new(Command::PandoModels))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"pando_models\"}\n");
        let models = parse_models(
            "[{\"id\":\"copilot.gpt-6-luna\",\"name\":\"GPT-6 Luna\",\"provider\":\"copilot\"},\
             {\"id\":\"x\"}]",
        )?;
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "GPT-6 Luna");
        assert_eq!(models[1].name, "");
        Ok(())
    }

    #[test]
    fn reload_config_wire_format() -> Result<(), ProtoError> {
        let line = encode(&Request::new(Command::ReloadConfig))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"reload_config\"}\n");
        assert_eq!(Command::ReloadConfig.name(), "reload_config");
        let resp = Response::ok_with_text(state(), "applied: colour".to_owned());
        let back = decode_response(&encode(&resp)?)?;
        assert!(back.ok);
        assert_eq!(back.text.as_deref(), Some("applied: colour"));
        assert_eq!(back.state, Some(state()));
        Ok(())
    }

    #[test]
    fn m0_state_without_new_fields_still_decodes() -> Result<(), ProtoError> {
        let line = "{\"v\":1,\"ok\":true,\"state\":{\"visible\":true,\"mode\":\"idle\",\
                    \"colour\":\"alamo\",\"pid\":1,\"uptime_secs\":2,\"version\":\"0.1.0\",\
                    \"config_path\":\"/x\"}}";
        let r = decode_response(line)?;
        let s = r.state.ok_or(ProtoError::TooLong)?;
        assert!(s.outputs.is_empty());
        assert_eq!(s.overlay, "");
        assert_eq!(s.voice, "");
        assert_eq!(s.last_latency, Latency::default());
        Ok(())
    }

    #[test]
    fn response_roundtrip() -> Result<(), ProtoError> {
        let ok = Response::ok(state());
        assert_eq!(decode_response(&encode(&ok)?)?, ok);
        let err = Response::err("nope");
        let line = encode(&err)?;
        assert!(!line.contains("state"));
        assert_eq!(decode_response(&line)?, err);
        let t = Response::turn(TurnReport {
            text: "hola".into(),
            route: "pando".into(),
            answer: "¡Hola!".into(),
            latency: Latency {
                final_to_first_sentence_ms: Some(6200),
                ..Latency::default()
            },
            ..TurnReport::default()
        });
        assert_eq!(decode_response(&encode(&t)?)?, t);
        let x = Response::text("facts: 0".into());
        assert_eq!(decode_response(&encode(&x)?)?, x);
        Ok(())
    }

    #[test]
    fn latency_summary() {
        assert_eq!(Latency::default().summary(), "none");
        let l = Latency {
            eos_to_final_ms: Some(12),
            first_sentence_to_audio_ms: Some(70),
            ..Latency::default()
        };
        assert_eq!(l.summary(), "eos→final 12 ms, first sentence→audio 70 ms");
    }

    #[test]
    fn mode_wire_names() -> Result<(), ProtoError> {
        let line = encode(&Response::ok(state()))?;
        assert!(line.contains("\"mode\":\"listening\""));
        assert_eq!(Mode::Listening.as_str(), "listening");
        Ok(())
    }

    #[test]
    fn rejects_other_versions() {
        let e = decode_request("{\"v\":2,\"cmd\":\"status\"}");
        assert!(matches!(e, Err(ProtoError::Version { got: 2 })));
        let e = decode_response("{\"v\":0,\"ok\":true}");
        assert!(matches!(e, Err(ProtoError::Version { got: 0 })));
    }

    #[test]
    fn rejects_garbage_and_unknown_commands() {
        assert!(matches!(decode_request("hello"), Err(ProtoError::Json(_))));
        assert!(matches!(
            decode_request("{\"cmd\":\"status\"}"),
            Err(ProtoError::Json(_))
        ));
        assert!(matches!(
            decode_request("{\"v\":1,\"cmd\":\"rm -rf\"}"),
            Err(ProtoError::Json(_))
        ));
    }

    #[test]
    fn rejects_oversized_lines() {
        let big = format!(
            "{{\"v\":1,\"cmd\":\"status\",\"x\":\"{}\"}}",
            "a".repeat(MAX_LINE_BYTES)
        );
        assert!(matches!(decode_request(&big), Err(ProtoError::TooLong)));
    }
}
