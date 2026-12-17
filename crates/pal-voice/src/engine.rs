//! The voice engine task: owns the audio backend and both worker supervisors.
//!
//! Message flow (mirrors pando-assistant `app/src/voice/service.rs`, push-to-talk path):
//! - listening: capture frames are buffered and sent as `StreamChunk { id, pcm, lang,
//!   keywords }` every 750 ms (12 000 samples); `Partial { id }` answers become
//!   [`VoiceEvent::Partial`]. Stop sends the unsent tail as a last `StreamChunk` and then
//!   `StreamStop { id }`, answered with `Transcript { id }` = [`VoiceEvent::Final`].
//! - waiting for a wake phrase (only with `wake_phrases`): the microphone stays open and the
//!   energy VAD cuts it into utterances. The start of each one goes to STT as a one-shot
//!   `Transcribe`; when it begins with a phrase ([`crate::wake`]) the audio already captured
//!   becomes the start of a normal listening stream. Off while Pal speaks (it would hear
//!   itself).
//! - speaker check (protocol v3, `Tuning::speaker`): the audio checked for a wake phrase is
//!   also sent as `Embed`; a wake phrase or command counts only when the embedding matches
//!   the enrolled voiceprint. Without a loaded speaker model they are ignored (fail closed).
//!   [`crate::VoiceHandle::sample`] records one utterance and returns its embedding.
//! - speaking: each sentence becomes `Synth { id, text, voice, lang, speed }`, answered with
//!   `Pcm { id, sample_rate, samples }` chunks and `SynthDone { id }`. Stop sends `Cancel`
//!   for every outstanding id and silences playback; late PCM of cancelled ids is dropped.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use audio::LevelMeter;
use tokio::sync::{mpsc, oneshot};
use voice_proto::{ErrorCode, FromWorker, Role, SPEAKER_VERSION, ToWorker};

use crate::backend::AudioBackend;
use crate::vad::Endpointer;
use crate::worker::{WorkerHandle, WorkerNews, WorkerSpec, spawn_worker};
use crate::{Cmd, Tuning, VoiceConfig, VoiceEvent, similarity, wake};

/// Samples buffered before a streaming chunk is sent (750 ms at 16 kHz), as pando-assistant.
const STREAM_CHUNK_SAMPLES: usize = 12_000;
/// Minimum interval between `MicLevel` events.
const MIC_LEVEL_EVERY: Duration = Duration::from_millis(40);
/// Speech level tick (~30 Hz).
const SPEECH_TICK: Duration = Duration::from_millis(33);
/// An utterance is considered finished this long after its estimated end even if the device
/// still reports audio (a stuck backend must not keep the character talking forever).
const FINISH_SLACK: Duration = Duration::from_secs(2);

/// Samples in 20 ms, the capture frame.
const FRAME_SAMPLES: usize = 320;
/// Audio kept from before speech is detected, so its first sound is not cut (500 ms).
const PREROLL_SAMPLES: usize = 8_000;
/// Longest start of an utterance checked for a wake phrase (2.5 s).
const WAKE_SAMPLES: usize = 40_000;
/// Pause that ends an utterance while waiting for a wake phrase.
const WAKE_GAP: Duration = Duration::from_millis(300);
/// How long to wait for the request after a wake phrase said alone.
const WAKE_PATIENCE: Duration = Duration::from_secs(6);
/// The microphone is ignored this long after Pal's own voice ends (echo, device latency).
const ECHO_TAIL: Duration = Duration::from_millis(300);
/// A voice sample waits this long for speech to start.
const SAMPLE_PATIENCE: Duration = Duration::from_secs(8);
/// Longest voice sample (10 s; the worker only uses the first 10 s anyway).
const SAMPLE_MAX_SAMPLES: usize = 160_000;
/// Shortest voice sample sent for an embedding (1 s).
const SAMPLE_MIN_SAMPLES: usize = 16_000;

enum Audio {
    Frame(u64, Vec<f32>),
    MicError(String),
}

struct Listen {
    id: u64,
    /// Audio not yet sent to STT.
    buf: Vec<f32>,
    endpointer: Endpointer,
    /// Give up when nobody speaks within this much audio.
    patience: Option<Duration>,
    waited: Duration,
    /// The audio starts with the wake phrase: remove it from the transcript.
    strip_wake: bool,
}

/// Waiting for a wake phrase.
struct Guard {
    vad: Endpointer,
    /// The utterance so far (pre-roll only, while nobody speaks).
    buf: Vec<f32>,
    /// Request id and length of the audio being checked.
    check: Option<(u64, usize)>,
    /// This utterance does not start with a phrase: skip the rest of it.
    rejected: bool,
    /// Request id of the speaker embedding of the checked audio.
    embed: Option<u64>,
    /// Transcript of the checked audio, waiting for the embedding.
    text: Option<String>,
    /// Similarity to the enrolment (`Some(None)`: the check could not run).
    score: Option<Option<f32>>,
}

