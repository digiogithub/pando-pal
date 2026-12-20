//! Pando Pal configuration.
//!
//! The file lives at `~/.config/pando-pal/config.toml` (XDG config dir). Every field has a
//! default, so a partial or empty file is valid; unknown fields are rejected to catch typos.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// File name inside the config directory.
pub const CONFIG_FILE: &str = "config.toml";

/// Comment written at the top of a new config file.
const HEADER: &str = "# Pando Pal configuration. Missing fields take their defaults.\n# Remove `model` to let Pando pick its own model (slower first answer).\n\n";

/// Errors while locating, reading or writing the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot determine the user's config directory (is $HOME set?)")]
    NoConfigDir,
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("cannot serialise config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Character colour palette (proposal §4.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Colour {
    #[default]
    Alamo,
    Coral,
    Menta,
    Cielo,
    Lila,
    Grafito,
}

impl Colour {
    /// All colours in display order.
    pub const ALL: [Colour; 6] = [
        Colour::Alamo,
        Colour::Coral,
        Colour::Menta,
        Colour::Cielo,
        Colour::Lila,
        Colour::Grafito,
    ];

    /// The config / IPC name.
    pub fn as_str(self) -> &'static str {
        match self {
            Colour::Alamo => "alamo",
            Colour::Coral => "coral",
            Colour::Menta => "menta",
            Colour::Cielo => "cielo",
            Colour::Lila => "lila",
            Colour::Grafito => "grafito",
        }
    }
}

/// Character shape (the look of Pal on the desktop).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// The soft ball with eyes.
    #[default]
    Classic,
    Cell,
    Wisp,
    Bot,
    Waves,
    Constellation,
    Lumen,
}

impl Shape {
    /// All shapes in display order.
    pub const ALL: [Shape; 7] = [
        Shape::Classic,
        Shape::Cell,
        Shape::Wisp,
        Shape::Bot,
        Shape::Waves,
        Shape::Constellation,
        Shape::Lumen,
    ];

    /// The config / IPC name.
    pub fn as_str(self) -> &'static str {
        match self {
            Shape::Classic => "classic",
            Shape::Cell => "cell",
            Shape::Wisp => "wisp",
            Shape::Bot => "bot",
            Shape::Waves => "waves",
            Shape::Constellation => "constellation",
            Shape::Lumen => "lumen",
        }
    }
}

/// Error for an unknown colour name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown colour {0:?} (expected alamo|coral|menta|cielo|lila|grafito)")]
pub struct UnknownColour(pub String);

impl std::str::FromStr for Colour {
    type Err = UnknownColour;

    /// Case-insensitive config name; `álamo` is accepted too.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.trim().to_lowercase();
        let key = if lower == "álamo" { "alamo" } else { &lower };
        Colour::ALL
            .into_iter()
            .find(|c| c.as_str() == key)
            .ok_or_else(|| UnknownColour(s.to_owned()))
    }
}

/// Which application context is sent to Pando with each request (decision Q5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextConfig {
    /// Send the focused window title (the app id is always sent unless excluded).
    pub send_title: bool,
    /// App ids for which no context at all is sent.
    pub exclude_apps: Vec<String>,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            send_title: true,
            exclude_apps: Vec::new(),
        }
    }
}

/// Pando model suggested for voice turns (fast first token; measured 2026-12-11: 2.6 s vs
/// 3.2–6.2 s with Pando's automatic routing). Written into new config files only.
pub const SUGGESTED_VOICE_MODEL: &str = "copilot.claude-haiku-5.5";

/// Models offered first in the settings window, fastest first. Median time to first text with
/// the `voice` profile, measured 2026-12-12: 1.1 s, 1.3 s and 2.2 s.
pub const FAST_VOICE_MODELS: [&str; 3] = [
    SUGGESTED_VOICE_MODEL,
    "copilot.gpt-6-luna",
    "copilot.mai-code-2",
];

