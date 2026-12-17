//! Wiring of the M2 services from `config.toml`: voice worker / models lookup, the Pando
//! conversation config, the fast memory, and the [`Ports`] used by the conversation controller
//! (app launching without a shell, local time).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pal_config::Config;
use pal_memory::{DesktopEntry, Memory, MemoryOptions};

use crate::conversation::Ports;

/// Environment overrides of the worker binaries.
pub const STT_ENV: &str = "PANDO_PAL_STT_WORKER";
pub const TTS_ENV: &str = "PANDO_PAL_TTS_WORKER";
/// What to do when a voice worker is missing. Pal does not ship them (GPL-3 / closed
/// components stay in pando-assistant; docs/adr/0002-packaging.md).
pub const WORKERS_HINT: &str = "install pando-assistant (>= 0.1.0)";

/// `~/.local/share/pando-pal` (honours `$XDG_DATA_HOME`).
pub fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "pando-pal").map(|d| d.data_dir().to_path_buf())
}

/// pando-assistant's models directory (development fallback, read-only): its XDG data dir,
/// else `~/.local/share/pando-assistant/models` (so an isolated `$XDG_DATA_HOME` still finds
/// the models already downloaded).
fn assistant_models_dir() -> Option<PathBuf> {
    let xdg = directories::ProjectDirs::from("", "", "pando-assistant")
        .map(|d| d.data_dir().join("models"));
    let home = directories::BaseDirs::new()
        .map(|b| b.home_dir().join(".local/share/pando-assistant/models"));
    match (xdg, home) {
        (Some(x), _) if x.is_dir() => Some(x),
        (_, Some(h)) if h.is_dir() => Some(h),
        (x, _) => x,
    }
}

/// Worker lookup: config path → `$env` → next to `pal` → `PATH`.
pub fn worker_path(configured: Option<&Path>, name: &str, env: &str) -> Result<PathBuf, String> {
    if let Some(p) = configured {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!("{name}: configured path {} not found", p.display()))
        };
    }
    pal_voice::locate_worker(name, env).ok_or_else(|| {
        format!("{name} not found (config, ${env}, next to pal, PATH): {WORKERS_HINT}")
    })
}

/// Models dir: config → ours (`~/.local/share/pando-pal/models`) → pando-assistant's when
/// ours does not exist (read-only; models are passed by path, nothing is written there).
pub fn models_dir(configured: Option<&Path>) -> PathBuf {
    pick_models_dir(
        configured,
        data_dir().map(|d| d.join("models")),
        assistant_models_dir(),
    )
}

fn pick_models_dir(
    configured: Option<&Path>,
    ours: Option<PathBuf>,
    fallback: Option<PathBuf>,
) -> PathBuf {
    if let Some(p) = configured {
        return p.to_path_buf();
    }
    let ours = ours.unwrap_or_else(|| PathBuf::from("models"));
    if ours.is_dir() {
        return ours;
    }
    match fallback {
        Some(f) if f.is_dir() => f,
        _ => ours,
    }
}

/// Voice engine config from `[voice]`.
pub fn voice_config(cfg: &Config) -> Result<pal_voice::VoiceConfig, String> {
    let v = &cfg.voice;
    let stt = worker_path(v.stt_worker.as_deref(), "pando-stt", STT_ENV)?;
    let tts = worker_path(v.tts_worker.as_deref(), "pando-tts", TTS_ENV)?;
    let mut vc = pal_voice::VoiceConfig::new(stt, tts, models_dir(v.models_dir.as_deref()));
    vc.voice.clone_from(&v.voice);
    vc.speaker = v.speaker.trim().to_owned();
    if let Some(dir) = phonon_dir(&v.voice, &vc.models_dir) {
        let program = phonon_server(v.phonon_server.as_deref())?;
        let mut args: Vec<String> = vec![
            "--model".into(),
            dir.display().to_string(),
            "--lang".into(),
            v.language.clone(),
            // Only the checkpoint's own voices: no catalog download at start.
            "--voice-catalog".into(),
            String::new(),
        ];
        if dir.join("model.q8.gguf").is_file() {
            args.extend(["--quant".into(), "q8_0".into()]);
        }
        // An absolute path wins in `tts_model_dir` (`Path::join`).
        vc.voice = dir.display().to_string();
        vc.speech_server = Some(pal_voice::SpeechServer { program, args });
    } else if let Some(dir) = own_voice_dir(&v.voice) {
        vc.voice = dir.display().to_string();
    }
    vc.language.clone_from(&v.language);
    vc.speaker_model = crate::speaker::model_path(cfg);
    let profile =
        crate::speaker::profile_path().and_then(|p| crate::speaker::load(&p).ok().flatten());
    vc.tuning = voice_tuning(cfg, false, profile.as_ref());
    Ok(vc)
}