impl Guard {
    fn new() -> Self {
        Self {
            vad: Endpointer::new(WAKE_GAP),
            buf: Vec::new(),
            check: None,
            rejected: false,
            embed: None,
            text: None,
            score: None,
        }
    }

    /// Waits for the next utterance; the noise floor stays learned.
    fn reset(&mut self) {
        self.vad.reset();
        self.check = None;
        self.rejected = false;
        self.embed = None;
        self.text = None;
        self.score = None;
        keep_last(&mut self.buf, PREROLL_SAMPLES);
    }
}

fn keep_last(buf: &mut Vec<f32>, n: usize) {
    let extra = buf.len().saturating_sub(n);
    buf.drain(..extra);
}

/// Recording one utterance for its speaker embedding.
struct Sampling {
    reply: oneshot::Sender<Result<Vec<f32>, String>>,
    buf: Vec<f32>,
    endpointer: Endpointer,
    waited: Duration,
    /// Request id once the audio was sent.
    embed: Option<u64>,
}

struct Item {
    request: u64,
    text: String,
    sent: bool,
}

struct Utt {
    id: u64,
    items: VecDeque<Item>,
    started: bool,
    /// Estimated end of the audio queued for this utterance.
    deadline: Instant,
}

struct Engine {
    cfg: VoiceConfig,
    backend: Box<dyn AudioBackend>,
    events: mpsc::Sender<VoiceEvent>,
    stt: Option<WorkerHandle>,
    tts: Option<WorkerHandle>,
    stt_ready: bool,
    tts_ready: bool,
    stt_fatal: bool,
    tts_fatal: bool,
    /// `pando-stt` has the speaker model loaded.
    speaker_ready: bool,
    /// A `LoadSpeaker` is waiting for its answer.
    speaker_loading: bool,
    /// Why speaker checks are unavailable.
    speaker_why: String,
    /// Protocol version of the current `pando-stt` (0 = not ready).
    stt_version: u16,
    sample: Option<Sampling>,
    next_id: u64,
    audio_tx: mpsc::UnboundedSender<Audio>,
    listen: Option<Listen>,
    guard: Guard,
    mic_open: bool,
    /// Bumped each time the microphone opens: late frames of an older capture are dropped.
    session: u64,
    pending_final: Option<u64>,
    /// `pending_final` starts with the wake phrase.
    strip_final: bool,
    /// See [`ECHO_TAIL`].
    deaf_until: Instant,
    mic_meter: LevelMeter,
    mic_last: Option<Instant>,
    utts: VecDeque<Utt>,
    play_end: Instant,
    speech_meter: LevelMeter,
    level_live: bool,
}

pub(crate) fn start(
    cfg: VoiceConfig,
    backend: Box<dyn AudioBackend>,
    cmds: mpsc::UnboundedReceiver<Cmd>,
    events: mpsc::Sender<VoiceEvent>,
) {
    let (news_tx, news_rx) = mpsc::unbounded_channel();
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let stt_spec = WorkerSpec {
        role: Role::Stt,
        program: cfg.stt_worker.clone(),
        args: cfg.stt_args.clone(),
        load: ToWorker::LoadStt {
            model_path: cfg.stt_model_path().display().to_string(),
        },
        backoff: cfg.backoff,
    };
    let tts_spec = WorkerSpec {
        role: Role::Tts,
        program: cfg.tts_worker.clone(),
        args: cfg.tts_args.clone(),
        load: ToWorker::LoadTts {
            model_dir: cfg.tts_model_dir().display().to_string(),
            voice: cfg.speaker.clone(),
        },
        backoff: cfg.backoff,
    };
    let (stt, stt_join) = spawn_worker(stt_spec, news_tx.clone());
    let (tts, tts_join) = match cfg.speech_server.clone() {
        Some(server) => crate::server::spawn_speech_server(server, cfg.backoff, news_tx),
        None => spawn_worker(tts_spec, news_tx),
    };
    let engine = Engine {
        cfg,
        backend,
        events,
        stt: Some(stt),
        tts: Some(tts),
        stt_ready: false,
        tts_ready: false,
        stt_fatal: false,
        tts_fatal: false,
        speaker_ready: false,
        speaker_loading: false,
        speaker_why: "speech recognition is not ready".into(),
        stt_version: 0,
        sample: None,
        next_id: 1,
        audio_tx,
        listen: None,
        guard: Guard::new(),
        mic_open: false,
        session: 0,
        pending_final: None,
        strip_final: false,
        deaf_until: Instant::now(),
        mic_meter: LevelMeter::default(),
        mic_last: None,
        utts: VecDeque::new(),
        play_end: Instant::now(),
        speech_meter: LevelMeter::new(0.01, 0.99),
        level_live: false,
    };
    tokio::spawn(engine.run(cmds, news_rx, audio_rx, [stt_join, tts_join]));
}