/// Pando chat profile sent with every turn (`"profile"` in `POST /api/v1/chat/stream`).
/// `voice` skips Pando's context enricher, persona auto-select, auto-router and memory search;
/// Pando v1.10.0 and older ignore the field.
pub const DEFAULT_PANDO_PROFILE: &str = "voice";

/// Default TTS voice (a model directory name).
pub const DEFAULT_VOICE: &str = "piper-es_ES-davefx-medium";

/// Voice settings (`[voice]`). Worker and model paths default to the lookup described in
/// `docs/m2-design.md` ("Worker binaries"); `None` means "look it up".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceSettings {
    /// `pando-stt` binary. `None` = `$PANDO_PAL_STT_WORKER`, next to `pal`, then `PATH`.
    pub stt_worker: Option<PathBuf>,
    /// `pando-tts` binary. `None` = `$PANDO_PAL_TTS_WORKER`, next to `pal`, then `PATH`.
    pub tts_worker: Option<PathBuf>,
    /// Models directory. `None` = `~/.local/share/pando-pal/models`, falling back (read-only)
    /// to `~/.local/share/pando-assistant/models` when ours does not exist.
    pub models_dir: Option<PathBuf>,
    /// TTS voice id: a model directory name, looked up first in
    /// `~/.local/share/pando-pal/voices/`, then in the models dir. Piper, Kokoro and
    /// Supertonic go to `pando-tts`; a Phonon checkpoint (`phonon-40m-es`) to Phonon's server.
    pub voice: String,
    /// Voice inside a multi-voice model: a Phonon voice name (`Iker`) or a Kokoro speaker.
    /// Empty = the model's default.
    pub speaker: String,
    /// Phonon's `ptts-openai-server`, used when `voice` is a Phonon checkpoint. `None` =
    /// `$PANDO_PAL_PHONON_SERVER`, next to `pal`, `PATH`, then `~/.local/share/pando-pal/bin/`.
    pub phonon_server: Option<PathBuf>,
    /// Language code for STT, TTS normalisation and memory (`es`, `en`).
    pub language: String,
    /// Silence after speech that ends listening (milliseconds).
    pub end_of_speech_ms: u64,
    /// Start listening when one of `wake_phrases` is said. Off by default because the
    /// microphone stays open while it is on (audio is checked locally and never stored).
    pub wake_enabled: bool,
    /// What to say to start listening.
    pub wake_phrases: Vec<String>,
    /// After a spoken answer, keep listening this many seconds for a reply (0 = off).
    pub follow_up_secs: u64,
}

/// Longest `follow_up_secs`.
pub const MAX_FOLLOW_UP_SECS: u64 = 30;

/// Default `end_of_speech_ms`: long enough for a pause to think in the middle of a sentence.
pub const DEFAULT_END_OF_SPEECH_MS: u64 = 1200;

impl VoiceSettings {
    /// A change from `self` to `new` needs the voice engine to start again. The rest
    /// (pauses, wake phrase, follow-up) applies live.
    pub fn needs_restart(&self, new: &Self) -> bool {
        let mut probe = self.clone();
        probe.copy_live(new);
        probe != *new
    }

    /// Takes over the settings that apply live.
    pub fn copy_live(&mut self, new: &Self) {
        self.end_of_speech_ms = new.end_of_speech_ms;
        self.wake_enabled = new.wake_enabled;
        self.wake_phrases.clone_from(&new.wake_phrases);
        self.follow_up_secs = new.follow_up_secs;
    }

    /// The phrases in use: none when the wake phrase is off.
    pub fn active_wake_phrases(&self) -> Vec<String> {
        self.wake_phrases
            .iter()
            .map(|p| p.trim().to_owned())
            .filter(|p| self.wake_enabled && !p.is_empty())
            .collect()
    }
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            stt_worker: None,
            tts_worker: None,
            models_dir: None,
            voice: DEFAULT_VOICE.to_owned(),
            speaker: String::new(),
            phonon_server: None,
            language: "es".to_owned(),
            end_of_speech_ms: DEFAULT_END_OF_SPEECH_MS,
            wake_enabled: false,
            wake_phrases: vec!["Hola Pando".to_owned(), "Hola Pips".to_owned()],
            follow_up_secs: 5,
        }
    }
}

