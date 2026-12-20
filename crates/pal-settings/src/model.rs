//! Pure view-model of the settings window: the editable form, its mapping to and from
//! [`Config`], what needs a daemon restart, worker/model lookups for display, and the memory
//! export parsed for the Memory page. No UI types here, so it is unit-tested.

use std::path::{Path, PathBuf};

use pal_config::{Colour, Config, PandoFolder, Shape, folder_name};
use serde_json::Value;

/// End-of-speech slider range and step (milliseconds); the daemon clamps to 200..=5000 too.
pub const EOS_MIN_MS: u64 = 200;
pub const EOS_MAX_MS: u64 = 3000;
pub const EOS_STEP_MS: u64 = 50;

/// Letters a wake phrase needs (shorter ones are ignored by the daemon).
const MIN_WAKE_LETTERS: usize = 3;

/// Languages offered (STT, TTS normalisation, memory).
pub const LANGUAGES: [(&str, &str); 2] = [("es", "Español"), ("en", "English")];

/// Command a COSMIC custom shortcut should run.
pub const TALK_COMMAND: &str = "pal talk";

/// Display label of a shape.
pub fn shape_label(s: Shape) -> &'static str {
    match s {
        Shape::Classic => "Classic",
        Shape::Cell => "Cell",
        Shape::Wisp => "Will-o'-the-wisp",
        Shape::Bot => "Bot",
        Shape::Waves => "Waves",
        Shape::Constellation => "Constellation",
        Shape::Lumen => "Lumen",
    }
}

/// Display label of a colour.
pub fn colour_label(c: Colour) -> &'static str {
    match c {
        Colour::Alamo => "Álamo",
        Colour::Coral => "Coral",
        Colour::Menta => "Menta",
        Colour::Cielo => "Cielo",
        Colour::Lila => "Lila",
        Colour::Grafito => "Grafito",
    }
}

/// The editable settings. Free-text fields keep what the user typed; [`Form::apply`]
/// validates and normalises them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub colour: Colour,
    pub shape: Shape,
    /// Character size in percent (`MIN_SIZE_PERCENT`..=100).
    pub size: u8,
    pub voice: String,
    /// Voice inside a multi-voice model (Phonon name, Supertonic id); empty = default.
    pub speaker: String,
    pub language: String,
    pub end_of_speech_ms: u64,
    /// How the assistant calls itself.
    pub assistant_name: String,
    pub wake_enabled: bool,
    /// Wake phrases separated by commas.
    pub wake_phrases: String,
    /// 0 = do not wait for a reply.
    pub follow_up_secs: u64,
    /// Folders Pal can run `pando serve` in.
    pub folders: Vec<PandoFolder>,
    /// Path of the active one; `None` = Pal runs no Pando.
    pub folder: Option<PathBuf>,
    /// Empty = discovery.
    pub endpoint: String,
    /// Empty = Pando decides.
    pub model: String,
    pub send_title: bool,
    pub exclude_apps: Vec<String>,
    /// `memory.log_utterances` (false = learning paused).
    pub log_utterances: bool,
    /// `[agent] enabled`.
    pub agent_enabled: bool,
    /// `[agent] click`: a click starts an agent turn.
    pub agent_click: bool,
    /// `[agent] confirm_phrase`.
    pub confirm_phrase: String,
    /// `[agent] challenge`.
    pub challenge: bool,
    /// `[presentation] apps`.
    pub presentation_apps: Vec<String>,
    /// `[speaker] check`.
    pub speaker_check: bool,
    /// `[speaker] min_score` (percent).
    pub speaker_min_score: u8,
}

/// Range of the speaker score slider (percent).
pub const SPEAKER_MIN_SCORE_RANGE: (u8, u8) = (30, 80);

/// Why the form cannot be saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormError {
    #[error("Pando endpoint must start with http:// or https:// (or be empty for discovery)")]
    Endpoint,
    #[error("voice cannot be empty")]
    Voice,
    #[error("the wake phrase is on: write at least one phrase, each with 3 letters or more")]
    WakePhrase,
    #[error("the confirm phrase needs 3 letters or more")]
    ConfirmPhrase,
}

impl Form {
    /// Size from the slider (percent, rounded, clamped).
    pub fn set_size(&mut self, percent: f64) {
        self.size = percent
            .round()
            .clamp(f64::from(pal_config::MIN_SIZE_PERCENT), 100.0) as u8;
    }

