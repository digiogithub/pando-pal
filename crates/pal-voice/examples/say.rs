//! Speak a Spanish sentence with the real `pando-tts` worker (Piper es_ES by default).
//!
//! `cargo run -p pal-voice --example say -- "Hola, soy Pal."`
//! Env: `PANDO_PAL_STT_WORKER`, `PANDO_PAL_TTS_WORKER`, `PANDO_PAL_MODELS`, `PANDO_PAL_VOICE`.

#[path = "common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use pal_voice::VoiceEvent;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init_tracing();
    let text = std::env::args().nth(1).unwrap_or_else(|| {
        "Hola, soy Pal. Hoy es 11 de diciembre y estoy listo para ayudarte.".into()
    });
    let cfg = common::config()?;
    println!("voice {} in {}", cfg.voice, cfg.models_dir.display());
    let t0 = Instant::now();
    let (voice, mut rx) = pal_voice::spawn(cfg)?;
    let res = tokio::time::timeout(Duration::from_secs(60), async {
        let mut asked = None;
        let mut peak = 0.0_f32;
        let mut levels = 0;
        while let Some(ev) = rx.recv().await {
            match ev {
                VoiceEvent::Ready if asked.is_none() => {
                    println!("ready after {} ms", t0.elapsed().as_millis());
                    asked = Some(Instant::now());
                    voice.speak(text.clone(), 1).await;
                }
                VoiceEvent::SpeakingStarted(u) => {
                    let ms = asked.map_or(0, |t| t.elapsed().as_millis());
                    println!("utterance {u}: first audio queued {ms} ms after speak()");
                }
                VoiceEvent::SpeechLevel(l) => {
                    peak = peak.max(l);
                    levels += 1;
                }
                VoiceEvent::SpeakingFinished(u) => {
                    let ms = asked.map_or(0, |t| t.elapsed().as_millis());
                    println!("utterance {u}: finished {ms} ms after speak(); {levels} level events, peak {peak:.2}");
                    return Ok(());
                }
                VoiceEvent::WorkerDown { role, reason, fatal } => {
                    println!("worker {role:?} down (fatal {fatal}): {reason}");
                    if fatal {
                        anyhow::bail!("worker refused");
                    }
                }
                VoiceEvent::Error(e) => println!("error: {e}"),
                _ => {}
            }
        }
        Ok(())
    })
    .await;
    voice.shutdown().await;
    res.map_err(|_| anyhow::anyhow!("timed out"))?
}