/// Accepts the M1 form `voice = "<id>"` as well as the `[voice]` table.
fn voice_compat<'de, D>(d: D) -> Result<VoiceSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Form {
        Id(String),
        Table(VoiceSettings),
    }
    Ok(match Form::deserialize(d)? {
        Form::Id(voice) => VoiceSettings {
            voice,
            ..VoiceSettings::default()
        },
        Form::Table(t) => t,
    })
}

/// Fast memory settings (`[memory]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemorySettings {
    /// Use the fast memory (local intents, facts). Off = everything goes to Pando.
    pub enabled: bool,
    /// Keep the rolling utterance log used for learning.
    pub log_utterances: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            log_utterances: true,
        }
    }
}

/// Default hard deadline of one System One decision (config lookup included), in ms.
pub const DEFAULT_DECISION_TIMEOUT_MS: u64 = 600;

/// System One fast path for ambiguous utterances (`[decision]`, proposal §3.5).
///
/// When the local matcher is unsure, Pal asks Pando's decision model (System One,
/// `GET /api/v1/config/decision-model` → `POST {base}/v1/systemone`) to classify the
/// utterance into one of a few local intents. It fails closed: any error, timeout or low
/// confidence sends the utterance to Pando as before. Read at daemon start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecisionSettings {
    /// Use System One when Pando exposes a decision model (or `base_url` is set).
    pub enabled: bool,
    /// Hard deadline of one decision in ms, config lookup included (clamped to 100–2000).
    pub timeout_ms: u64,
    /// Override of the System One base URL, e.g. `http://127.0.0.1:11434` for a local
    /// Ollama (needed when Pando's provider is remote and its key is only stored in Pando).
    /// `None` = Pando's `effectiveBaseURL`.
    pub base_url: Option<String>,
    /// Override of the decision model name (e.g. `tev1:0.8b`). `None` = Pando's model.
    pub model: Option<String>,
}

impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_ms: DEFAULT_DECISION_TIMEOUT_MS,
            base_url: None,
            model: None,
        }
    }
}

/// Agent mode (ADR 0003, `docs/m3-design.md`): turns that may run Pando's tools without a
/// per-call approval. Applies live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentSettings {
    /// Allow agent turns at all. Off by default.
    pub enabled: bool,
    /// A click on the character (also tray Talk, `pal talk`, the hotkey) starts an agent turn.
    pub click: bool,
    /// What the user says to allow an action Pando never auto-approves.
    pub confirm_phrase: String,
    /// Add a random word to the confirm phrase each time ("confirmo naranja"), so a
    /// recording or a video of the user cannot confirm.
    pub challenge: bool,
}

/// Speaker check (ADR 0003, `docs/m3-design.md` §5): only the enrolled voice may use the
/// wake phrase and the presentation commands. The enrolment lives in
/// `$XDG_DATA_HOME/pando-pal/speaker.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpeakerSettings {
    /// Ignore wake phrases and commands in other voices. Needs an enrolment. Applies live.
    pub check: bool,
    /// Lowest similarity accepted, in percent (50 = cosine 0.50). Applies live.
    pub min_score: u8,
    /// Speaker-embedding model (CAM++ ONNX). `None` = `$XDG_DATA_HOME/pando-pal/speaker/`,
    /// then the voice models directory. Restart needed.
    pub model: Option<PathBuf>,
}

/// Default [`SpeakerSettings::min_score`].
pub const DEFAULT_SPEAKER_MIN_SCORE: u8 = 50;

impl Default for SpeakerSettings {
    fn default() -> Self {
        Self {
            check: false,
            min_score: DEFAULT_SPEAKER_MIN_SCORE,
            model: None,
        }
    }
}