    pub fn from_config(c: &Config) -> Self {
        Self {
            colour: c.colour,
            shape: c.shape,
            size: c.size.clamp(pal_config::MIN_SIZE_PERCENT, 100),
            voice: c.voice.voice.clone(),
            speaker: c.voice.speaker.clone(),
            language: c.voice.language.clone(),
            end_of_speech_ms: c.voice.end_of_speech_ms,
            assistant_name: c.assistant_name.clone(),
            wake_enabled: c.voice.wake_enabled,
            wake_phrases: c.voice.wake_phrases.join(", "),
            follow_up_secs: c.voice.follow_up_secs,
            folders: c.pando_serve.folders.clone(),
            folder: c.pando_serve.active.clone(),
            endpoint: c.pando_endpoint.clone().unwrap_or_default(),
            model: c.model.clone().unwrap_or_default(),
            send_title: c.context.send_title,
            exclude_apps: c.context.exclude_apps.clone(),
            log_utterances: c.memory.log_utterances,
            agent_enabled: c.agent.enabled,
            agent_click: c.agent.click,
            confirm_phrase: c.agent.confirm_phrase.clone(),
            challenge: c.agent.challenge,
            presentation_apps: c.presentation.apps.clone(),
            speaker_check: c.speaker.check,
            speaker_min_score: c.speaker.min_score,
        }
    }

    /// `base` with the form applied (fields the form does not show are kept).
    pub fn apply(&self, base: &Config) -> Result<Config, FormError> {
        let endpoint = self.endpoint.trim();
        if !endpoint.is_empty()
            && !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
        {
            return Err(FormError::Endpoint);
        }
        let voice = self.voice.trim();
        if voice.is_empty() {
            return Err(FormError::Voice);
        }
        let phrases: Vec<String> = self
            .wake_phrases
            .split(',')
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        let letters = |p: &String| p.chars().filter(|c| c.is_alphanumeric()).count();
        if self.wake_enabled
            && (phrases.is_empty() || phrases.iter().any(|p| letters(p) < MIN_WAKE_LETTERS))
        {
            return Err(FormError::WakePhrase);
        }
        let confirm = self.confirm_phrase.trim();
        if confirm.chars().filter(|c| c.is_alphanumeric()).count() < MIN_WAKE_LETTERS {
            return Err(FormError::ConfirmPhrase);
        }
        let mut c = base.clone();
        c.agent.enabled = self.agent_enabled;
        c.agent.click = self.agent_click;
        confirm.clone_into(&mut c.agent.confirm_phrase);
        c.agent.challenge = self.challenge;
        c.presentation.apps = normalise_apps(&self.presentation_apps);
        c.speaker.check = self.speaker_check;
        c.speaker.min_score = self
            .speaker_min_score
            .clamp(SPEAKER_MIN_SCORE_RANGE.0, SPEAKER_MIN_SCORE_RANGE.1);
        c.assistant_name = non_empty(self.assistant_name.trim())
            .unwrap_or_else(|| pal_config::DEFAULT_ASSISTANT_NAME.to_owned());
        c.voice.wake_enabled = self.wake_enabled;
        c.voice.wake_phrases = phrases;
        c.voice.follow_up_secs = self.follow_up_secs.min(pal_config::MAX_FOLLOW_UP_SECS);
        c.colour = self.colour;
        c.shape = self.shape;
        c.size = self.size.clamp(pal_config::MIN_SIZE_PERCENT, 100);
        c.voice.voice = voice.to_owned();
        self.speaker.trim().clone_into(&mut c.voice.speaker);
        c.voice.language = self.language.trim().to_owned();
        c.voice.end_of_speech_ms = self.end_of_speech_ms.clamp(EOS_MIN_MS, EOS_MAX_MS);
        c.pando_serve.folders.clone_from(&self.folders);
        c.pando_serve.active.clone_from(&self.folder);
        c.pando_endpoint = non_empty(endpoint);
        c.model = non_empty(self.model.trim());
        c.context.send_title = self.send_title;
        c.context.exclude_apps = normalise_apps(&self.exclude_apps);
        c.memory.log_utterances = self.log_utterances;
        Ok(c)
    }

    /// Takes over the colour and the active folder of `disk` unless they were edited here:
    /// the tray and the CLI change both while the window is open, and saving another setting
    /// must not undo that.
    pub fn keep_outside_changes(&mut self, saved: &Config, disk: &Config) {
        if self.colour == saved.colour {
            self.colour = disk.colour;
        }
        if self.folder == saved.pando_serve.active {
            self.folder.clone_from(&disk.pando_serve.active);
        }
    }

