//! Voice profile (speaker check, ADR 0003, `docs/m3-design.md` §5).
//!
//! `pando-stt` computes speaker embeddings (voice protocol v3, CAM++ model); Pal keeps the
//! enrolment, a mean L2-normalised vector in `$XDG_DATA_HOME/pando-pal/speaker.json` (local,
//! never sent anywhere), and the voice engine compares each wake phrase / command with it
//! ([`pal_voice::SpeakerGate`]).
//!
//! A profile filters other people and other voices in the room. It is not authentication:
//! a recording or a clone of the user's voice passes.

use std::path::{Path, PathBuf};

use pal_config::Config;
use serde::{Deserialize, Serialize};

/// Model id in pando-assistant's `models` manifest.
pub const MODEL_ID: &str = "campplus-sv-zh-en";
/// Its file name.
pub const MODEL_FILE: &str = "campplus_sv_zh_en_16k.onnx";

/// The stored enrolment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub version: u32,
    /// Model the vector comes from: vectors of different models are not comparable.
    pub model: String,
    /// L2-normalised mean embedding.
    pub vector: Vec<f32>,
    /// Samples averaged.
    pub samples: u32,
    /// Local time of the enrolment.
    pub created: String,
}

impl Profile {
    /// Profile from enrolment samples; `None` when they cannot be averaged.
    pub fn from_samples(samples: &[Vec<f32>], created: String) -> Option<Self> {
        Some(Self {
            version: 1,
            model: MODEL_ID.to_owned(),
            vector: pal_voice::voiceprint(samples)?,
            samples: u32::try_from(samples.len()).unwrap_or(u32::MAX),
            created,
        })
    }

    /// Similarity of `embedding` to the profile, `None` for another model's vector.
    pub fn score(&self, embedding: &[f32]) -> Option<f32> {
        pal_voice::similarity(&self.vector, embedding)
    }
}

/// `$XDG_DATA_HOME/pando-pal/speaker.json`.
pub fn profile_path() -> Option<PathBuf> {
    crate::services::data_dir().map(|d| d.join("speaker.json"))
}

/// The stored profile; `Ok(None)` when there is none.
pub fn load(path: &Path) -> Result<Option<Profile>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let p: Profile =
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            if p.model != MODEL_ID || p.vector.is_empty() {
                return Err(format!(
                    "{}: made with another model ({}); record it again",
                    path.display(),
                    p.model
                ));
            }
            Ok(Some(p))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the profile, readable by the user only.