/// Presentation mode (ADR 0003): which apps receive presentation keys. Applies live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresentationSettings {
    /// A key is sent only when the focused window's app id contains one of these (case
    /// insensitive).
    pub apps: Vec<String>,
}

impl Default for PresentationSettings {
    fn default() -> Self {
        Self {
            apps: [
                "libreoffice",
                "firefox",
                "chromium",
                "chrome",
                "brave",
                "papers",
                "evince",
                "okular",
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }
}

/// Default `[agent] confirm_phrase`.
pub const DEFAULT_CONFIRM_PHRASE: &str = "confirmo";

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            click: true,
            confirm_phrase: DEFAULT_CONFIRM_PHRASE.to_owned(),
            challenge: true,
        }
    }
}

/// One folder Pal can run `pando serve` in (`[[pando_serve.folders]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PandoFolder {
    /// Name shown in the settings window, the tray and `pal folder`.
    pub name: String,
    /// Absolute path. Pando reads the folder's own config (`.pando.toml`) on top of the
    /// user's global one, and keeps its data in `<path>/.pando`.
    pub path: PathBuf,
}

/// The `pando serve` Pal runs itself (`[pando_serve]`).
///
/// With an `active` folder, the daemon starts `pando serve` there, talks only to that server
/// and stops it when the folder changes or Pal quits. Without one, Pal uses
/// `pando_endpoint` or finds a running Pando, and starts nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PandoServeSettings {
    /// Path of the folder in use (normally one of `folders`). `None` = Pal starts no server.
    pub active: Option<PathBuf>,
    /// `pando` binary. `None` = `PATH`, then `~/bin`, `~/.local/bin`, `/usr/local/bin`.
    pub command: Option<PathBuf>,
    /// The folders to choose from.
    pub folders: Vec<PandoFolder>,
}

impl PandoServeSettings {
    /// Finds a folder by name (case-insensitive) or by path.
    pub fn find(&self, key: &str) -> Option<&PandoFolder> {
        let key = key.trim();
        self.folders
            .iter()
            .find(|f| f.name.to_lowercase() == key.to_lowercase())
            .or_else(|| self.folders.iter().find(|f| f.path == Path::new(key)))
    }

    /// Display name of the active folder.
    pub fn active_name(&self) -> Option<String> {
        let path = self.active.as_deref()?;
        Some(match self.folders.iter().find(|f| f.path == path) {
            Some(f) => f.name.clone(),
            None => folder_name(path),
        })
    }
}

/// Default name of a folder: its last component.
pub fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Default `assistant_name`: Pips, "Pando interactive pal system".
pub const DEFAULT_ASSISTANT_NAME: &str = "Pips";