    /// Adds a folder to choose from. `~/` is expanded; an empty `name` takes the folder's
    /// own, numbered when it is already used.
    pub fn add_folder(&mut self, name: &str, path: &str) -> Result<(), String> {
        if path.trim().is_empty() {
            return Err("type or browse for a folder".to_owned());
        }
        let path = expand_home(path);
        if !path.is_absolute() {
            return Err(format!("{}: the path must be absolute", path.display()));
        }
        // Drops `..`, links and trailing slashes, so the same folder is not listed twice.
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !path.is_dir() {
            return Err(format!("{} is not a folder", path.display()));
        }
        if let Some(f) = self.folders.iter().find(|f| f.path == path) {
            return Err(format!(
                "{} is already listed as {}",
                path.display(),
                f.name
            ));
        }
        let taken = |n: &str| {
            self.folders
                .iter()
                .any(|f| f.name.to_lowercase() == n.to_lowercase())
        };
        let name = match name.trim() {
            "" => {
                let base = folder_name(&path);
                std::iter::once(base.clone())
                    .chain((2..).map(|i| format!("{base} {i}")))
                    .find(|n| !taken(n))
                    .unwrap_or(base)
            }
            n if taken(n) => return Err(format!("the name {n:?} is already used")),
            n => n.to_owned(),
        };
        self.folders.push(PandoFolder { name, path });
        Ok(())
    }

    /// Removes a folder from the list (nothing on disk); the active one is deselected.
    pub fn remove_folder(&mut self, index: usize) {
        if index < self.folders.len() {
            let f = self.folders.remove(index);
            if self.folder.as_ref() == Some(&f.path) {
                self.folder = None;
            }
        }
    }

    /// Adds an app id to the exclusion list (trimmed, no duplicates). False if nothing added.
    pub fn add_excluded(&mut self, app_id: &str) -> bool {
        let id = app_id.trim();
        if id.is_empty() || self.exclude_apps.iter().any(|a| a == id) {
            return false;
        }
        self.exclude_apps.push(id.to_owned());
        true
    }

    /// Adds an app to `[presentation] apps`; `false` when empty or already there.
    pub fn add_presentation_app(&mut self, app: &str) -> bool {
        let id = app.trim();
        if id.is_empty() || self.presentation_apps.iter().any(|a| a == id) {
            return false;
        }
        self.presentation_apps.push(id.to_owned());
        true
    }

    pub fn remove_presentation_app(&mut self, index: usize) {
        if index < self.presentation_apps.len() {
            self.presentation_apps.remove(index);
        }
    }

    pub fn remove_excluded(&mut self, index: usize) {
        if index < self.exclude_apps.len() {
            self.exclude_apps.remove(index);
        }
    }

    /// Slider value snapped to the step and range.
    pub fn set_end_of_speech(&mut self, ms: f64) {
        let snapped = (ms / EOS_STEP_MS as f64).round() as u64 * EOS_STEP_MS;
        self.end_of_speech_ms = snapped.clamp(EOS_MIN_MS, EOS_MAX_MS);
    }
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

fn normalise_apps(apps: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in apps.iter().map(|a| a.trim()).filter(|a| !a.is_empty()) {
        if !out.iter().any(|o| o == a) {
            out.push(a.to_owned());
        }
    }
    out
}

/// Sections of `new` that the daemon only picks up after a restart (mirrors `pal`'s
/// `reload_config`: colour, size, how Pal listens, context, pause learning and everything about Pando are live).
pub fn restart_needed(saved: &Config, new: &Config) -> Vec<&'static str> {
    let mut out = Vec::new();
    if saved.voice.needs_restart(&new.voice) {
        out.push("voice");
    }
    if saved.memory.enabled != new.memory.enabled {
        out.push("memory on/off");
    }
    if saved.decision != new.decision {
        out.push("decision");
    }
    if saved.speaker.model != new.speaker.model {
        out.push("speaker model");
    }
    out
}

// --- lookups shown read-only ----------------------------------------------------------------

/// Environment overrides of the worker binaries (same as `pal`).
pub const STT_ENV: &str = "PANDO_PAL_STT_WORKER";
pub const TTS_ENV: &str = "PANDO_PAL_TTS_WORKER";

/// Where a worker was found, for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerInfo {
    Found { path: PathBuf, how: &'static str },
    Missing(String),
}

impl WorkerInfo {
    pub fn label(&self) -> String {
        match self {
            WorkerInfo::Found { path, how } => format!("found at {} ({how})", path.display()),
            WorkerInfo::Missing(why) => why.clone(),
        }
    }
}

