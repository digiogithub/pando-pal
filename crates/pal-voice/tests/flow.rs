//! End-to-end tests of the voice engine against the fake worker binary and the fake audio
//! backend (no devices, no models).

use std::path::PathBuf;
use std::time::Duration;

use pal_voice::{Backoff, FakeAudio, Role, VoiceConfig, VoiceEvent, VoiceHandle, spawn_with};
use tokio::sync::mpsc::Receiver;

const FAKE: &str = env!("CARGO_BIN_EXE_fake-worker");
const WAIT: Duration = Duration::from_secs(10);

fn cfg(stt_args: &[&str], tts_args: &[&str]) -> VoiceConfig {
    let mut c = VoiceConfig::new(FAKE.into(), FAKE.into(), PathBuf::from("/nonexistent"));
    c.stt_args = stt_args.iter().map(|s| (*s).to_owned()).collect();
    c.tts_args = tts_args.iter().map(|s| (*s).to_owned()).collect();
    c.backoff = Backoff {
        initial: Duration::from_millis(20),
        max: Duration::from_millis(100),
        max_failures: 4,
        healthy_after: Duration::from_secs(60),
    };
    c
}

fn start(c: VoiceConfig) -> (VoiceHandle, Receiver<VoiceEvent>, FakeAudio) {
    let audio = FakeAudio::new();
    let (h, rx) = spawn_with(c, Box::new(audio.clone())).unwrap_or_else(|e| panic!("{e}"));
    (h, rx, audio)
}

/// Waits for an event matching `pred`; returns every event seen up to and including it.
async fn until(
    rx: &mut Receiver<VoiceEvent>,
    pred: impl Fn(&VoiceEvent) -> bool,
) -> Vec<VoiceEvent> {
    let mut seen = Vec::new();
    let res = tokio::time::timeout(WAIT, async {
        while let Some(ev) = rx.recv().await {
            let hit = pred(&ev);
            seen.push(ev);
            if hit {
                return true;
            }
        }
        false
    })
    .await;
    assert!(matches!(res, Ok(true)), "event not seen; got {seen:?}");
    seen
}

fn speech_frame(i: usize) -> Vec<f32> {
    (0..320)
        .map(|k| 0.3 * ((i * 320 + k) as f32 * 0.07).sin())
        .collect()
}

#[tokio::test]
async fn handshake_reports_ready() {
    let (h, mut rx, _a) = start(cfg(&["stt"], &["tts"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.shutdown().await;
}

#[tokio::test]
async fn version_mismatch_is_refused_for_good() {
    let (h, mut rx, _a) = start(cfg(&["stt", "--version", "99"], &["tts"]));
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::WorkerDown { .. })).await;
    let Some(VoiceEvent::WorkerDown {
        role,
        reason,
        fatal,
    }) = seen.last()
    else {
        panic!("no WorkerDown");
    };
    assert_eq!(*role, Role::Stt);
    assert!(*fatal);
    assert!(reason.contains("v99"), "{reason}");
    // No restart: no second WorkerDown and never Ready.
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(
            !matches!(
                ev,
                VoiceEvent::Ready
                    | VoiceEvent::WorkerDown {
                        role: Role::Stt,
                        ..
                    }
            ),
            "{ev:?}"
        );
    }
    // Listening is refused with an error.
    h.start_listening().await;
    until(&mut rx, |e| matches!(e, VoiceEvent::Error(_))).await;
    h.shutdown().await;
}

#[tokio::test]
async fn model_load_failure_is_fatal() {
    let (h, mut rx, _a) = start(cfg(&["stt"], &["tts", "--fail-load"]));
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::WorkerDown { .. })).await;
    assert!(seen.iter().any(|e| matches!(
        e,
        VoiceEvent::WorkerDown { role: Role::Tts, fatal: true, reason } if reason.contains("ModelLoad")
    )));
    h.shutdown().await;
}