/// Default hotkey help text: Pal does not grab keys itself, COSMIC runs `pal talk`.
pub const DEFAULT_HOTKEY_HELP: &str =
    "COSMIC Settings > Keyboard > Custom shortcuts: add a shortcut that runs `pal talk`";

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Character colour.
    pub colour: Colour,
    /// Character shape.
    pub shape: Shape,
    /// Character size in percent of the full size, from [`MIN_SIZE_PERCENT`] to 100.
    /// Values outside that range are clamped (see [`Config::size_factor`]).
    pub size: u8,
    /// How the assistant calls itself (sent to Pando with every question).
    pub assistant_name: String,
    /// Voice settings. The M1 form `voice = "<id>"` is still accepted.
    #[serde(deserialize_with = "voice_compat")]
    pub voice: VoiceSettings,
    /// Pando base URL; `None` means discovery (instance registry + fallback port). Not used
    /// while `pando_serve.active` is set.
    pub pando_endpoint: Option<String>,
    /// Pando model id for Pal's session; `None` (key absent) lets Pando pick its default.
    ///
    /// A missing key always means "Pando decides" (field-level serde default), while a
    /// freshly created config file starts with [`SUGGESTED_VOICE_MODEL`] because Pando's
    /// automatic routing adds seconds of latency before the first token.
    #[serde(default)]
    pub model: Option<String>,
    /// Pando chat profile for Pal's turns; empty string = none (Pando's full pipeline).
    pub pando_profile: String,
    /// Application context sent to Pando.
    pub context: ContextConfig,
    /// Fast memory.
    pub memory: MemorySettings,
    /// System One fast path for ambiguous utterances.
    pub decision: DecisionSettings,
    /// The `pando serve` Pal runs itself.
    pub pando_serve: PandoServeSettings,
    /// Agent mode.
    pub agent: AgentSettings,
    /// Presentation mode.
    pub presentation: PresentationSettings,
    /// Speaker check.
    pub speaker: SpeakerSettings,
    /// How to bind the talk hotkey (shown in settings and `pal status`).
    pub hotkey_help: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            colour: Colour::default(),
            shape: Shape::default(),
            size: 100,
            assistant_name: DEFAULT_ASSISTANT_NAME.to_owned(),
            voice: VoiceSettings::default(),
            pando_endpoint: None,
            model: Some(SUGGESTED_VOICE_MODEL.to_owned()),
            pando_profile: DEFAULT_PANDO_PROFILE.to_owned(),
            context: ContextConfig::default(),
            memory: MemorySettings::default(),
            decision: DecisionSettings::default(),
            pando_serve: PandoServeSettings::default(),
            agent: AgentSettings::default(),
            presentation: PresentationSettings::default(),
            speaker: SpeakerSettings::default(),
            hotkey_help: DEFAULT_HOTKEY_HELP.to_owned(),
        }
    }
}

/// Smallest character size, in percent.
pub const MIN_SIZE_PERCENT: u8 = 20;

impl Config {
    /// The character size as a factor in `[0.2, 1.0]`.
    pub fn size_factor(&self) -> f32 {
        f32::from(self.size.clamp(MIN_SIZE_PERCENT, 100)) / 100.0
    }

    /// Parses a TOML document (missing fields take their defaults).
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Serialises to TOML.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads `path`, writing the defaults there first when it does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        let io_err = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let cfg = Self::default();
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir).map_err(io_err)?;
                }
                let body = format!("{HEADER}{}", cfg.to_toml()?);
                fs::write(path, body).map_err(io_err)?;
                Ok(cfg)
            }
            Err(e) => Err(io_err(e)),
        }
    }

    /// Writes the config to `path` atomically (temporary file + rename).
    ///
    /// When `path` already holds a TOML document, it is updated in place with `toml_edit`:
    /// comments, blank lines, key order and the formatting of unchanged values are kept;
    /// changed values are replaced (keeping the comment on their line), new keys are
    /// appended and keys that are no longer set are removed. A missing or unparsable file is
    /// rewritten from scratch.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io_err = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io_err)?;
        }
        let fresh = self.to_toml()?;
        let existing = fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok());
        let body = match (existing, fresh.parse::<toml_edit::DocumentMut>()) {
            (Some(mut doc), Ok(new)) => {
                merge_table(doc.as_table_mut(), new.as_table());
                doc.to_string()
            }
            _ => format!("{HEADER}{fresh}"),
        };
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body).map_err(io_err)?;
        fs::rename(&tmp, path).map_err(io_err)
    }

    /// Loads the default config file, creating it on first run.
    pub fn load_default() -> Result<(Self, PathBuf), ConfigError> {
        let path = default_path()?;
        let cfg = Self::load_or_create(&path)?;
        Ok((cfg, path))
    }
}