/// Same order as the daemon: config → `$env` → next to the executable → `PATH`.
pub fn locate_worker(
    configured: Option<&Path>,
    name: &str,
    env_value: Option<PathBuf>,
    exe_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> WorkerInfo {
    if let Some(p) = configured {
        return if p.is_file() {
            WorkerInfo::Found {
                path: p.to_path_buf(),
                how: "config",
            }
        } else {
            WorkerInfo::Missing(format!("configured path {} not found", p.display()))
        };
    }
    if let Some(p) = env_value.filter(|p| p.is_file()) {
        return WorkerInfo::Found {
            path: p,
            how: "environment",
        };
    }
    if let Some(p) = exe_dir.map(|d| d.join(name)).filter(|p| p.is_file()) {
        return WorkerInfo::Found {
            path: p,
            how: "next to pal",
        };
    }
    if let Some(p) = path_var
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
    {
        return WorkerInfo::Found {
            path: p,
            how: "PATH",
        };
    }
    WorkerInfo::Missing(format!(
        "{name} not found (config, environment, next to pal, PATH): install pando-assistant (>= 0.1.0)"
    ))
}

/// [`locate_worker`] with the real environment.
pub fn locate_worker_env(configured: Option<&Path>, name: &str, env: &str) -> WorkerInfo {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    locate_worker(
        configured,
        name,
        std::env::var_os(env).map(PathBuf::from),
        exe_dir.as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// Models dir, same rule as the daemon: config → `~/.local/share/pando-pal/models` →
/// pando-assistant's models dir when ours does not exist.
pub fn models_dir(configured: Option<&Path>) -> PathBuf {
    if let Some(p) = configured {
        return p.to_path_buf();
    }
    let ours = directories::ProjectDirs::from("", "", "pando-pal")
        .map(|d| d.data_dir().join("models"))
        .unwrap_or_else(|| PathBuf::from("models"));
    if ours.is_dir() {
        return ours;
    }
    let assistant = [
        directories::ProjectDirs::from("", "", "pando-assistant")
            .map(|d| d.data_dir().join("models")),
        directories::BaseDirs::new()
            .map(|b| b.home_dir().join(".local/share/pando-assistant/models")),
    ];
    assistant
        .into_iter()
        .flatten()
        .find(|p| p.is_dir())
        .unwrap_or(ours)
}

/// Pal's own voices: `~/.local/share/pando-pal/voices/` (Phonon, Supertonic, extra voices).
pub fn own_voices_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "pando-pal").map(|d| d.data_dir().join("voices"))
}

fn sub_dirs(dir: &Path) -> impl Iterator<Item = String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
}

/// TTS voices: every sub-directory of `own` (Pal's voices dir) and the `piper-*` / `kokoro*`
/// ones of the models dir `dir`, sorted, without repeats. `current` is always included (it may
/// be configured but not downloaded yet).
pub fn list_voices(dir: &Path, own: Option<&Path>, current: &str) -> Vec<String> {
    let mut out: Vec<String> = sub_dirs(dir)
        .filter(|n| n.starts_with("piper-") || n.starts_with("kokoro"))
        .chain(own.into_iter().flat_map(sub_dirs))
        .collect();
    if !current.is_empty() {
        out.push(current.to_owned());
    }
    out.sort();
    out.dedup();
    out
}

/// The voices inside a multi-voice model (`[voice] speaker`): Phonon names (from
/// `voices/*.safetensors`, plus `default`) or Supertonic ids `0`..`9`. Empty for one-voice
/// models (Piper) and for Kokoro, whose speaker stays as configured.
pub fn voice_speakers(voice: &str, models: &Path, own: Option<&Path>) -> Vec<String> {
    let Some(dir) = own
        .map(|o| o.join(voice))
        .into_iter()
        .chain([models.join(voice)])
        .find(|d| d.is_dir())
    else {
        return Vec::new();
    };
    if dir.join("default-voice.safetensors").is_file() {
        let mut names: Vec<String> = std::fs::read_dir(dir.join("voices"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_suffix(".safetensors").map(str::to_owned))
            .collect();
        names.sort();
        names.insert(0, "default".to_owned());
        return names;
    }
    if dir.join("tts.json").is_file() && dir.join("voice.bin").is_file() {
        return (0..10).map(|i| i.to_string()).collect();
    }
    Vec::new()
}

/// `~/x` → `$HOME/x`; anything else unchanged.
pub fn expand_home(path: &str) -> PathBuf {
    let path = path.trim();
    match (path.strip_prefix("~/"), directories::BaseDirs::new()) {
        (Some(rest), Some(b)) => b.home_dir().join(rest),
        _ => PathBuf::from(path),
    }
}

/// Default export file.
pub const DEFAULT_EXPORT: &str = "~/pando-pal-memory.json";

// --- memory page ----------------------------------------------------------------------------

/// One fact row (aliases are facts of kind `alias`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactRow {
    pub id: i64,
    pub kind: String,
    pub key: String,
    pub value: String,
    pub source: String,
}

