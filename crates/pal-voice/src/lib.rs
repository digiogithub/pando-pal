//! Pando Pal voice layer (`docs/m2-design.md`, proposal §3.4).
//!
//! A tokio engine that supervises the two voice worker processes (`pando-stt`, `pando-tts`)
//! over `voice-proto` stdio frames, streams the microphone (16 kHz mono f32) to STT while
//! listening, and plays TTS PCM per sentence with a level envelope for lip-sync.
//!
//! The workers are separate processes and are never linked into this crate (licences:
//! `pando-tts` is GPL-3 as a binary; pando-assistant ADR 0007).
//!
//! Workers are spawned **eagerly** by [`spawn`] so the models are loaded and warm before the
//! first click (Whistle and Piper load in about a second; doing it on first use would add
//! that to the first answer). Each worker is restarted with exponential backoff when it dies;
//! a protocol version mismatch, a wrong role or a model that cannot be loaded are refused for
//! good and reported as a fatal [`VoiceEvent::WorkerDown`].

mod backend;
mod engine;
mod server;
pub mod vad;
pub mod wake;
mod worker;

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

pub use backend::{AudioBackend, CpalBackend, ErrorSink, FakeAudio, FrameSink};
pub use server::SpeechServer;
pub use voice_proto::{PROTOCOL_VERSION, Role, SPEAKER_VERSION};
pub use worker::Backoff;

/// Default Piper voice (Spanish, Spain).
pub const DEFAULT_VOICE: &str = "piper-es_ES-davefx-medium";
/// Default STT model directory name.
pub const DEFAULT_STT_MODEL: &str = "whistle";

/// Voice configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceConfig {
    /// `pando-stt` binary.
    pub stt_worker: PathBuf,
    /// `pando-tts` binary.
    pub tts_worker: PathBuf,
    /// Extra arguments for the STT worker (the fake worker takes its role here).
    pub stt_args: Vec<String>,
    /// Extra arguments for the TTS worker.
    pub tts_args: Vec<String>,
    /// Directory holding one sub-directory per model (`whistle/`, `piper-es_ES-davefx-medium/`).
    pub models_dir: PathBuf,
    /// STT model: a sub-directory of `models_dir` holding a `.cact` file, or a path to the
    /// model file itself.
    pub stt_model: String,
    /// TTS voice: a sub-directory of `models_dir` (Piper or Kokoro model directory).
    pub voice: String,
    /// Kokoro speaker name or number (Piper ignores it).
    pub speaker: String,
    /// Language code for STT and the speech normaliser (`es`, `en`).
    pub language: String,
    /// TTS speed factor (1.0 = normal).
    pub speed: f32,
    /// Speak through this server (Phonon) instead of `tts_worker`.
    pub speech_server: Option<SpeechServer>,
    /// Speaker-embedding model (ONNX) loaded into `pando-stt` when it speaks protocol v3.
    /// `None` = no speaker check and no enrolment.
    pub speaker_model: Option<PathBuf>,
    /// What can change while the engine runs.
    pub tuning: Tuning,
    /// Worker restart policy.
    pub backoff: Backoff,
}

/// Only the enrolled speaker may use the wake phrase and the command phrases.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerGate {
    /// L2-normalised mean embedding of the enrolment (same model as `speaker_model`).
    pub voiceprint: Vec<f32>,
    /// Lowest cosine similarity accepted (0.5 to start, see pando-assistant
    /// `docs/speaker-eval/README.md`).
    pub threshold: f32,
}

/// Cosine similarity of two L2-normalised vectors (their dot product). `None` when the
/// lengths differ (vectors of different models).
#[must_use]
pub fn similarity(a: &[f32], b: &[f32]) -> Option<f32> {
    (a.len() == b.len() && !a.is_empty()).then(|| a.iter().zip(b).map(|(x, y)| x * y).sum())
}

/// Mean of `vectors`, L2-normalised (the enrolled voiceprint). `None` when empty, of mixed
/// lengths or all zero.
#[must_use]
pub fn voiceprint(vectors: &[Vec<f32>]) -> Option<Vec<f32>> {
    let dim = vectors.first()?.len();
    if dim == 0 || vectors.iter().any(|v| v.len() != dim) {
        return None;
    }
    let mut mean = vec![0.0_f32; dim];
    for v in vectors {
        for (m, x) in mean.iter_mut().zip(v) {
            *m += x;
        }
    }
    let norm = mean.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        return None;
    }
    Some(mean.into_iter().map(|x| x / norm).collect())
}