/// Updates `dst` to hold exactly the keys and values of `src`, keeping `dst`'s comments and
/// formatting wherever the value did not change.
fn merge_table(dst: &mut toml_edit::Table, src: &toml_edit::Table) {
    use toml_edit::Item;
    let stale: Vec<String> = dst
        .iter()
        .filter(|(k, _)| !src.contains_key(k))
        .map(|(k, _)| k.to_owned())
        .collect();
    for k in stale {
        dst.remove(&k);
    }
    for (k, new) in src.iter() {
        match (dst.get_mut(k), new) {
            (Some(Item::Table(old)), Item::Table(new)) => merge_table(old, new),
            (Some(Item::Value(old)), Item::Value(new)) => {
                if bare(old) != bare(new) {
                    let decor = old.decor().clone();
                    *old = new.clone();
                    *old.decor_mut() = decor;
                }
            }
            _ => {
                dst.insert(k, new.clone());
            }
        }
    }
}

/// A value's text without surrounding whitespace or comments.
fn bare(v: &toml_edit::Value) -> String {
    let mut v = v.clone();
    v.decor_mut().clear();
    v.to_string()
}

/// `~/.config/pando-pal` (XDG), honouring `$XDG_CONFIG_HOME`.
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    directories::ProjectDirs::from("", "", "pando-pal")
        .map(|d| d.config_dir().to_path_buf())
        .ok_or(ConfigError::NoConfigDir)
}