/// Environment override of Phonon's speech server.
pub const PHONON_ENV: &str = "PANDO_PAL_PHONON_SERVER";

/// The checkpoint folder of `voice` when it is a Phonon voice: `~/.local/share/pando-pal/voices/`
/// first, then the models dir. A Phonon checkpoint holds `default-voice.safetensors` and
/// `tokenizer.json`.
pub fn phonon_dir(voice: &str, models_dir: &Path) -> Option<PathBuf> {
    let is_phonon = |d: &Path| {
        d.join("default-voice.safetensors").is_file() && d.join("tokenizer.json").is_file()
    };
    data_dir()
        .map(|d| d.join("voices").join(voice))
        .into_iter()
        .chain([models_dir.join(voice)])
        .find(|d| is_phonon(d))
}

/// A `pando-tts` voice installed by hand in `~/.local/share/pando-pal/voices/` (Supertonic,
/// extra Piper voices); it wins over the models dir.
pub fn own_voice_dir(voice: &str) -> Option<PathBuf> {
    let name = voice.trim();
    if name.is_empty() || Path::new(name).is_absolute() {
        return None;
    }
    data_dir()
        .map(|d| d.join("voices").join(name))
        .filter(|d| d.is_dir())
}

/// `ptts-openai-server`: config, `$PANDO_PAL_PHONON_SERVER`, next to `pal`, `PATH`, then
/// `~/.local/share/pando-pal/bin/`.
pub fn phonon_server(configured: Option<&Path>) -> Result<PathBuf, String> {
    const NAME: &str = "ptts-openai-server";
    if let Some(p) = configured {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!("{NAME}: configured path {} not found", p.display()))
        };
    }
    pal_voice::locate_worker(NAME, PHONON_ENV)
        .or_else(|| {
            data_dir()
                .map(|d| d.join("bin").join(NAME))
                .filter(|p| p.is_file())
        })
        .ok_or_else(|| {
            format!(
                "{NAME} not found (config phonon_server, ${PHONON_ENV}, next to pal, PATH, \
                 ~/.local/share/pando-pal/bin): needed by the Phonon voice"
            )
        })
}

/// The part of the voice configuration that applies live.
/// `presentation`: also listen for the presentation command phrases. `profile`: the voice
/// profile for `[speaker] check`.
pub fn voice_tuning(
    cfg: &Config,
    presentation: bool,
    profile: Option<&crate::speaker::Profile>,
) -> pal_voice::Tuning {
    let mut keywords = vec!["Pando".to_owned()];
    let name = cfg.assistant_name.trim();
    if !name.is_empty() && name != "Pando" {
        keywords.push(name.to_owned());
    }
    pal_voice::Tuning {
        keywords,
        end_of_speech: Duration::from_millis(cfg.voice.end_of_speech_ms.clamp(200, 5000)),
        wake_phrases: cfg.voice.active_wake_phrases(),
        commands: if presentation {
            crate::presentation::phrases()
        } else {
            Vec::new()
        },
        speaker: crate::speaker::gate(cfg, profile),
    }
}

/// How long to listen for a reply after an answer (zero = never).
pub fn follow_up(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.voice.follow_up_secs.min(pal_config::MAX_FOLLOW_UP_SECS))
}

/// Pando conversation config. `served` = base URL of the `pando serve` Pal runs, which wins
/// over `pando_endpoint`.
pub fn pando_config(cfg: &Config, served: Option<String>) -> pal_pando::PandoConfig {
    let mut pc = pal_pando::PandoConfig::new(session_file(cfg));
    if served.is_some() {
        pc.ca_path = crate::pando_serve::ca_path();
    }
    pc.endpoint = served.or_else(|| cfg.pando_endpoint.clone());
    pc.model.clone_from(&cfg.model);
    pc.profile = Some(cfg.pando_profile.trim().to_owned()).filter(|p| !p.is_empty());
    pc
}