/// The part of the configuration that applies live ([`VoiceHandle::tune`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Tuning {
    /// STT biasing phrases ("Pando", project names).
    pub keywords: Vec<String>,
    /// Silence after speech that produces [`VoiceEvent::EndOfSpeech`].
    pub end_of_speech: Duration,
    /// Phrases that start listening. Empty = off; otherwise the microphone stays open and
    /// everything said is checked locally by `pando-stt` (nothing is stored).
    pub wake_phrases: Vec<String>,
    /// Command phrases heard as a whole utterance while nobody is being listened to
    /// (presentation mode). Non-empty keeps the microphone open like `wake_phrases`.
    pub commands: Vec<String>,
    /// `Some` = wake phrases and commands count only when the voice matches. When the speaker
    /// model is not available they are all ignored (fail closed).
    pub speaker: Option<SpeakerGate>,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            keywords: vec!["Pando".into()],
            end_of_speech: Duration::from_millis(1200),
            wake_phrases: Vec::new(),
            commands: Vec::new(),
            speaker: None,
        }
    }
}

impl VoiceConfig {
    /// Configuration with the defaults (Whistle, Piper es_ES, Spanish).
    #[must_use]
    pub fn new(stt_worker: PathBuf, tts_worker: PathBuf, models_dir: PathBuf) -> Self {
        Self {
            stt_worker,
            tts_worker,
            stt_args: Vec::new(),
            tts_args: Vec::new(),
            models_dir,
            stt_model: DEFAULT_STT_MODEL.into(),
            voice: DEFAULT_VOICE.into(),
            speaker: String::new(),
            language: "es".into(),
            speed: 1.0,
            speech_server: None,
            speaker_model: None,
            tuning: Tuning::default(),
            backoff: Backoff::default(),
        }
    }

    /// Path sent with `LoadStt`.
    #[must_use]
    pub fn stt_model_path(&self) -> PathBuf {
        let p = self.models_dir.join(&self.stt_model);
        if p.is_dir()
            && let Ok(rd) = std::fs::read_dir(&p)
        {
            let mut cact: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x == "cact"))
                .collect();
            cact.sort();
            if let Some(f) = cact.into_iter().next() {
                return f;
            }
        }
        p
    }

    /// Directory sent with `LoadTts`.
    #[must_use]
    pub fn tts_model_dir(&self) -> PathBuf {
        self.models_dir.join(&self.voice)
    }
}

/// Everything the voice layer reports.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    /// Both workers are ready (sent again after a restart).
    Ready,
    /// A worker died or was refused. `fatal`: no restart will follow.
    WorkerDown {
        role: Role,
        reason: String,
        fatal: bool,
    },
    /// Live transcript so far while listening.
    Partial(String),
    /// Transcript of the utterance, after [`VoiceHandle::stop_listening`].
    Final(String),
    /// While listening: speech was followed by at least `end_of_speech` of silence.
    EndOfSpeech,
    /// A wake phrase was heard: the engine is listening now, as after
    /// [`VoiceHandle::start_listening`]. The phrase is not part of the transcript.
    Wake,
    /// Listening ended by itself: nobody spoke in the time given (no transcript follows).
    NoSpeech,
    /// A whole utterance was one of [`Tuning::commands`] (the phrase as configured).
    Command(String),
    /// Normalised microphone level 0..=1, about 25 Hz while listening.
    MicLevel(f32),
    /// Normalised output level 0..=1, about 30 Hz while speaking (a final 0.0 when it stops).
    SpeechLevel(f32),
    /// The first audio of a stretch of utterance `u` was queued for playback.
    SpeakingStarted(u64),
    /// Utterance `u` has nothing left to play (drained or stopped). Also sent for an utterance
    /// whose text produced no audio, without a `SpeakingStarted`.
    SpeakingFinished(u64),
    /// Recoverable problem (no microphone, STT unavailable, synthesis error).
    Error(String),
    /// Speaker model state after `pando-stt` became ready: `Ok` = loaded, `Err` = why
    /// speaker checks are unavailable (older worker, no model, load failure).
    Speaker(Result<(), String>),
    /// A wake phrase or command was heard in a voice that does not match the enrolment
    /// (`None` = the check could not run). Nothing else happens.
    NotRecognised { text: String, score: Option<f32> },
}

/// Errors of [`spawn`].
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("voice worker not found: {0}")]
    WorkerNotFound(PathBuf),
    #[error("no tokio runtime: spawn() must be called from inside one")]
    NoRuntime,
}