impl Engine {
    async fn run(
        mut self,
        mut cmds: mpsc::UnboundedReceiver<Cmd>,
        mut news: mpsc::UnboundedReceiver<WorkerNews>,
        mut audio: mpsc::UnboundedReceiver<Audio>,
        joins: [tokio::task::JoinHandle<()>; 2],
    ) {
        let mut tick = tokio::time::interval(SPEECH_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ack: Option<oneshot::Sender<()>> = None;
        self.rest_mic();
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None => break,
                    Some(Cmd::Shutdown(tx)) => { ack = Some(tx); break; }
                    Some(Cmd::StartListening(wait)) => self.start_listening(wait).await,
                    Some(Cmd::Tune(t)) => self.tune(t),
                    Some(Cmd::StopListening) => {
                        // Frames captured before the stop belong to the utterance.
                        while let Ok(a) = audio.try_recv() {
                            self.on_audio(a).await;
                        }
                        self.stop_listening().await;
                    }
                    Some(Cmd::Speak { text, utterance }) => self.speak(&text, utterance),
                    Some(Cmd::StopSpeaking) => self.stop_speaking().await,
                    Some(Cmd::Sample(reply)) => self.start_sample(reply),
                    Some(Cmd::ReloadSpeaker) => {
                        if self.stt_ready && !self.speaker_loading {
                            self.load_speaker(self.stt_version).await;
                        }
                    }
                },
                Some(n) = news.recv() => self.on_news(n).await,
                Some(a) = audio.recv() => self.on_audio(a).await,
                _ = tick.tick() => self.on_tick().await,
            }
        }
        self.backend.stop_capture();
        self.backend.stop_playback();
        // Dropping the handles makes each supervisor send `Shutdown` and reap its process.
        self.stt = None;
        self.tts = None;
        for j in joins {
            let _ = tokio::time::timeout(Duration::from_secs(3), j).await;
        }
        if let Some(tx) = ack {
            let _ = tx.send(());
        }
    }

    /// Important events wait for room in the channel (the future does not borrow `self`, so
    /// the engine future stays `Send` with a non-`Sync` backend).
    fn emit(&self, ev: VoiceEvent) -> impl Future<Output = ()> + Send + 'static {
        let tx = self.events.clone();
        async move {
            let _ = tx.send(ev).await;
        }
    }

    /// Level events are dropped rather than stalling the engine when the consumer lags.
    fn emit_level(&self, ev: VoiceEvent) {
        let _ = self.events.try_send(ev);
    }

    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    // ---- workers ----------------------------------------------------------------------

    async fn on_news(&mut self, n: WorkerNews) {
        match n {
            WorkerNews::Ready(role, version) => {
                match role {
                    Role::Stt => {
                        self.stt_ready = true;
                        self.flush_listen(false);
                        self.load_speaker(version).await;
                    }
                    Role::Tts => {
                        self.tts_ready = true;
                        self.send_pending_synth();
                    }
                }
                if self.stt_ready && self.tts_ready {
                    self.emit(VoiceEvent::Ready).await;
                }
            }
            WorkerNews::Down {
                role,
                reason,
                fatal,
            } => {
                match role {
                    Role::Stt => {
                        self.stt_ready = false;
                        self.stt_fatal |= fatal;
                        self.speaker_ready = false;
                        self.speaker_loading = false;
                        self.speaker_why = "speech recognition stopped".into();
                        if let Some(sm) = self.sample.take() {
                            let _ = sm.reply.send(Err("speech recognition stopped".into()));
                        }
                        self.guard.reset();
                        if fatal && self.listen.is_none() {
                            self.rest_mic();
                        }
                        if self.pending_final.take().is_some() {
                            self.emit(VoiceEvent::Error(
                                "speech recognition stopped before the transcript".into(),
                            ))
                            .await;
                        }
                    }
                    Role::Tts => {
                        self.tts_ready = false;
                        self.tts_fatal |= fatal;
                        // Re-synthesise outstanding sentences on the next incarnation.
                        for u in &mut self.utts {
                            for it in &mut u.items {
                                it.sent = false;
                            }
                        }
                    }
                }
                self.emit(VoiceEvent::WorkerDown {
                    role,
                    reason,
                    fatal,
                })
                .await;
                if role == Role::Tts && fatal {
                    self.finish_all().await;
                }
            }
            WorkerNews::Msg(Role::Stt, m) => self.on_stt(m).await,
            WorkerNews::Msg(Role::Tts, m) => self.on_tts(m).await,
        }
    }

    /// Loads the speaker model once `pando-stt` is ready, when it speaks v3.
    async fn load_speaker(&mut self, version: u16) {
        self.stt_version = version;
        self.speaker_ready = false;
        let why = match self.cfg.speaker_model.as_ref() {
            None => Some("no speaker model configured".to_owned()),
            Some(_) if version < SPEAKER_VERSION => Some(format!(
                "pando-stt speaks protocol v{version}; speaker checks need v{SPEAKER_VERSION}"
            )),
            Some(p) if !p.is_file() => Some(format!("speaker model not found: {}", p.display())),
            Some(_) => None,
        };
        if let Some(why) = why {
            self.speaker_why.clone_from(&why);
            self.emit(VoiceEvent::Speaker(Err(why))).await;
            return;
        }
        if let (Some(stt), Some(p)) = (self.stt.as_ref(), self.cfg.speaker_model.as_ref()) {
            self.speaker_loading = true;
            self.speaker_why = "speaker model loading".into();
            stt.send(ToWorker::LoadSpeaker {
                model_path: p.display().to_string(),
            });
        }
    }

    async fn on_stt(&mut self, m: FromWorker) {
        match m {
            FromWorker::SpeakerReady { dim } => {
                tracing::info!(dim, "speaker model loaded");
                self.speaker_loading = false;
                self.speaker_ready = true;
                self.speaker_why.clear();
                self.emit(VoiceEvent::Speaker(Ok(()))).await;
            }
            FromWorker::Error {
                id: None, message, ..
            } if self.speaker_loading => {
                self.speaker_loading = false;
                self.speaker_why = format!("speaker model: {message}");
                self.emit(VoiceEvent::Speaker(Err(self.speaker_why.clone())))
                    .await;
            }
            FromWorker::Embedding { id, vector } if self.sampling(id) => {
                if let Some(sm) = self.sample.take() {
                    let _ = sm.reply.send(Ok(vector));
                }
                self.rest_mic();
            }
            FromWorker::Error {
                id: Some(id),
                message,
                ..
            } if self.sampling(id) => {
                if let Some(sm) = self.sample.take() {
                    let _ = sm.reply.send(Err(format!("speaker embedding: {message}")));
                }
                self.rest_mic();
            }
            FromWorker::Embedding { id, vector } if self.guard.embed == Some(id) => {
                let gate = self.cfg.tuning.speaker.as_ref();
                self.guard.score = Some(gate.and_then(|g| similarity(&g.voiceprint, &vector)));
                self.decide_check().await;
            }
            FromWorker::Error {
                id: Some(id),
                message,
                ..
            } if self.guard.embed == Some(id) => {
                tracing::debug!("speaker check: {message}");
                self.guard.score = Some(None);
                self.decide_check().await;
            }
            FromWorker::Partial { id, text } => {
                let live = self.listen.as_ref().map(|l| l.id) == Some(id)
                    || self.pending_final == Some(id);
                if live {
                    self.emit(VoiceEvent::Partial(text)).await;
                }
            }
            FromWorker::Transcript { id, text, .. } if self.pending_final == Some(id) => {
                self.pending_final = None;
                let mut text = text.trim();
                if self.strip_final {
                    text = wake::strip_wake(text, &self.cfg.tuning.wake_phrases);
                }
                self.emit(VoiceEvent::Final(text.to_owned())).await;
            }
            FromWorker::Transcript { id, text, .. } if self.checking(id) => {
                self.guard.text = Some(text);
                self.decide_check().await;
            }
            FromWorker::Error {
                id: Some(id),
                message,
                ..
            } if self.checking(id) => {
                tracing::debug!("wake phrase check: {message}");
                self.guard.reset();
            }
            FromWorker::Error {
                id: Some(id),
                message,
                ..
            } if self.pending_final == Some(id)
                || self.listen.as_ref().map(|l| l.id) == Some(id) =>
            {
                if self.pending_final == Some(id) {
                    self.pending_final = None;
                }
                self.emit(VoiceEvent::Error(format!("speech recognition: {message}")))
                    .await;
            }
            other => tracing::debug!("stt: {other:?}"),
        }
    }

    // ---- listening --------------------------------------------------------------------

    fn open_mic(&mut self) -> Result<(), String> {
        if self.mic_open {
            return Ok(());
        }
        self.session += 1;
        let session = self.session;
        let tx = self.audio_tx.clone();
        let etx = self.audio_tx.clone();
        self.backend.start_capture(
            Box::new(move |f| {
                let _ = tx.send(Audio::Frame(session, f.to_vec()));
            }),
            Box::new(move |e| {
                let _ = etx.send(Audio::MicError(e));
            }),
        )?;
        self.mic_open = true;
        Ok(())
    }

    /// Nobody is being listened to: wait for a wake phrase, or close the microphone.
    fn rest_mic(&mut self) {
        self.guard.reset();
        if self.sample.is_some() {
            return;
        }
        if (self.cfg.tuning.wake_phrases.is_empty() && self.cfg.tuning.commands.is_empty())
            || self.stt_fatal
        {
            if self.mic_open {
                self.backend.stop_capture();
                self.mic_open = false;
            }
        } else if let Err(e) = self.open_mic() {
            tracing::warn!("wake phrase: microphone: {e}");
        }
    }

    fn tune(&mut self, t: Tuning) {
        self.cfg.tuning = t;
        if self.listen.is_none() {
            self.rest_mic();
        }
    }

    async fn start_listening(&mut self, patience: Option<Duration>) {
        if self.listen.is_some() {
            return;
        }
        if self.sample.is_some() {
            self.emit(VoiceEvent::Error("recording a voice sample".into()))
                .await;
            return;
        }
        if self.stt_fatal {
            self.emit(VoiceEvent::Error(
                "speech recognition is not available".into(),
            ))
            .await;
            return;
        }
        if let Err(e) = self.open_mic() {
            self.emit(VoiceEvent::Error(format!("microphone: {e}")))
                .await;
            return;
        }
        self.mic_last = None;
        let id = self.id();
        self.listen = Some(Listen {
            id,
            buf: Vec::new(),
            endpointer: self.guard.vad.rearmed(self.cfg.tuning.end_of_speech),
            patience,
            waited: Duration::ZERO,
            strip_wake: false,
        });
        self.guard.reset();
    }

    async fn on_audio(&mut self, a: Audio) {
        match a {
            Audio::MicError(e) => {
                if self.listen.is_some() {
                    self.emit(VoiceEvent::Error(format!("microphone: {e}")))
                        .await;
                }
            }
            Audio::Frame(session, frame) => {
                if session != self.session || !self.mic_open {
                    return;
                }
                if self.sample.is_some() {
                    self.on_sample_frame(&frame);
                } else if self.listen.is_some() {
                    self.on_listen_frame(&frame).await;
                } else {
                    self.on_guard_frame(&frame);
                }
            }
        }
    }

    async fn on_listen_frame(&mut self, frame: &[f32]) {
        let now = Instant::now();
        let Some(l) = self.listen.as_mut() else {
            return;
        };
        if l.patience.is_some() && now < self.deaf_until {
            return;
        }
        let ended = l.endpointer.frame(frame);
        l.buf.extend_from_slice(frame);
        if let Some(patience) = l.patience {
            if l.endpointer.heard() {
                l.patience = None;
            } else {
                // Silence is not sent: recognisers invent words in it.
                keep_last(&mut l.buf, PREROLL_SAMPLES);
                l.waited += Duration::from_secs_f64(frame.len() as f64 / 16_000.0);
                if l.waited >= patience {
                    self.listen = None;
                    self.rest_mic();
                    self.emit_level(VoiceEvent::MicLevel(0.0));
                    self.emit(VoiceEvent::NoSpeech).await;
                    return;
                }
            }
        }
        let level = self.mic_meter.update(audio::rms(frame));
        self.flush_listen(false);
        if self
            .mic_last
            .is_none_or(|t| now.duration_since(t) >= MIC_LEVEL_EVERY)
        {
            self.mic_last = Some(now);
            self.emit_level(VoiceEvent::MicLevel(level));
        }
        if ended {
            self.emit(VoiceEvent::EndOfSpeech).await;
        }
    }

    // ---- wake phrase ------------------------------------------------------------------

    fn checking(&self, id: u64) -> bool {
        self.guard.check.is_some_and(|(c, _)| c == id)
    }

    fn on_guard_frame(&mut self, frame: &[f32]) {
        let speaking = !self.utts.is_empty() || Instant::now() < self.deaf_until;
        if speaking || !self.stt_ready || self.pending_final.is_some() {
            self.guard.buf.clear();
            self.guard.reset();
            return;
        }
        let g = &mut self.guard;
        let ended = g.vad.frame(frame);
        g.buf.extend_from_slice(frame);
        if g.check.is_some() {
            return;
        }
        if g.rejected || !g.vad.heard() {
            keep_last(&mut g.buf, PREROLL_SAMPLES);
            if ended {
                g.reset();
            }
            return;
        }
        if ended || g.buf.len() >= WAKE_SAMPLES {
            let sent = g.buf.len().min(WAKE_SAMPLES);
            let pcm = g.buf[..sent].to_vec();
            let id = self.id();
            self.guard.check = Some((id, sent));
            if self.cfg.tuning.speaker.is_some() {
                if self.speaker_ready {
                    let eid = self.id();
                    self.guard.embed = Some(eid);
                    if let Some(stt) = self.stt.as_ref() {
                        stt.send(ToWorker::Embed {
                            id: eid,
                            pcm: pcm.clone(),
                        });
                    }
                } else {
                    self.guard.score = Some(None);
                }
            }
            if let Some(stt) = self.stt.as_ref() {
                stt.send(ToWorker::Transcribe {
                    id,
                    pcm,
                    lang: Some(self.cfg.language.clone()),
                    keywords: check_keywords(&self.cfg.tuning),
                    word_ts: false,
                });
            }
        }
    }

    /// Acts on a checked utterance once its transcript (and, with a speaker gate, its
    /// embedding) are in.
    async fn decide_check(&mut self) {
        let gated = self.cfg.tuning.speaker.is_some();
        if self.guard.text.is_none() || (gated && self.guard.score.is_none()) {
            return;
        }
        let text = self.guard.text.take().unwrap_or_default();
        let score = self.guard.score.take().flatten();
        self.guard.embed = None;
        self.on_wake_check(&text, score).await;
    }

    /// `true` when `score` passes the speaker gate (always without one).
    fn voice_ok(&self, score: Option<f32>) -> bool {
        match self.cfg.tuning.speaker.as_ref() {
            None => true,
            Some(g) => score.is_some_and(|s| s >= g.threshold),
        }
    }

    async fn on_wake_check(&mut self, text: &str, score: Option<f32>) {
        let Some((_, sent)) = self.guard.check.take() else {
            return;
        };
        let command = (sent < WAKE_SAMPLES)
            .then(|| wake::match_command(text, &self.cfg.tuning.commands))
            .flatten();
        let heard =
            command.is_some() || wake::match_wake(text, &self.cfg.tuning.wake_phrases).is_some();
        if heard && !self.voice_ok(score) {
            tracing::info!(?score, why = %self.speaker_why, "voice not recognised: {text}");
            if self.guard.vad.ended() {
                self.guard.reset();
            } else {
                self.guard.rejected = true;
            }
            self.emit(VoiceEvent::NotRecognised {
                text: text.to_owned(),
                score,
            })
            .await;
            return;
        }
        if let Some(cmd) = command {
            tracing::info!(command = %cmd, "command phrase heard");
            let cmd = cmd.clone();
            self.guard.buf.clear();
            self.guard.reset();
            self.emit(VoiceEvent::Command(cmd)).await;
            return;
        }
        let Some(rest) = wake::match_wake(text, &self.cfg.tuning.wake_phrases) else {
            if self.guard.vad.ended() {
                self.guard.reset();
            } else {
                self.guard.rejected = true;
            }
            return;
        };
        tracing::info!("wake phrase heard");
        // The phrase alone, then a pause: only what comes after it matters. Otherwise the
        // request is in the same breath: keep all the audio and remove the phrase later.
        let alone = rest.is_empty() && sent < WAKE_SAMPLES;
        let mut buf = std::mem::take(&mut self.guard.buf);
        if alone {
            buf.drain(..sent);
        }
        let mut endpointer = self.guard.vad.rearmed(self.cfg.tuning.end_of_speech);
        let mut ended = false;
        for f in buf.chunks(FRAME_SAMPLES) {
            ended |= endpointer.frame(f);
        }
        let id = self.id();
        self.mic_last = None;
        self.listen = Some(Listen {
            id,
            buf,
            patience: (!endpointer.heard()).then_some(WAKE_PATIENCE),
            endpointer,
            waited: Duration::ZERO,
            strip_wake: !alone,
        });
        self.guard.reset();
        self.emit(VoiceEvent::Wake).await;
        if ended {
            self.emit(VoiceEvent::EndOfSpeech).await;
        }
    }

    // ---- voice samples ------------------------------------------------------------------

    fn sampling(&self, id: u64) -> bool {
        self.sample.as_ref().and_then(|s| s.embed) == Some(id)
    }

    fn start_sample(&mut self, reply: oneshot::Sender<Result<Vec<f32>, String>>) {
        let busy = if !self.speaker_ready {
            Some(format!("speaker check unavailable: {}", self.speaker_why))
        } else if self.sample.is_some() {
            Some("already recording a voice sample".to_owned())
        } else if self.listen.is_some() || self.pending_final.is_some() {
            Some("Pal is listening".to_owned())
        } else if !self.utts.is_empty() {
            Some("Pal is speaking".to_owned())
        } else {
            None
        };
        if let Some(why) = busy {
            let _ = reply.send(Err(why));
            return;
        }
        if let Err(e) = self.open_mic() {
            let _ = reply.send(Err(format!("microphone: {e}")));
            return;
        }
        self.guard.reset();
        self.sample = Some(Sampling {
            reply,
            buf: Vec::new(),
            endpointer: self.guard.vad.rearmed(self.cfg.tuning.end_of_speech),
            waited: Duration::ZERO,
            embed: None,
        });
    }

    fn on_sample_frame(&mut self, frame: &[f32]) {
        let Some(sm) = self.sample.as_mut() else {
            return;
        };
        if sm.embed.is_some() {
            return;
        }
        let ended = sm.endpointer.frame(frame);
        sm.buf.extend_from_slice(frame);
        if !sm.endpointer.heard() {
            keep_last(&mut sm.buf, PREROLL_SAMPLES);
            sm.waited += Duration::from_secs_f64(frame.len() as f64 / 16_000.0);
            if sm.waited >= SAMPLE_PATIENCE
                && let Some(sm) = self.sample.take()
            {
                let _ = sm.reply.send(Err("no speech heard".into()));
                self.rest_mic();
            }
            return;
        }
        if !(ended || sm.buf.len() >= SAMPLE_MAX_SAMPLES) {
            return;
        }
        if ended {
            // Drop the closing silence: it carries no voice.
            let silence = (self.cfg.tuning.end_of_speech.as_secs_f64() * 16_000.0) as usize;
            let keep = sm.buf.len().saturating_sub(silence);
            sm.buf.truncate(keep);
        }
        if sm.buf.len() < SAMPLE_MIN_SAMPLES {
            if let Some(sm) = self.sample.take() {
                let _ = sm
                    .reply
                    .send(Err("too short: say the whole sentence".into()));
            }
            self.rest_mic();
            return;
        }
        let pcm = std::mem::take(&mut sm.buf);
        let id = self.next_id;
        self.next_id += 1;
        if let Some(sm) = self.sample.as_mut() {
            sm.embed = Some(id);
        }
        if let Some(stt) = self.stt.as_ref() {
            stt.send(ToWorker::Embed { id, pcm });
        }
    }

    /// Send buffered audio as `StreamChunk`s (all of it when `all`).
    fn flush_listen(&mut self, all: bool) {
        if !self.stt_ready {
            return;
        }
        let (Some(l), Some(stt)) = (self.listen.as_mut(), self.stt.as_ref()) else {
            return;
        };
        let full = l.buf.len() >= STREAM_CHUNK_SAMPLES;
        if (all && !l.buf.is_empty()) || full {
            stt.send(ToWorker::StreamChunk {
                id: l.id,
                pcm: std::mem::take(&mut l.buf),
                lang: Some(self.cfg.language.clone()),
                keywords: self.cfg.tuning.keywords.clone(),
            });
        }
    }

    async fn stop_listening(&mut self) {
        if self.listen.is_none() {
            return;
        }
        self.emit_level(VoiceEvent::MicLevel(0.0));
        if self.listen.as_ref().is_some_and(|l| l.patience.is_some()) {
            // Nobody has spoken yet: recognisers invent words in silence.
            self.listen = None;
            self.rest_mic();
            self.emit(VoiceEvent::NoSpeech).await;
            return;
        }
        if !self.stt_ready {
            self.listen = None;
            self.rest_mic();
            self.emit(VoiceEvent::Error(
                "speech recognition is not available".into(),
            ))
            .await;
            return;
        }
        self.flush_listen(true);
        if let (Some(l), Some(stt)) = (self.listen.take(), self.stt.as_ref()) {
            stt.send(ToWorker::StreamStop { id: l.id });
            self.pending_final = Some(l.id);
            self.strip_final = l.strip_wake;
        }
        self.rest_mic();
    }

    // ---- speaking ---------------------------------------------------------------------

    fn speak(&mut self, text: &str, utterance: u64) {
        let lang = speech::Lang::from_code(&self.cfg.language);
        let spoken = speech::normalize(text, lang);
        let pieces: Vec<String> = speech::segments(&spoken)
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| s.chars().any(char::is_alphanumeric))
            .collect();
        let append = self.utts.back().is_some_and(|u| u.id == utterance);
        if !append {
            self.utts.push_back(Utt {
                id: utterance,
                items: VecDeque::new(),
                started: false,
                deadline: Instant::now(),
            });
        }
        if let Some(u) = self.utts.back_mut() {
            u.items.extend(pieces.into_iter().map(|text| Item {
                request: 0,
                text,
                sent: false,
            }));
        }
        self.send_pending_synth();
    }

    fn send_pending_synth(&mut self) {
        if !self.tts_ready {
            return;
        }
        let Some(tts) = self.tts.as_ref() else { return };
        let mut next = self.next_id;
        for u in &mut self.utts {
            for it in u.items.iter_mut().filter(|it| !it.sent) {
                // A fresh id each time: PCM from an older incarnation must never match.
                it.request = next;
                next += 1;
                it.sent = true;
                tts.send(ToWorker::Synth {
                    id: it.request,
                    text: it.text.clone(),
                    voice: self.cfg.speaker.clone(),
                    lang: Some(self.cfg.language.clone()),
                    speed: self.cfg.speed,
                });
            }
        }
        self.next_id = next;
    }

    fn find(&mut self, request: u64) -> Option<(usize, usize)> {
        self.utts.iter().enumerate().find_map(|(ui, u)| {
            u.items
                .iter()
                .position(|it| it.request == request && it.sent)
                .map(|ii| (ui, ii))
        })
    }

    async fn on_tts(&mut self, m: FromWorker) {
        match m {
            FromWorker::Pcm {
                id,
                sample_rate,
                samples,
            } => {
                let Some((ui, _)) = self.find(id) else { return };
                if samples.is_empty() || sample_rate == 0 {
                    return;
                }
                let now = Instant::now();
                let dur = Duration::from_secs_f64(samples.len() as f64 / f64::from(sample_rate));
                self.play_end = self.play_end.max(now) + dur;
                self.backend.play(samples, sample_rate);
                let mut started = None;
                if let Some(u) = self.utts.get_mut(ui) {
                    u.deadline = self.play_end;
                    if !u.started {
                        u.started = true;
                        started = Some(u.id);
                    }
                }
                if let Some(u) = started {
                    self.emit(VoiceEvent::SpeakingStarted(u)).await;
                }
            }
            FromWorker::SynthDone { id } => self.item_done(id),
            FromWorker::Error {
                id: Some(id),
                code,
                message,
            } => {
                if self.find(id).is_some() {
                    self.item_done(id);
                    if code != ErrorCode::Cancelled {
                        self.emit(VoiceEvent::Error(format!("speech synthesis: {message}")))
                            .await;
                    }
                }
            }
            other => tracing::debug!("tts: {other:?}"),
        }
    }

    fn item_done(&mut self, request: u64) {
        if let Some((ui, ii)) = self.find(request)
            && let Some(u) = self.utts.get_mut(ui)
        {
            u.items.remove(ii);
        }
    }

    async fn stop_speaking(&mut self) {
        if let Some(tts) = self.tts.as_ref() {
            for u in &self.utts {
                for it in u.items.iter().filter(|it| it.sent) {
                    tts.send(ToWorker::Cancel { id: it.request });
                }
            }
        }
        self.backend.stop_playback();
        self.play_end = Instant::now();
        if !self.utts.is_empty() {
            self.deaf_until = self.play_end + ECHO_TAIL;
        }
        self.finish_all().await;
    }

    async fn finish_all(&mut self) {
        let done: Vec<u64> = self.utts.drain(..).map(|u| u.id).collect();
        for u in done {
            self.emit(VoiceEvent::SpeakingFinished(u)).await;
        }
        if self.level_live {
            self.level_live = false;
            self.emit_level(VoiceEvent::SpeechLevel(0.0));
        }
    }

    async fn on_tick(&mut self) {
        let now = Instant::now();
        // Finish utterances in order once their audio has played.
        while let Some(u) = self.utts.front() {
            let synthesised = u.items.is_empty();
            let past = now >= u.deadline;
            let drained = past && (!self.backend.is_playing() || now >= u.deadline + FINISH_SLACK);
            // A later utterance already queued audio: this one ends at its own deadline.
            let overtaken = past && self.utts.get(1).is_some_and(|n| n.started);
            if !(synthesised && (drained || overtaken)) {
                break;
            }
            let id = u.id;
            self.utts.pop_front();
            self.deaf_until = now + ECHO_TAIL;
            self.emit(VoiceEvent::SpeakingFinished(id)).await;
        }
        let speaking = self.utts.iter().any(|u| u.started);
        if speaking {
            let level = self.speech_meter.update(self.backend.output_rms());
            self.level_live = true;
            self.emit_level(VoiceEvent::SpeechLevel(level));
        } else if self.level_live {
            self.level_live = false;
            self.emit_level(VoiceEvent::SpeechLevel(0.0));
        }
    }
}

/// Biasing keywords for the guard's check: the wake phrases and the command phrases.
fn check_keywords(t: &Tuning) -> Vec<String> {
    let mut out = wake::keywords(&t.wake_phrases);
    for c in &t.commands {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}