#[tokio::test]
async fn stt_flow_partials_end_of_speech_and_final() {
    let (h, mut rx, audio) = start(cfg(&["stt", "--final", "qué hora es"], &["tts"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.start_listening().await;
    // Wait for the mic to open (commands are asynchronous).
    tokio::time::timeout(WAIT, async {
        while !audio.is_capturing() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("mic never opened"));
    // 1 s of speech (50 frames) then 800 ms of silence.
    for i in 0..50 {
        assert!(audio.push_frame(&speech_frame(i)));
    }
    for _ in 0..40 {
        assert!(audio.push_frame(&[0.0; 320]));
    }
    let seen = until(&mut rx, |e| *e == VoiceEvent::EndOfSpeech).await;
    assert!(
        seen.iter()
            .any(|e| matches!(e, VoiceEvent::MicLevel(l) if *l > 0.5)),
        "{seen:?}"
    );
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::Partial(_))).await;
    assert!(
        seen.contains(&VoiceEvent::Partial("parcial 1".into())),
        "{seen:?}"
    );
    h.stop_listening().await;
    until(&mut rx, |e| *e == VoiceEvent::Final("qué hora es".into())).await;
    assert!(!audio.is_capturing());
    assert_eq!(audio.capture_opens(), 1);
    h.shutdown().await;
}

#[tokio::test]
async fn tts_flow_levels_and_finish() {
    let (h, mut rx, audio) = start(cfg(&["stt"], &["tts"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Hola, soy Pal.".into(), 7).await;
    h.speak("Tengo 3 ideas.".into(), 7).await;
    let seen = until(&mut rx, |e| *e == VoiceEvent::SpeakingFinished(7)).await;
    let started = seen
        .iter()
        .filter(|e| **e == VoiceEvent::SpeakingStarted(7))
        .count();
    assert_eq!(started, 1, "{seen:?}");
    assert!(
        seen.iter()
            .any(|e| matches!(e, VoiceEvent::SpeechLevel(l) if *l > 0.5)),
        "{seen:?}"
    );
    assert!(audio.played_samples() > 0);
    until(&mut rx, |e| *e == VoiceEvent::SpeechLevel(0.0)).await;
    h.shutdown().await;
}

#[tokio::test]
async fn stop_speaking_flushes_immediately() {
    // 200 ms of audio per character: the sentence lasts several seconds.
    let (h, mut rx, audio) = start(cfg(&["stt"], &["tts", "--ms-per-char", "200"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Una frase bastante larga para hablar.".into(), 1)
        .await;
    h.speak("Y otra más.".into(), 2).await;
    until(&mut rx, |e| *e == VoiceEvent::SpeakingStarted(1)).await;
    let t = std::time::Instant::now();
    h.stop_speaking().await;
    let seen = until(&mut rx, |e| *e == VoiceEvent::SpeakingFinished(2)).await;
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );
    assert!(seen.contains(&VoiceEvent::SpeakingFinished(1)));
    assert_eq!(audio.playback_stops(), 1);
    // Late PCM of the cancelled requests is never played.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let n = audio.played_samples();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(audio.played_samples(), n);
    // Speaking again works.
    h.speak("Vale.".into(), 3).await;
    until(&mut rx, |e| *e == VoiceEvent::SpeakingFinished(3)).await;
    h.shutdown().await;
}

#[tokio::test]
async fn crashed_worker_is_restarted_and_the_sentence_is_spoken() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let marker = dir.path().join("crashed");
    let marker = marker.to_string_lossy().into_owned();
    let (h, mut rx, audio) = start(cfg(&["stt"], &["tts", "--crash-once", &marker]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Hola.".into(), 5).await;
    let seen = until(&mut rx, |e| *e == VoiceEvent::SpeakingFinished(5)).await;
    let down = seen.iter().position(|e| {
        matches!(
            e,
            VoiceEvent::WorkerDown {
                role: Role::Tts,
                fatal: false,
                ..
            }
        )
    });
    let ready = seen.iter().rposition(|e| *e == VoiceEvent::Ready);
    assert!(down.is_some() && ready > down, "{seen:?}");
    assert!(seen.contains(&VoiceEvent::SpeakingStarted(5)), "{seen:?}");
    assert!(audio.played_samples() > 0);
    h.shutdown().await;
}

#[tokio::test]
async fn missing_worker_binary_is_an_error() {
    let mut c = cfg(&["stt"], &["tts"]);
    c.tts_worker = "/nonexistent/pando-tts".into();
    assert!(spawn_with(c, Box::new(FakeAudio::new())).is_err());
}