impl FactRow {
    pub fn label(&self) -> String {
        if self.key.is_empty() || self.key == self.value {
            self.value.clone()
        } else {
            format!("{} = {}", self.key, self.value)
        }
    }
}

/// One shortcut row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRow {
    pub id: i64,
    pub phrase: String,
    pub action: String,
    pub uses: u64,
    pub enabled: bool,
}

/// What the Memory page shows, parsed from `pal memory export` JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemoryView {
    pub facts: Vec<FactRow>,
    pub aliases: Vec<FactRow>,
    pub shortcuts: Vec<ShortcutRow>,
}

impl MemoryView {
    /// Parses the export (`{"format","version","facts":[..],"shortcuts":[..]}`). Unknown
    /// fields are ignored so a newer daemon still works.
    pub fn from_export(json: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| format!("bad export: {e}"))?;
        let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let mut view = Self::default();
        for f in v
            .get("facts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let row = FactRow {
                id: f.get("id").and_then(Value::as_i64).unwrap_or(0),
                kind: s(f, "kind"),
                key: s(f, "key"),
                value: s(f, "value"),
                source: s(f, "source"),
            };
            if row.kind == "alias" {
                view.aliases.push(row);
            } else {
                view.facts.push(row);
            }
        }
        for sc in v
            .get("shortcuts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            view.shortcuts.push(ShortcutRow {
                id: sc.get("id").and_then(Value::as_i64).unwrap_or(0),
                phrase: s(sc, "phrase"),
                action: sc.get("action").map(action_label).unwrap_or_default(),
                uses: sc.get("uses").and_then(Value::as_u64).unwrap_or(0),
                enabled: sc.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            });
        }
        Ok(view)
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty() && self.aliases.is_empty() && self.shortcuts.is_empty()
    }
}

/// Label of a shortcut action as serialised by pal-memory (`{"kind":"launch_app","args":
/// "firefox"}` → `launch_app: firefox`).
fn action_label(v: &Value) -> String {
    let kind = v.get("kind").and_then(Value::as_str);
    match (kind, v.get("args")) {
        (Some(k), Some(Value::String(a))) => format!("{k}: {a}"),
        (Some(k), Some(a)) => format!("{k}: {a}"),
        (Some(k), None) => k.to_owned(),
        _ => v.to_string(),
    }
}

/// `forget` key for one fact (`#<id>`).
/// Most search results shown at once.
pub const MAX_MODEL_RESULTS: usize = 40;

/// Pando models offered on the Pando page. Without a search: the fast voice models Pando has,
/// plus `current`. With one: every match, up to [`MAX_MODEL_RESULTS`].
pub fn visible_models<'a>(
    models: &'a [pal_ipc::ModelChoice],
    query: &str,
    current: &str,
) -> Vec<&'a pal_ipc::ModelChoice> {
    if !query.trim().is_empty() {
        return models
            .iter()
            .filter(|m| m.matches(query))
            .take(MAX_MODEL_RESULTS)
            .collect();
    }
    let current = current.trim();
    let fast = pal_config::FAST_VOICE_MODELS;
    fast.iter()
        .copied()
        .chain((!fast.contains(&current)).then_some(current))
        .filter_map(|id| models.iter().find(|m| m.id == id))
        .collect()
}

/// Radio label of a Pando model: name, then the id when it adds something.
pub fn model_label(m: &pal_ipc::ModelChoice) -> String {
    if m.name.is_empty() || m.name == m.id {
        m.id.clone()
    } else {
        format!("{} — {}", m.name, m.id)
    }
}

