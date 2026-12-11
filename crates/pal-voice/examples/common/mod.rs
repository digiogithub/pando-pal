// Shared by the examples: worker and model lookup (not an example itself).

use std::path::PathBuf;

use pal_voice::{VoiceConfig, locate_worker};

/// Workers from `PANDO_PAL_STT_WORKER` / `PANDO_PAL_TTS_WORKER`, next to the binary or on
/// `PATH`; models from `PANDO_PAL_MODELS`, `~/.local/share/pando-pal/models`, then the
/// read-only pando-assistant store.
pub fn config() -> anyhow::Result<VoiceConfig> {
    let stt = locate_worker("pando-stt", "PANDO_PAL_STT_WORKER")
        .ok_or_else(|| anyhow::anyhow!("pando-stt not found (set PANDO_PAL_STT_WORKER)"))?;
    let tts = locate_worker("pando-tts", "PANDO_PAL_TTS_WORKER")
        .ok_or_else(|| anyhow::anyhow!("pando-tts not found (set PANDO_PAL_TTS_WORKER)"))?;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let models = std::env::var_os("PANDO_PAL_MODELS")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            home.join(".local/share/pando-pal/models"),
            home.join(".local/share/pando-assistant/models"),
        ])
        .find(|p| p.is_dir())
        .ok_or_else(|| anyhow::anyhow!("no models directory found"))?;
    let mut cfg = VoiceConfig::new(stt, tts, models);
    if let Ok(v) = std::env::var("PANDO_PAL_VOICE") {
        cfg.voice = v;
    }
    Ok(cfg)
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .try_init();
}
