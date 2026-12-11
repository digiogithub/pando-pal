//! Listen for N seconds (or until end of speech) and print partial and final transcripts.
//!
//! `cargo run -p pal-voice --example listen -- 5`
//! Env: `PANDO_PAL_STT_WORKER`, `PANDO_PAL_TTS_WORKER`, `PANDO_PAL_MODELS`.

#[path = "common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use pal_voice::VoiceEvent;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init_tracing();
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let cfg = common::config()?;
    let t0 = Instant::now();
    let (voice, mut rx) = pal_voice::spawn(cfg)?;
    let res = tokio::time::timeout(Duration::from_secs(secs + 60), async {
        let mut stop_at: Option<tokio::time::Instant> = None;
        let mut stopped: Option<Instant> = None;
        let mut peak = 0.0_f32;
        loop {
            let ev = match stop_at {
                Some(at) if stopped.is_none() => {
                    match tokio::time::timeout_at(at, rx.recv()).await {
                        Ok(ev) => ev,
                        Err(_) => {
                            println!("time is up; stopping (mic peak level {peak:.2})");
                            stopped = Some(Instant::now());
                            voice.stop_listening().await;
                            continue;
                        }
                    }
                }
                _ => rx.recv().await,
            };
            let Some(ev) = ev else { break };
            match ev {
                VoiceEvent::Ready if stop_at.is_none() => {
                    println!(
                        "ready after {} ms; listening {secs} s, speak now",
                        t0.elapsed().as_millis()
                    );
                    voice.start_listening().await;
                    stop_at = Some(tokio::time::Instant::now() + Duration::from_secs(secs));
                }
                VoiceEvent::MicLevel(l) => peak = peak.max(l),
                VoiceEvent::Partial(p) => println!("partial: {p}"),
                VoiceEvent::EndOfSpeech if stopped.is_none() => {
                    println!("end of speech detected; stopping");
                    stopped = Some(Instant::now());
                    voice.stop_listening().await;
                }
                VoiceEvent::Final(f) => {
                    let ms = stopped.map_or(0, |t| t.elapsed().as_millis());
                    println!("final ({ms} ms after stop): {f:?}");
                    break;
                }
                VoiceEvent::WorkerDown {
                    role,
                    reason,
                    fatal,
                } => {
                    println!("worker {role:?} down (fatal {fatal}): {reason}");
                }
                VoiceEvent::Error(e) => {
                    println!("error: {e}");
                    if stopped.is_some() {
                        break;
                    }
                }
                _ => {}
            }
        }
    })
    .await;
    voice.shutdown().await;
    res.map_err(|_| anyhow::anyhow!("timed out"))
}
