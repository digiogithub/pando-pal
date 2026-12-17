//! End-to-end tests of the voice engine against the fake worker binary and the fake audio
//! backend (no devices, no models).

use std::path::PathBuf;
use std::time::Duration;

use pal_voice::{
    Backoff, FakeAudio, Role, SpeakerGate, VoiceConfig, VoiceEvent, VoiceHandle, similarity,
    spawn_with, voiceprint,
};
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
    // 1 s of speech (50 frames) then 1.4 s of silence.
    for i in 0..50 {
        assert!(audio.push_frame(&speech_frame(i)));
    }
    for _ in 0..70 {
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

fn wake_cfg(heard: &str, final_text: &str) -> VoiceConfig {
    let mut c = cfg(
        &["stt", "--transcribe", heard, "--final", final_text],
        &["tts"],
    );
    c.tuning.wake_phrases = vec!["Hola Pando".into(), "Hola Pips".into()];
    c
}

fn push(audio: &FakeAudio, speech: usize, silence: usize) {
    for i in 0..speech {
        assert!(audio.push_frame(&speech_frame(i)));
    }
    for _ in 0..silence {
        assert!(audio.push_frame(&[0.0; 320]));
    }
}

/// Nothing but level events for a while.
async fn quiet(rx: &mut Receiver<VoiceEvent>) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(
            matches!(ev, VoiceEvent::MicLevel(_) | VoiceEvent::SpeechLevel(_)),
            "{ev:?}"
        );
    }
}

#[tokio::test]
async fn wake_phrase_with_the_request_in_one_breath() {
    let (h, mut rx, audio) = start(wake_cfg("Hola Pips, ¿qué", "Hola Pix, ¿qué hora es?"));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    // 3 s without a pause: checked at 2.5 s, while still speaking.
    push(&audio, 150, 0);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    push(&audio, 10, 70);
    until(&mut rx, |e| *e == VoiceEvent::EndOfSpeech).await;
    h.stop_listening().await;
    until(&mut rx, |e| *e == VoiceEvent::Final("¿qué hora es?".into())).await;
    // The microphone was never closed, and waits for the next phrase.
    assert!(audio.is_capturing());
    assert_eq!(audio.capture_opens(), 1);
    push(&audio, 40, 20);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    h.shutdown().await;
}

#[tokio::test]
async fn wake_phrase_alone_waits_for_the_request() {
    let (h, mut rx, audio) = start(wake_cfg("Hola Pips.", "hola pips es mi lema"));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    push(&audio, 40, 20);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    push(&audio, 0, 100); // 2 s thinking: neither an end of speech nor a timeout
    quiet(&mut rx).await;
    push(&audio, 40, 70);
    until(&mut rx, |e| *e == VoiceEvent::EndOfSpeech).await;
    h.stop_listening().await;
    // The phrase was not in this audio, so the transcript is left alone.
    until(&mut rx, |e| {
        *e == VoiceEvent::Final("hola pips es mi lema".into())
    })
    .await;
    // Phrase again, then nothing: it gives up.
    push(&audio, 40, 20);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    push(&audio, 0, 310);
    until(&mut rx, |e| *e == VoiceEvent::NoSpeech).await;
    h.shutdown().await;
}

#[tokio::test]
async fn other_speech_and_pals_own_voice_do_not_wake() {
    let (h, mut rx, audio) = start(wake_cfg("Hola a todos", ""));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    push(&audio, 200, 30);
    push(&audio, 40, 30);
    quiet(&mut rx).await;
    h.shutdown().await;

    let (h, mut rx, audio) = start(wake_cfg("Hola Pips", ""));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Hola, soy Pips y hablo un buen rato.".into(), 1)
        .await;
    until(&mut rx, |e| *e == VoiceEvent::SpeakingStarted(1)).await;
    push(&audio, 5, 0);
    push(&audio, 5, 20);
    quiet(&mut rx).await;
    h.shutdown().await;
}