#[derive(Debug)]
pub(crate) enum Cmd {
    /// `Some` = give up when nobody speaks for that long.
    StartListening(Option<Duration>),
    StopListening,
    Tune(Tuning),
    Speak {
        text: String,
        utterance: u64,
    },
    StopSpeaking,
    /// Record one utterance and answer with its speaker embedding (enrolment, test).
    Sample(oneshot::Sender<Result<Vec<f32>, String>>),
    /// Load the speaker model again (it was just downloaded).
    ReloadSpeaker,
    Shutdown(oneshot::Sender<()>),
}

/// Cheap, cloneable handle to the voice engine. The engine stops (and the workers are shut
/// down) when every handle is dropped or [`VoiceHandle::shutdown`] is called.
#[derive(Debug, Clone)]
pub struct VoiceHandle {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl VoiceHandle {
    /// Open the microphone and stream 16 kHz audio to STT.
    pub async fn start_listening(&self) {
        let _ = self.tx.send(Cmd::StartListening(None));
    }

    /// Listen for an answer to what was just spoken: like
    /// [`start_listening`](Self::start_listening), but [`VoiceEvent::NoSpeech`] ends it when
    /// nobody speaks within `wait`.
    pub async fn listen_for(&self, wait: Duration) {
        let _ = self.tx.send(Cmd::StartListening(Some(wait)));
    }

    /// Change the live part of the configuration.
    pub async fn tune(&self, tuning: Tuning) {
        let _ = self.tx.send(Cmd::Tune(tuning));
    }

    /// Close the microphone; the transcript arrives as [`VoiceEvent::Final`].
    pub async fn stop_listening(&self) {
        let _ = self.tx.send(Cmd::StopListening);
    }

    /// Queue a sentence (normalised for speech, split further if long) for utterance `utterance`.
    pub async fn speak(&self, text: String, utterance: u64) {
        let _ = self.tx.send(Cmd::Speak { text, utterance });
    }

    /// Barge-in: drop the queue, cancel synthesis and silence playback now.
    pub async fn stop_speaking(&self) {
        let _ = self.tx.send(Cmd::StopSpeaking);
    }

    /// Records one utterance from the microphone (waits up to 8 s for speech, stops at the
    /// end-of-speech silence or after 10 s) and returns its speaker embedding. Fails when the
    /// speaker model is not loaded, nobody spoke, or Pal is listening or speaking.
    pub async fn sample(&self) -> Result<Vec<f32>, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Sample(tx))
            .map_err(|_| "voice engine stopped".to_owned())?;
        rx.await.map_err(|_| "voice engine stopped".to_owned())?
    }

    /// Loads the speaker model into `pando-stt` again (after it was downloaded); the result
    /// arrives as [`VoiceEvent::Speaker`].
    pub async fn reload_speaker(&self) {
        let _ = self.tx.send(Cmd::ReloadSpeaker);
    }

    /// Stop the engine and the workers, and wait until the worker processes are gone.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Cmd::Shutdown(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

/// Start the voice engine on the real audio devices.
pub fn spawn(cfg: VoiceConfig) -> Result<(VoiceHandle, mpsc::Receiver<VoiceEvent>), VoiceError> {
    spawn_with(cfg, Box::new(CpalBackend::new()))
}

/// Start the voice engine with an explicit audio backend (tests use [`FakeAudio`]).
pub fn spawn_with(
    cfg: VoiceConfig,
    backend: Box<dyn AudioBackend>,
) -> Result<(VoiceHandle, mpsc::Receiver<VoiceEvent>), VoiceError> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(VoiceError::NoRuntime);
    }
    let tts = cfg
        .speech_server
        .as_ref()
        .map_or(&cfg.tts_worker, |s| &s.program);
    for w in [&cfg.stt_worker, tts] {
        if !w.is_file() {
            return Err(VoiceError::WorkerNotFound(w.clone()));
        }
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let (etx, erx) = mpsc::channel(256);
    engine::start(cfg, backend, rx, etx);
    Ok((VoiceHandle { tx }, erx))
}

/// Find a worker binary: `env_var` (e.g. `PANDO_PAL_STT_WORKER`), next to the running
/// executable, then `PATH`. `None` when not found.
#[must_use]
pub fn locate_worker(name: &str, env_var: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env_var).map(PathBuf::from)
        && p.is_file()
    {
        return Some(p);
    }
    let exe_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.iter()
        .map(|d: &PathBuf| Path::new(d).join(&exe_name))
        .find(|c| c.is_file())
}