pub fn forget_key(id: i64) -> String {
    format!("#{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_and_presentation_roundtrip() -> Result<(), FormError> {
        let base = Config::default();
        let mut f = Form::from_config(&base);
        assert!(!f.agent_enabled && f.agent_click);
        f.agent_enabled = true;
        f.confirm_phrase = "  adelante pips ".into();
        assert!(f.add_presentation_app("org.gnome.Papers"));
        assert!(!f.add_presentation_app("org.gnome.Papers"));
        let c = f.apply(&base)?;
        assert!(c.agent.enabled);
        assert_eq!(c.agent.confirm_phrase, "adelante pips");
        assert!(c.presentation.apps.contains(&"org.gnome.Papers".to_owned()));
        assert!(restart_needed(&base, &c).is_empty(), "applies live");
        f.speaker_check = true;
        f.speaker_min_score = 95;
        let c = f.apply(&base)?;
        assert!(c.speaker.check);
        assert_eq!(c.speaker.min_score, SPEAKER_MIN_SCORE_RANGE.1, "clamped");
        assert!(
            restart_needed(&base, &c).is_empty(),
            "speaker check applies live"
        );
        f.confirm_phrase = "si".into();
        assert_eq!(f.apply(&base), Err(FormError::ConfirmPhrase));
        Ok(())
    }

    fn choice(id: &str, name: &str) -> pal_ipc::ModelChoice {
        pal_ipc::ModelChoice {
            id: id.to_owned(),
            name: name.to_owned(),
            provider: "copilot".to_owned(),
        }
    }

    #[test]
    fn visible_models_suggest_fast_then_search() {
        let list = [
            choice("copilot.mai-code-2", "MAI Code 2"),
            choice("copilot.big", "Big"),
            choice("copilot.gpt-6-luna", "GPT-6 Luna"),
        ];
        let ids = |query: &str, current: &str| -> Vec<String> {
            visible_models(&list, query, current)
                .iter()
                .map(|m| m.id.clone())
                .collect()
        };
        let fast = ["copilot.gpt-6-luna", "copilot.mai-code-2"];
        assert_eq!(ids("", ""), fast);
        assert_eq!(ids("", "copilot.gpt-6-luna"), fast);
        assert_eq!(
            ids(" ", "copilot.big").last().map(String::as_str),
            Some("copilot.big")
        );
        assert_eq!(ids("LUNA gpt", "copilot.big"), ["copilot.gpt-6-luna"]);
        assert!(ids("nope", "").is_empty());
        assert_eq!(model_label(&list[2]), "GPT-6 Luna — copilot.gpt-6-luna");
    }

    #[test]
    fn form_roundtrip_keeps_config() -> Result<(), FormError> {
        let c = Config::default();
        let f = Form::from_config(&c);
        assert_eq!(f.endpoint, "");
        assert_eq!(f.model, pal_config::SUGGESTED_VOICE_MODEL);
        assert_eq!(f.apply(&c)?, c);
        Ok(())
    }

    #[test]
    fn form_maps_every_field() -> Result<(), FormError> {
        let base = Config::default();
        let mut f = Form::from_config(&base);
        f.colour = Colour::Lila;
        f.size = 35;
        f.shape = Shape::Lumen;
        f.voice = " piper-es_MX-ald-medium ".to_owned();
        f.language = "en".to_owned();
        f.set_end_of_speech(812.0);
        f.endpoint = " http://127.0.0.1:8765 ".to_owned();
        f.model = "claude-haiku".to_owned();
        f.send_title = false;
        assert!(f.add_excluded(" org.keepassxc.KeePassXC "));
        assert!(!f.add_excluded("org.keepassxc.KeePassXC"));
        assert!(!f.add_excluded("  "));
        f.log_utterances = false;
        let c = f.apply(&base)?;
        assert_eq!(c.colour, Colour::Lila);
        assert_eq!(c.size, 35);
        assert_eq!(c.shape, Shape::Lumen);
        assert_eq!(c.voice.voice, "piper-es_MX-ald-medium");
        assert_eq!(c.voice.language, "en");
        assert_eq!(c.voice.end_of_speech_ms, 800);
        assert_eq!(c.pando_endpoint.as_deref(), Some("http://127.0.0.1:8765"));
        assert_eq!(c.model.as_deref(), Some("claude-haiku"));
        assert!(!c.context.send_title);
        assert_eq!(c.context.exclude_apps, vec!["org.keepassxc.KeePassXC"]);
        assert!(!c.memory.log_utterances);
        // Untouched fields survive.
        assert_eq!(c.voice.stt_worker, base.voice.stt_worker);
        assert_eq!(c.hotkey_help, base.hotkey_help);
        assert!(c.memory.enabled);
        // Back to defaults: empty endpoint/model mean discovery / Pando decides.
        f.endpoint = "  ".to_owned();
        f.model = String::new();
        f.remove_excluded(0);
        f.remove_excluded(5);
        let c = f.apply(&base)?;
        assert_eq!(c.pando_endpoint, None);
        assert_eq!(c.model, None);
        assert!(c.context.exclude_apps.is_empty());
        Ok(())
    }

    #[test]
    fn wake_phrase_and_follow_up() -> Result<(), FormError> {
        let base = Config::default();
        let mut f = Form::from_config(&base);
        assert_eq!(f.wake_phrases, "Hola Pando, Hola Pips");
        f.wake_enabled = true;
        f.wake_phrases = " Hola Pips ,, Oye Pips".to_owned();
        f.follow_up_secs = 999;
        f.assistant_name = "  ".to_owned();
        let c = f.apply(&base)?;
        assert_eq!(c.voice.wake_phrases, ["Hola Pips", "Oye Pips"]);
        assert_eq!(c.voice.follow_up_secs, pal_config::MAX_FOLLOW_UP_SECS);
        assert_eq!(c.assistant_name, pal_config::DEFAULT_ASSISTANT_NAME);
        assert!(restart_needed(&base, &c).is_empty(), "applies live");
        for bad in ["", " , ", "Hola Pips, a"] {
            f.wake_phrases = bad.to_owned();
            f.wake_enabled = true;
            assert_eq!(f.apply(&base), Err(FormError::WakePhrase), "{bad:?}");
            f.wake_enabled = false;
            assert!(f.apply(&base).is_ok());
        }
        Ok(())
    }

    #[test]
    fn folders_add_select_remove() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let (a, b) = (d.path().join("a/app"), d.path().join("b/app"));
        std::fs::create_dir_all(&a)?;
        std::fs::create_dir_all(&b)?;
        std::fs::write(d.path().join("file"), "")?;
        let base = Config::default();
        let mut f = Form::from_config(&base);
        f.add_folder("", &format!("{}/", a.display()))?;
        assert!(f.add_folder("other", &a.to_string_lossy()).is_err());
        assert!(f.add_folder("APP", &b.to_string_lossy()).is_err());
        f.add_folder(" ", &b.to_string_lossy())?;
        let bad = [String::new(), "rel".to_owned()]
            .into_iter()
            .chain(["file", "missing"].map(|n| d.path().join(n).display().to_string()));
        for p in bad {
            assert!(f.add_folder("x", &p).is_err(), "{p:?}");
        }
        let names: Vec<&str> = f.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["app", "app 2"]);
        f.folder = Some(f.folders[1].path.clone());
        let c = f.apply(&base)?;
        assert_eq!(c.pando_serve.active_name().as_deref(), Some("app 2"));
        assert_eq!(Form::from_config(&c), f);
        f.remove_folder(0);
        assert!(f.folder.is_some());
        f.remove_folder(0);
        assert_eq!((f.folder.clone(), f.folders.len()), (None, 0));
        Ok(())
    }

    #[test]
    fn outside_changes_survive_a_save() {
        let saved = Config::default();
        let mut disk = saved.clone();
        disk.colour = Colour::Coral;
        disk.pando_serve.active = Some(PathBuf::from("/srv/tray"));
        let mut f = Form::from_config(&saved);
        f.colour = Colour::Lila;
        f.keep_outside_changes(&saved, &disk);
        assert_eq!(f.colour, Colour::Lila);
        assert_eq!(f.folder, disk.pando_serve.active);
    }

    #[test]
    fn form_validation() {
        let base = Config::default();
        let mut f = Form::from_config(&base);
        f.endpoint = "localhost:8765".to_owned();
        assert_eq!(f.apply(&base), Err(FormError::Endpoint));
        f.endpoint = "https://x".to_owned();
        f.voice = " ".to_owned();
        assert_eq!(f.apply(&base), Err(FormError::Voice));
    }

    #[test]
    fn end_of_speech_snaps_and_clamps() {
        let mut f = Form::from_config(&Config::default());
        f.set_end_of_speech(0.0);
        assert_eq!(f.end_of_speech_ms, EOS_MIN_MS);
        f.set_end_of_speech(99_999.0);
        assert_eq!(f.end_of_speech_ms, EOS_MAX_MS);
        f.set_end_of_speech(624.0);
        assert_eq!(f.end_of_speech_ms, 600);
    }

    #[test]
    fn restart_rules() {
        let a = Config::default();
        let mut b = a.clone();
        b.colour = Colour::Coral;
        b.context.send_title = false;
        b.memory.log_utterances = false;
        b.model = Some("m".to_owned());
        b.pando_endpoint = Some("http://127.0.0.1:9".to_owned());
        b.pando_serve.active = Some(PathBuf::from("/srv/work"));
        assert!(restart_needed(&a, &b).is_empty());
        b.voice.language = "en".to_owned();
        assert_eq!(restart_needed(&a, &b), vec!["voice"]);
    }

    #[test]
    fn worker_lookup_order() -> Result<(), Box<dyn std::error::Error>> {
        let exe = tempfile::tempdir()?;
        let path = tempfile::tempdir()?;
        let path_var = std::env::join_paths([path.path()])?;
        let lookup = |configured: Option<&Path>, env: Option<PathBuf>| {
            locate_worker(
                configured,
                "pando-stt",
                env,
                Some(exe.path()),
                Some(path_var.as_os_str()),
            )
        };
        assert!(matches!(lookup(None, None), WorkerInfo::Missing(_)));
        std::fs::write(path.path().join("pando-stt"), "")?;
        assert!(matches!(
            lookup(None, None),
            WorkerInfo::Found { how: "PATH", .. }
        ));
        std::fs::write(exe.path().join("pando-stt"), "")?;
        assert!(matches!(
            lookup(None, None),
            WorkerInfo::Found {
                how: "next to pal",
                ..
            }
        ));
        let env_bin = path.path().join("pando-stt");
        assert!(matches!(
            lookup(None, Some(env_bin.clone())),
            WorkerInfo::Found {
                how: "environment",
                ..
            }
        ));
        let missing = exe.path().join("nope");
        let info = lookup(Some(&missing), Some(env_bin));
        assert!(info.label().contains("not found"));
        Ok(())
    }

    #[test]
    fn voices_from_models_dir() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        for n in [
            "piper-es_MX-ald-medium",
            "piper-es_ES-davefx-medium",
            "kokoro-v1",
            "silero-vad-v5",
        ] {
            std::fs::create_dir(d.path().join(n))?;
        }
        std::fs::write(d.path().join("piper-file"), "")?;
        assert_eq!(
            list_voices(d.path(), None, "piper-es_ES-davefx-medium"),
            vec![
                "kokoro-v1",
                "piper-es_ES-davefx-medium",
                "piper-es_MX-ald-medium"
            ]
        );
        assert!(list_voices(d.path(), None, "piper-x").contains(&"piper-x".to_owned()));
        assert_eq!(
            list_voices(&d.path().join("missing"), None, ""),
            Vec::<String>::new()
        );
        Ok(())
    }

    #[test]
    fn own_voices_and_their_speakers() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let (models, own) = (d.path().join("models"), d.path().join("voices"));
        std::fs::create_dir_all(models.join("piper-a"))?;
        let phonon = own.join("phonon-40m-es");
        std::fs::create_dir_all(phonon.join("voices"))?;
        std::fs::write(phonon.join("default-voice.safetensors"), "")?;
        for v in ["Iker", "Alba"] {
            std::fs::write(phonon.join("voices").join(format!("{v}.safetensors")), "")?;
        }
        let st = own.join("supertonic-3");
        std::fs::create_dir_all(&st)?;
        std::fs::write(st.join("tts.json"), "{}")?;
        std::fs::write(st.join("voice.bin"), "")?;
        assert_eq!(
            list_voices(&models, Some(&own), "piper-a"),
            vec!["phonon-40m-es", "piper-a", "supertonic-3"]
        );
        assert_eq!(
            voice_speakers("phonon-40m-es", &models, Some(&own)),
            vec!["default", "Alba", "Iker"]
        );
        assert_eq!(
            voice_speakers("supertonic-3", &models, Some(&own)).len(),
            10
        );
        assert!(voice_speakers("piper-a", &models, Some(&own)).is_empty());
        Ok(())
    }

    #[test]
    fn memory_export_parses() -> Result<(), String> {
        let json = r#"{"format":"pando-pal-memory","version":1,
            "facts":[
              {"id":1,"kind":"fact","key":"proyecto principal","value":"mi proyecto principal es Pando","source":"explicit","confidence":1.0,"uses":0,"created":0},
              {"id":2,"kind":"alias","key":"el cuaderno","value":"obsidian","source":"explicit","confidence":1.0,"created":0,"extra":true}
            ],
            "shortcuts":[
              {"id":5,"phrase":"estado","trigger":"estado","action":{"kind":"canned_prompt","args":"estado de los agentes"},"uses":3,"enabled":false,"created":0}
            ]}"#;
        let v = MemoryView::from_export(json)?;
        assert_eq!(v.facts.len(), 1);
        assert_eq!(v.facts[0].id, 1);
        assert_eq!(
            v.facts[0].label(),
            "proyecto principal = mi proyecto principal es Pando"
        );
        assert_eq!(v.aliases.len(), 1);
        assert_eq!(v.aliases[0].label(), "el cuaderno = obsidian");
        assert_eq!(v.shortcuts.len(), 1);
        assert_eq!(
            v.shortcuts[0].action,
            "canned_prompt: estado de los agentes"
        );
        assert!(!v.shortcuts[0].enabled);
        assert_eq!(v.shortcuts[0].uses, 3);
        assert!(MemoryView::from_export("{}")?.is_empty());
        assert!(MemoryView::from_export("nope").is_err());
        assert_eq!(forget_key(7), "#7");
        Ok(())
    }

    #[test]
    fn home_expansion() {
        let p = expand_home("~/a/b.json");
        assert!(p.ends_with("a/b.json"));
        assert!(!p.starts_with("~"));
        assert_eq!(expand_home("/tmp/x.json"), PathBuf::from("/tmp/x.json"));
    }
}