#[tokio::test]
async fn tuning_turns_the_wake_phrase_on_and_off() {
    let (h, mut rx, audio) = start(cfg(&["stt", "--transcribe", "Hola Pips"], &["tts"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    assert!(!audio.is_capturing(), "off by default: closed microphone");
    let on = pal_voice::Tuning {
        wake_phrases: vec!["Hola Pips".into()],
        ..pal_voice::Tuning::default()
    };
    h.tune(on).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    push(&audio, 40, 20);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    h.stop_listening().await;
    until(&mut rx, |e| *e == VoiceEvent::NoSpeech).await;
    h.tune(pal_voice::Tuning::default()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!audio.is_capturing());
    h.shutdown().await;
}

#[tokio::test]
async fn listening_for_an_answer_gives_up_or_hears_it() {
    let (h, mut rx, audio) = start(cfg(&["stt", "--final", "sí"], &["tts"]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.listen_for(Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    push(&audio, 0, 249);
    quiet(&mut rx).await;
    push(&audio, 0, 1);
    until(&mut rx, |e| *e == VoiceEvent::NoSpeech).await;
    assert!(!audio.is_capturing());
    // Stopped by hand before anybody speaks: no transcript either.
    h.listen_for(Duration::from_secs(5)).await;
    h.stop_listening().await;
    until(&mut rx, |e| *e == VoiceEvent::NoSpeech).await;

    h.listen_for(Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    push(&audio, 0, 200);
    push(&audio, 20, 60);
    until(&mut rx, |e| *e == VoiceEvent::EndOfSpeech).await;
    h.stop_listening().await;
    until(&mut rx, |e| *e == VoiceEvent::Final("sí".into())).await;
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

// ---- speaker check (protocol v3) ------------------------------------------------------

/// An existing file stands in for the speaker model (the fake worker never reads it).
fn with_speaker(mut c: VoiceConfig, voiceprint: Option<Vec<f32>>) -> VoiceConfig {
    c.speaker_model = Some(FAKE.into());
    c.tuning.speaker = voiceprint.map(|v| SpeakerGate {
        voiceprint: v,
        threshold: 0.5,
    });
    c
}

/// Waits for both `Ready` and `Speaker(Ok)`, in either order (the speaker model answers
/// after STT is ready, so TTS may become ready before or after it).
async fn ready_with_speaker(rx: &mut Receiver<VoiceEvent>) {
    let (mut ready, mut speaker) = (false, false);
    let res = tokio::time::timeout(WAIT, async {
        while let Some(ev) = rx.recv().await {
            ready |= ev == VoiceEvent::Ready;
            speaker |= ev == VoiceEvent::Speaker(Ok(()));
            if ready && speaker {
                return;
            }
        }
    })
    .await;
    assert!(
        res.is_ok() && ready && speaker,
        "ready {ready}, speaker {speaker}"
    );
}

#[tokio::test]
async fn a_v2_worker_keeps_working_without_speaker_checks() {
    let c = with_speaker(cfg(&["stt", "--only-v2"], &["tts"]), None);
    let (h, mut rx, _a) = start(c);
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::Speaker(_))).await;
    assert!(
        matches!(seen.last(), Some(VoiceEvent::Speaker(Err(why))) if why.contains("v2")),
        "{seen:?}"
    );
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.shutdown().await;
}

#[tokio::test]
async fn only_the_enrolled_voice_wakes_pal() {
    // Same voice: wakes.
    let c = with_speaker(wake_cfg("Hola Pips.", "hola"), Some(vec![1.0, 0.0]));
    let (h, mut rx, audio) = start(c);
    ready_with_speaker(&mut rx).await;
    push(&audio, 40, 20);
    until(&mut rx, |e| *e == VoiceEvent::Wake).await;
    h.shutdown().await;

    // Another voice (orthogonal vector): reported, never wakes.
    let c = with_speaker(wake_cfg("Hola Pips.", "hola"), Some(vec![0.0, 1.0]));
    let (h, mut rx, audio) = start(c);
    ready_with_speaker(&mut rx).await;
    push(&audio, 40, 20);
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::NotRecognised { .. })).await;
    assert!(
        matches!(seen.last(), Some(VoiceEvent::NotRecognised { score: Some(s), .. }) if s.abs() < 0.01),
        "{seen:?}"
    );
    assert!(!seen.contains(&VoiceEvent::Wake));
    quiet(&mut rx).await;
    h.shutdown().await;
}

#[tokio::test]
async fn without_the_speaker_model_the_gate_fails_closed() {
    let mut c = wake_cfg("Hola Pips.", "hola");
    c.tuning.speaker = Some(SpeakerGate {
        voiceprint: vec![1.0, 0.0],
        threshold: 0.5,
    });
    let (h, mut rx, audio) = start(c);
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    push(&audio, 40, 20);
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::NotRecognised { .. })).await;
    assert!(
        matches!(
            seen.last(),
            Some(VoiceEvent::NotRecognised { score: None, .. })
        ),
        "{seen:?}"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn a_voice_sample_returns_its_embedding() {
    let c = with_speaker(cfg(&["stt", "--embed", "0.6,0.8"], &["tts"]), None);
    let (h, mut rx, audio) = start(c);
    until(&mut rx, |e| *e == VoiceEvent::Speaker(Ok(()))).await;
    // Too short.
    let hh = h.clone();
    let short = tokio::spawn(async move { hh.sample().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    push(&audio, 30, 70);
    let r = short.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(&r, Err(why) if why.contains("too short")), "{r:?}");
    // A sentence.
    let hh = h.clone();
    let ok = tokio::spawn(async move { hh.sample().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    push(&audio, 100, 70);
    let r = ok.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(r, Ok(vec![0.6, 0.8]));
    // Nothing more: the microphone is closed again (no wake phrase, no commands).
    assert!(!audio.is_capturing());
    h.shutdown().await;
}

#[test]
fn voiceprint_is_the_normalised_mean() {
    let v = voiceprint(&[vec![1.0, 0.0], vec![0.0, 1.0]]).unwrap_or_default();
    let s = std::f32::consts::FRAC_1_SQRT_2;
    assert!((v[0] - s).abs() < 1e-6 && (v[1] - s).abs() < 1e-6, "{v:?}");
    assert_eq!(voiceprint(&[vec![1.0], vec![1.0, 0.0]]), None);
    assert_eq!(voiceprint(&[]), None);
    assert_eq!(similarity(&[1.0, 0.0], &[0.6, 0.8]), Some(0.6));
    assert_eq!(similarity(&[1.0], &[0.6, 0.8]), None);
}

#[tokio::test]
async fn a_model_downloaded_later_is_loaded_on_reload() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let model = dir.path().join("campplus.onnx");
    let mut c = cfg(&["stt"], &["tts"]);
    c.speaker_model = Some(model.clone());
    let (h, mut rx, _a) = start(c);
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::Speaker(_))).await;
    assert!(
        matches!(seen.last(), Some(VoiceEvent::Speaker(Err(why))) if why.contains("not found")),
        "{seen:?}"
    );
    std::fs::write(&model, b"x").unwrap_or_else(|e| panic!("{e}"));
    h.reload_speaker().await;
    until(&mut rx, |e| *e == VoiceEvent::Speaker(Ok(()))).await;
    h.shutdown().await;
}

fn with_speech_server(args: &[&str]) -> VoiceConfig {
    let mut c = cfg(&["stt"], &["tts"]);
    let mut server_args = vec!["speech-server".to_owned()];
    server_args.extend(args.iter().map(|s| (*s).to_owned()));
    c.speech_server = Some(pal_voice::SpeechServer {
        program: FAKE.into(),
        args: server_args,
    });
    c
}

#[tokio::test]
async fn a_speech_server_speaks_in_place_of_the_tts_worker() {
    let (h, mut rx, audio) = start(with_speech_server(&[]));
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Hola, soy Pips.".into(), 7).await;
    until(&mut rx, |e| *e == VoiceEvent::SpeakingStarted(7)).await;
    until(&mut rx, |e| *e == VoiceEvent::SpeakingFinished(7)).await;
    assert!(audio.played_samples() > 0);
    h.shutdown().await;
}

#[tokio::test]
async fn a_speech_server_error_is_reported() {
    let mut c = with_speech_server(&[]);
    c.speaker = "nobody".into();
    let (h, mut rx, _a) = start(c);
    until(&mut rx, |e| *e == VoiceEvent::Ready).await;
    h.speak("Hola.".into(), 8).await;
    let seen = until(&mut rx, |e| matches!(e, VoiceEvent::Error(_))).await;
    assert!(
        matches!(seen.last(), Some(VoiceEvent::Error(m)) if m.contains("400")),
        "{seen:?}"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn a_speech_server_that_cannot_start_is_reported_down() {
    let (h, mut rx, _a) = start(with_speech_server(&["--exit"]));
    let seen = until(&mut rx, |e| {
        matches!(
            e,
            VoiceEvent::WorkerDown {
                role: pal_voice::Role::Tts,
                fatal: true,
                ..
            }
        )
    })
    .await;
    assert!(
        seen.iter().any(|e| matches!(e, VoiceEvent::WorkerDown { reason, .. } if reason.contains("refusing to start"))),
        "{seen:?}"
    );
    h.shutdown().await;
}