/// `~/.config/pando-pal/config.toml`.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join(CONFIG_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pando_serve_folders_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(Config::parse("", Path::new("x"))?.pando_serve.active, None);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        fs::write(&path, "colour = \"menta\" # mine\n")?;
        let mut c = Config::load_or_create(&path)?;
        for name in ["Work", "home"] {
            c.pando_serve.folders.push(PandoFolder {
                name: name.to_owned(),
                path: PathBuf::from(format!("/srv/{name}")),
            });
            c.pando_serve.active = Some(PathBuf::from(format!("/srv/{name}")));
            c.save(&path)?;
            assert_eq!(Config::load_or_create(&path)?, c);
        }
        assert!(fs::read_to_string(&path)?.contains("# mine"));
        let s = &mut c.pando_serve;
        assert_eq!(s.active_name().as_deref(), Some("home"));
        assert_eq!(s.find("work").map(|f| f.name.as_str()), Some("Work"));
        assert_eq!(s.find("/srv/home").map(|f| f.name.as_str()), Some("home"));
        assert!(s.find("nope").is_none());
        s.folders.clear();
        assert_eq!(s.active_name().as_deref(), Some("home"));
        s.active = None;
        c.save(&path)?;
        assert_eq!(Config::load_or_create(&path)?, c);
        Ok(())
    }

    #[test]
    fn live_voice_settings() {
        let old = VoiceSettings::default();
        assert!(old.active_wake_phrases().is_empty(), "off by default");
        let mut new = VoiceSettings {
            end_of_speech_ms: 2000,
            wake_enabled: true,
            wake_phrases: vec![" Hola Pips ".to_owned(), String::new()],
            follow_up_secs: 0,
            ..old.clone()
        };
        assert!(!old.needs_restart(&new));
        assert_eq!(new.active_wake_phrases(), ["Hola Pips"]);
        new.language = "en".to_owned();
        assert!(old.needs_restart(&new));
    }

    #[test]
    fn missing_model_key_means_pando_decides() -> Result<(), ConfigError> {
        let c = Config::parse("colour = \"menta\"\n", Path::new("x"))?;
        assert_eq!(c.model, None);
        assert_eq!(c.pando_profile, DEFAULT_PANDO_PROFILE);
        Ok(())
    }

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.colour, Colour::Alamo);
        assert!(c.context.send_title);
        assert!(c.context.exclude_apps.is_empty());
        assert_eq!(c.pando_endpoint, None);
        assert_eq!(c.model.as_deref(), Some(SUGGESTED_VOICE_MODEL));
        assert_eq!(c.voice.voice, DEFAULT_VOICE);
        assert_eq!(c.voice.language, "es");
        assert_eq!(c.voice.end_of_speech_ms, DEFAULT_END_OF_SPEECH_MS);
        assert_eq!(c.voice.stt_worker, None);
        assert_eq!(c.voice.models_dir, None);
        assert!(c.memory.enabled);
        assert!(c.memory.log_utterances);
        assert!(c.decision.enabled);
        assert_eq!(c.decision.timeout_ms, DEFAULT_DECISION_TIMEOUT_MS);
        assert_eq!(c.decision.base_url, None);
        assert_eq!(c.hotkey_help, DEFAULT_HOTKEY_HELP);
    }

    #[test]
    fn empty_file_is_all_defaults_except_model() -> Result<(), ConfigError> {
        // A missing `model` key means "Pando decides"; only new files get the suggestion.
        let expected = Config {
            model: None,
            ..Config::default()
        };
        assert_eq!(Config::parse("", Path::new("x"))?, expected);
        Ok(())
    }

    #[test]
    fn partial_file_keeps_other_defaults() -> Result<(), ConfigError> {
        let c = Config::parse(
            "colour = \"lila\"\n[context]\nexclude_apps = [\"org.keepassxc.KeePassXC\"]\n",
            Path::new("x"),
        )?;
        assert_eq!(c.colour, Colour::Lila);
        assert!(c.context.send_title);
        assert_eq!(c.context.exclude_apps, vec!["org.keepassxc.KeePassXC"]);
        assert_eq!(c.voice, Config::default().voice);
        Ok(())
    }

    #[test]
    fn voice_table_and_legacy_string() -> Result<(), ConfigError> {
        let c = Config::parse(
            "[voice]\nstt_worker = \"/opt/pando-stt\"\nend_of_speech_ms = 800\n\
             [memory]\nlog_utterances = false\n",
            Path::new("x"),
        )?;
        assert_eq!(c.voice.stt_worker, Some(PathBuf::from("/opt/pando-stt")));
        assert_eq!(c.voice.end_of_speech_ms, 800);
        assert_eq!(c.voice.voice, DEFAULT_VOICE);
        assert!(c.memory.enabled);
        assert!(!c.memory.log_utterances);
        // M1 files wrote `voice = "<id>"` at the top level.
        let c = Config::parse("voice = \"piper-es_MX-claude-high\"\n", Path::new("x"))?;
        assert_eq!(c.voice.voice, "piper-es_MX-claude-high");
        assert_eq!(c.voice.language, "es");
        assert!(Config::parse("[voice]\nvoz = \"x\"\n", Path::new("x")).is_err());
        Ok(())
    }

    #[test]
    fn decision_table() -> Result<(), ConfigError> {
        let c = Config::parse(
            "[decision]\nenabled = false\ntimeout_ms = 450\n\
             base_url = \"http://127.0.0.1:11434\"\nmodel = \"tev1:0.8b\"\n",
            Path::new("x"),
        )?;
        assert!(!c.decision.enabled);
        assert_eq!(c.decision.timeout_ms, 450);
        assert_eq!(
            c.decision.base_url.as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(c.decision.model.as_deref(), Some("tev1:0.8b"));
        assert!(Config::parse("[decision]\nfloor = 0.5\n", Path::new("x")).is_err());
        Ok(())
    }

    #[test]
    fn rejects_unknown_colour_and_fields() {
        assert!(Config::parse("colour = \"pink\"", Path::new("x")).is_err());
        assert!(Config::parse("colur = \"lila\"", Path::new("x")).is_err());
    }

    #[test]
    fn roundtrip() -> Result<(), ConfigError> {
        let c = Config {
            colour: Colour::Grafito,
            pando_endpoint: Some("http://localhost:8765".to_owned()),
            model: Some("claude-haiku".to_owned()),
            voice: VoiceSettings {
                tts_worker: Some(PathBuf::from("/usr/bin/pando-tts")),
                models_dir: Some(PathBuf::from("/m")),
                ..VoiceSettings::default()
            },
            memory: MemorySettings {
                enabled: false,
                log_utterances: false,
            },
            ..Config::default()
        };
        let text = c.to_toml()?;
        assert_eq!(Config::parse(&text, Path::new("x"))?, c);
        Ok(())
    }

    #[test]
    fn colour_names_match_serde() -> Result<(), ConfigError> {
        for col in Colour::ALL {
            let c = Config::parse(&format!("colour = \"{}\"", col.as_str()), Path::new("x"))?;
            assert_eq!(c.colour, col);
        }
        Ok(())
    }

    #[test]
    fn size_defaults_to_full_and_is_clamped() -> Result<(), ConfigError> {
        let c = Config::parse("", Path::new("x"))?;
        assert_eq!(c.size, 100);
        assert!((c.size_factor() - 1.0).abs() < f32::EPSILON);
        let c = Config::parse("size = 50\n", Path::new("x"))?;
        assert!((c.size_factor() - 0.5).abs() < f32::EPSILON);
        let c = Config::parse("size = 5\n", Path::new("x"))?;
        assert!((c.size_factor() - 0.2).abs() < f32::EPSILON);
        let c = Config::parse("size = 250\n", Path::new("x"))?;
        assert!((c.size_factor() - 1.0).abs() < f32::EPSILON);
        Ok(())
    }

    #[test]
    fn shape_defaults_to_classic_and_parses() -> Result<(), ConfigError> {
        assert_eq!(Config::parse("", Path::new("x"))?.shape, Shape::Classic);
        for s in Shape::ALL {
            let c = Config::parse(&format!("shape = \"{}\"\n", s.as_str()), Path::new("x"))?;
            assert_eq!(c.shape, s);
        }
        assert!(Config::parse("shape = \"blob\"\n", Path::new("x")).is_err());
        Ok(())
    }

    #[test]
    fn colour_from_str() {
        for col in Colour::ALL {
            assert_eq!(col.as_str().parse::<Colour>(), Ok(col));
            assert_eq!(col.as_str().to_uppercase().parse::<Colour>(), Ok(col));
        }
        assert_eq!(" Álamo ".parse::<Colour>(), Ok(Colour::Alamo));
        assert!("pink".parse::<Colour>().is_err());
    }

    #[test]
    fn save_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a/config.toml");
        let c = Config {
            colour: Colour::Menta,
            ..Config::default()
        };
        c.save(&path)?;
        assert_eq!(Config::load_or_create(&path)?, c);
        assert!(!path.with_extension("toml.tmp").exists());
        Ok(())
    }

    #[test]
    fn save_keeps_comments_and_untouched_formatting() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# my notes\ncolour = \"coral\" # favourite\n\n# voice tweaks\n[voice]\nend_of_speech_ms = 900 # slow speaker\n",
        )?;
        let mut c = Config::load_or_create(&path)?;
        c.colour = Colour::Menta;
        c.save(&path)?;
        let text = std::fs::read_to_string(&path)?;
        assert!(text.starts_with("# my notes\n"), "{text}");
        assert!(text.contains("colour = \"menta\" # favourite"), "{text}");
        assert!(text.contains("# voice tweaks\n[voice]"), "{text}");
        assert!(
            text.contains("end_of_speech_ms = 900 # slow speaker"),
            "{text}"
        );
        assert_eq!(Config::load_or_create(&path)?, c);
        Ok(())
    }

    #[test]
    fn save_over_legacy_voice_string() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let c = Config::default();
        std::fs::write(&path, "voice = \"piper-es_ES-davefx-medium\"\n")?;
        c.save(&path)?;
        assert_eq!(Config::load_or_create(&path)?, c);
        Ok(())
    }

    #[test]
    fn load_or_create_writes_defaults() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sub/config.toml");
        let c = Config::load_or_create(&path)?;
        assert_eq!(c, Config::default());
        assert!(path.is_file());
        // Second load reads the file back.
        assert_eq!(Config::load_or_create(&path)?, Config::default());
        Ok(())
    }
}