/// Where the Pando session id is kept: one file per folder Pal runs Pando in, because
/// sessions live in each folder's own database, and a shared one for a Pando Pal only finds.
pub fn session_file(cfg: &Config) -> PathBuf {
    let data = data_dir().unwrap_or_else(|| PathBuf::from("."));
    match &cfg.pando_serve.active {
        Some(dir) => data.join("pando-sessions").join(folder_key(dir)),
        None => data.join("pando-session"),
    }
}

/// A stable file name for a folder: its last component plus an FNV-1a hash of the path (the
/// standard hasher may change between Rust releases).
fn folder_key(dir: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let hash = dir
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
    let name: String = pal_config::folder_name(dir)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(40)
        .collect();
    format!("{name}-{hash:016x}")
}

/// Opens `memory.db` in the data dir. `Err("off")` when disabled in the config.
pub fn open_memory(cfg: &Config) -> Result<Memory, String> {
    if !cfg.memory.enabled {
        return Err("off".to_owned());
    }
    let dir = data_dir().ok_or("error: no data directory ($HOME unset?)")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("error: {}: {e}", dir.display()))?;
    let opts = MemoryOptions {
        lang: speech::Lang::from_code(&cfg.voice.language),
        log_utterances: cfg.memory.log_utterances,
        ..MemoryOptions::default()
    };
    Memory::open_with(dir.join("memory.db"), opts).map_err(|e| format!("error: {e}"))
}

/// The argv candidates to launch `entry`, in order: `gtk-launch <id>`, then
/// `gio launch <path>`. Never a shell (Q8).
pub fn launch_commands(entry: &DesktopEntry) -> Vec<(String, Vec<OsString>)> {
    vec![
        ("gtk-launch".to_owned(), vec![OsString::from(&entry.id)]),
        (
            "gio".to_owned(),
            vec![
                OsString::from("launch"),
                entry.path.clone().into_os_string(),
            ],
        ),
    ]
}

/// Real ports: desktop entries + `gtk-launch`, libc local time.
#[derive(Debug, Default)]
pub struct SystemPorts;

impl Ports for SystemPorts {
    fn launch_app(&mut self, name: &str) -> Result<String, String> {
        let entry = pal_memory::find_desktop_entry(name)
            .ok_or_else(|| format!("no desktop entry matches {name:?}"))?;
        let mut last = String::new();
        for (prog, args) in launch_commands(&entry) {
            match Command::new(&prog)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    tracing::info!(app = %entry.id, launcher = %prog, "launching");
                    // Reap the launcher (it exits as soon as the app is started).
                    let _ = std::thread::Builder::new()
                        .name("pal-launch-reap".to_owned())
                        .spawn(move || child.wait());
                    return Ok(entry.name);
                }
                Err(e) => last = format!("{prog}: {e}"),
            }
        }
        Err(last)
    }

    fn local_time(&self) -> (u32, u32) {
        local_time()
    }

    fn pick(&mut self, n: usize) -> usize {
        use std::hash::{BuildHasher, Hasher};
        // RandomState is seeded from the OS; mix in the clock so each call differs.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        let n = u64::try_from(n.max(1)).unwrap_or(1);
        usize::try_from(h.finish() % n).unwrap_or(0)
    }
}

/// Pal's state dir (`$XDG_STATE_HOME/pando-pal`), for logs.
pub fn state_dir() -> Option<PathBuf> {
    let d = directories::ProjectDirs::from("", "", "pando-pal")?;
    Some(
        d.state_dir()
            .map_or_else(|| d.data_dir().to_path_buf(), Path::to_path_buf),
    )
}

/// The agent audit log (ADR 0003): one line per agent turn, tool call and approval.
pub fn audit_log() -> Option<PathBuf> {
    state_dir().map(|d| d.join("actions.log"))
}

/// Appends `line` to the audit log with a local timestamp. Best effort (logged on failure).
pub fn audit(line: &str) {
    use std::io::Write as _;
    let Some(path) = audit_log() else {
        return;
    };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        writeln!(f, "{} {}", local_stamp(), line.replace('\n', " "))
    };
    if let Err(e) = write() {
        tracing::warn!(path = %path.display(), "cannot write the audit log: {e}");
    }
}