pub fn save(path: &Path, p: &Profile) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(p).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Deletes the profile; `Ok(false)` when there was none.
pub fn forget(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The speaker model: `[speaker] model`, else `$XDG_DATA_HOME/pando-pal/speaker/`, else the
/// voice models directory (`<models>/campplus-sv-zh-en/`). The first default when none
/// exists, so the status names where to put it.
pub fn model_path(cfg: &Config) -> Option<PathBuf> {
    if let Some(p) = &cfg.speaker.model {
        return Some(p.clone());
    }
    let ours = crate::services::data_dir().map(|d| d.join("speaker").join(MODEL_FILE));
    let models = crate::services::models_dir(cfg.voice.models_dir.as_deref())
        .join(MODEL_ID)
        .join(MODEL_FILE);
    pick_model(ours, models)
}

fn pick_model(ours: Option<PathBuf>, models: PathBuf) -> Option<PathBuf> {
    match ours {
        Some(o) if o.is_file() => Some(o),
        _ if models.is_file() => Some(models),
        Some(o) => Some(o),
        None => Some(models),
    }
}

/// Where `pal speaker download` puts the model (the first place [`model_path`] looks).
pub fn download_path() -> Option<PathBuf> {
    crate::services::data_dir().map(|d| d.join("speaker").join(MODEL_FILE))
}

/// Downloads the speaker model from pando-assistant's manifest (pinned URL, size and
/// SHA-256 checked, resumable). Blocking: run it off the director.
pub fn download(dest: &Path) -> Result<(), String> {
    let manifest = models::Manifest::embedded().map_err(|e| e.to_string())?;
    let entry = manifest.get(MODEL_ID).map_err(|e| e.to_string())?;
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    models::download::download(
        entry,
        dest,
        &models::download::HttpTransport::new(),
        &cancel,
        &mut |_| {},
    )
    .map_err(|e| e.to_string())
}

/// The gate for the voice engine. With `[speaker] check` on and no profile the gate has an
/// empty voiceprint: every wake phrase and command is refused (fail closed).
pub fn gate(cfg: &Config, profile: Option<&Profile>) -> Option<pal_voice::SpeakerGate> {
    cfg.speaker.check.then(|| pal_voice::SpeakerGate {
        voiceprint: profile.map(|p| p.vector.clone()).unwrap_or_default(),
        threshold: f32::from(cfg.speaker.min_score.min(100)) / 100.0,
    })
}

/// One-line state for `pal status`.
pub fn label(cfg: &Config, profile: &Result<Option<Profile>, String>, model: &str) -> String {
    let prof = match profile {
        Ok(Some(p)) => format!("profile of {} samples ({})", p.samples, p.created),
        Ok(None) => "no profile".to_owned(),
        Err(e) => format!("profile unreadable: {e}"),
    };
    let check = if !cfg.speaker.check {
        "off".to_owned()
    } else if matches!(profile, Ok(Some(_))) && model.is_empty() {
        format!("on, min {} %", cfg.speaker.min_score)
    } else {
        "on but cannot check: wake phrase and commands are ignored".to_owned()
    };
    let model = if model.is_empty() {
        String::new()
    } else {
        format!("; {model}")
    };
    format!("{check}; {prof}{model}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_load_forget() -> Result<(), String> {
        let d = tempfile::tempdir().map_err(|e| e.to_string())?;
        let path = d.path().join("x/speaker.json");
        assert_eq!(load(&path)?, None);
        let p = Profile::from_samples(&[vec![1.0, 0.0], vec![1.0, 0.0]], "hoy".into())
            .ok_or("no profile")?;
        save(&path, &p)?;
        let mode = std::fs::metadata(&path)
            .map_err(|e| e.to_string())?
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        assert_eq!(load(&path)?, Some(p.clone()));
        assert_eq!(p.score(&[0.6, 0.8]), Some(0.6));
        assert!(forget(&path)?);
        assert!(!forget(&path)?);
        // Another model's profile is refused.
        std::fs::write(
            &path,
            r#"{"version":1,"model":"other","vector":[1.0],"samples":3,"created":"x"}"#,
        )
        .map_err(|e| e.to_string())?;
        assert!(load(&path).is_err());
        Ok(())
    }

    #[test]
    fn gate_fails_closed_without_a_profile() {
        let mut cfg = Config::default();
        assert_eq!(gate(&cfg, None), None);
        cfg.speaker.check = true;
        cfg.speaker.min_score = 60;
        let g = gate(&cfg, None).unwrap_or_else(|| panic!("no gate"));
        assert!(g.voiceprint.is_empty());
        assert!((g.threshold - 0.6).abs() < 1e-6);
        assert!(label(&cfg, &Ok(None), "").contains("cannot check"));
    }

    #[test]
    fn model_lookup_prefers_ours() -> Result<(), std::io::Error> {
        let d = tempfile::tempdir()?;
        let ours = d.path().join("ours.onnx");
        let models = d.path().join("models.onnx");
        assert_eq!(
            pick_model(Some(ours.clone()), models.clone()),
            Some(ours.clone())
        );
        std::fs::write(&models, b"x")?;
        assert_eq!(
            pick_model(Some(ours.clone()), models.clone()),
            Some(models.clone())
        );
        std::fs::write(&ours, b"x")?;
        assert_eq!(pick_model(Some(ours.clone()), models), Some(ours));
        Ok(())
    }
}