/// Local `YYYY-MM-DD HH:MM:SS`.
pub fn local_stamp() -> String {
    // SAFETY: as in `local_time`.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return format!("@{t}");
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

/// Local wall-clock `(hour, minute)` via `localtime_r` (honours `TZ` / `/etc/localtime`).
pub fn local_time() -> (u32, u32) {
    // SAFETY: `time(NULL)` has no preconditions; `localtime_r` writes into our zeroed `tm`
    // and is thread-safe. On failure it returns NULL and we fall back to UTC.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            let secs = u64::try_from(t).unwrap_or(0);
            return (((secs / 3600) % 24) as u32, ((secs / 60) % 60) as u32);
        }
        (
            u32::try_from(tm.tm_hour).unwrap_or(0),
            u32::try_from(tm.tm_min).unwrap_or(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phonon_checkpoints_are_recognised() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let voice = "phonon-test-checkpoint";
        let dir = d.path().join(voice);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("tokenizer.json"), "{}")?;
        assert_eq!(phonon_dir(voice, d.path()), None, "no default voice yet");
        std::fs::write(dir.join("default-voice.safetensors"), "x")?;
        assert_eq!(phonon_dir(voice, d.path()), Some(dir));
        assert_eq!(phonon_dir("piper-es_ES-davefx-medium", d.path()), None);
        Ok(())
    }

    #[test]
    fn models_dir_order() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let ours = d.path().join("pal/models");
        let theirs = d.path().join("assistant/models");
        let conf = d.path().join("conf");
        // Configured wins, even when missing.
        assert_eq!(
            pick_models_dir(Some(&conf), Some(ours.clone()), Some(theirs.clone())),
            conf
        );
        // Neither exists: ours (so the error names our dir).
        assert_eq!(
            pick_models_dir(None, Some(ours.clone()), Some(theirs.clone())),
            ours
        );
        std::fs::create_dir_all(&theirs)?;
        assert_eq!(
            pick_models_dir(None, Some(ours.clone()), Some(theirs.clone())),
            theirs
        );
        std::fs::create_dir_all(&ours)?;
        assert_eq!(
            pick_models_dir(None, Some(ours.clone()), Some(theirs)),
            ours
        );
        Ok(())
    }

    #[test]
    fn each_folder_has_its_own_session() {
        let mut cfg = Config {
            pando_endpoint: Some("http://127.0.0.1:1".to_owned()),
            ..Config::default()
        };
        let plain = pando_config(&cfg, None);
        assert_eq!(plain.endpoint.as_deref(), Some("http://127.0.0.1:1"));
        let mut file = |dir: &str| {
            cfg.pando_serve.active = Some(PathBuf::from(dir));
            let pc = pando_config(&cfg, Some("https://127.0.0.1:2".to_owned()));
            assert_eq!(pc.endpoint.as_deref(), Some("https://127.0.0.1:2"));
            pc.session_file
        };
        let (a, b) = (file("/x/app"), file("/y/app"));
        assert_ne!(a, b);
        assert_ne!(a, plain.session_file);
        assert_eq!(a, file("/x/app"));
    }

    #[test]
    fn configured_worker_must_exist() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let w = d.path().join("pando-stt");
        assert!(worker_path(Some(&w), "pando-stt", "PAL_TEST_UNSET_ENV").is_err());
        std::fs::write(&w, b"")?;
        assert_eq!(worker_path(Some(&w), "pando-stt", "PAL_TEST_UNSET_ENV")?, w);
        Ok(())
    }

    #[test]
    fn launch_is_argv_only() {
        let e = DesktopEntry {
            id: "firefox.desktop".into(),
            name: "Firefox".into(),
            exec: "firefox %u; rm -rf /".into(),
            path: PathBuf::from("/usr/share/applications/firefox.desktop"),
        };
        let cmds = launch_commands(&e);
        assert_eq!(cmds[0].0, "gtk-launch");
        assert_eq!(cmds[0].1, vec![OsString::from("firefox.desktop")]);
        assert_eq!(cmds[1].0, "gio");
        assert_eq!(
            cmds[1].1,
            vec![
                OsString::from("launch"),
                OsString::from("/usr/share/applications/firefox.desktop")
            ]
        );
        // Exec= is never used.
        assert!(cmds.iter().all(
            |(p, a)| !p.contains("sh") && a.iter().all(|x| !x.to_string_lossy().contains("rm"))
        ));
    }

    #[test]
    fn local_time_is_in_range() {
        let (h, m) = local_time();
        assert!(h < 24 && m < 60);
    }
}
