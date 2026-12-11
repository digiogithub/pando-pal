//! The voice engine task: owns the audio backend and both worker supervisors.
//!
//! Message flow (mirrors pando-assistant `app/src/voice/service.rs`, push-to-talk path):
//! - listening: capture frames are buffered and sent as `StreamChunk { id, pcm, lang,
//!   keywords }` every 750 ms (12 000 samples); `Partial { id }` answers become
//!   [`VoiceEvent::Partial`]. Stop sends the unsent tail as a last `StreamChunk` and then
//!   `StreamStop { id }`, answered with `Transcript { id }` = [`VoiceEvent::Final`].
//! - speaking: each sentence becomes `Synth { id, text, voice, lang, speed }`, answered with
//!   `Pcm { id, sample_rate, samples }` chunks and `SynthDone { id }`. Stop sends `Cancel`
//!   for every outstanding id and silences playback; late PCM of cancelled ids is dropped.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use audio::LevelMeter;
use tokio::sync::{mpsc, oneshot};
use voice_proto::{ErrorCode, FromWorker, Role, ToWorker};

use crate::backend::AudioBackend;
use crate::vad::Endpointer;
use crate::worker::{WorkerHandle, WorkerNews, WorkerSpec, spawn_worker};
use crate::{Cmd, VoiceConfig, VoiceEvent};

/// Samples buffered before a streaming chunk is sent (750 ms at 16 kHz), as pando-assistant.
const STREAM_CHUNK_SAMPLES: usize = 12_000;
/// Minimum interval between `MicLevel` events.
const MIC_LEVEL_EVERY: Duration = Duration::from_millis(40);
/// Speech level tick (~30 Hz).
const SPEECH_TICK: Duration = Duration::from_millis(33);
/// An utterance is considered finished this long after its estimated end even if the device
/// still reports audio (a stuck backend must not keep the character talking forever).
const FINISH_SLACK: Duration = Duration::from_secs(2);

enum Audio {
    Frame(u64, Vec<f32>),
    MicError(String),
}

struct Listen {
    id: u64,
    session: u64,
    /// Audio not yet sent to STT.
    buf: Vec<f32>,
    endpointer: Endpointer,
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
    next_id: u64,
    audio_tx: mpsc::UnboundedSender<Audio>,
    listen: Option<Listen>,
    session: u64,
    pending_final: Option<u64>,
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
    let (tts, tts_join) = spawn_worker(tts_spec, news_tx);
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
        next_id: 1,
        audio_tx,
        listen: None,
        session: 0,
        pending_final: None,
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
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None => break,
                    Some(Cmd::Shutdown(tx)) => { ack = Some(tx); break; }
                    Some(Cmd::StartListening) => self.start_listening().await,
                    Some(Cmd::StopListening) => {
                        // Frames captured before the stop belong to the utterance.
                        while let Ok(a) = audio.try_recv() {
                            self.on_audio(a).await;
                        }
                        self.stop_listening().await;
                    }
                    Some(Cmd::Speak { text, utterance }) => self.speak(&text, utterance),
                    Some(Cmd::StopSpeaking) => self.stop_speaking().await,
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
            WorkerNews::Ready(role) => {
                match role {
                    Role::Stt => {
                        self.stt_ready = true;
                        self.flush_listen(false);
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

    async fn on_stt(&mut self, m: FromWorker) {
        match m {
            FromWorker::Partial { id, text } => {
                let live = self.listen.as_ref().map(|l| l.id) == Some(id)
                    || self.pending_final == Some(id);
                if live {
                    self.emit(VoiceEvent::Partial(text)).await;
                }
            }
            FromWorker::Transcript { id, text, .. } if self.pending_final == Some(id) => {
                self.pending_final = None;
                self.emit(VoiceEvent::Final(text.trim().to_owned())).await;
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

    async fn start_listening(&mut self) {
        if self.listen.is_some() {
            return;
        }
        if self.stt_fatal {
            self.emit(VoiceEvent::Error(
                "speech recognition is not available".into(),
            ))
            .await;
            return;
        }
        self.session += 1;
        let session = self.session;
        let tx = self.audio_tx.clone();
        let etx = self.audio_tx.clone();
        let res = self.backend.start_capture(
            Box::new(move |f| {
                let _ = tx.send(Audio::Frame(session, f.to_vec()));
            }),
            Box::new(move |e| {
                let _ = etx.send(Audio::MicError(e));
            }),
        );
        if let Err(e) = res {
            self.emit(VoiceEvent::Error(format!("microphone: {e}")))
                .await;
            return;
        }
        self.mic_last = None;
        let id = self.id();
        self.listen = Some(Listen {
            id,
            session,
            buf: Vec::new(),
            endpointer: Endpointer::new(self.cfg.end_of_speech),
        });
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
                let Some(l) = self.listen.as_mut() else {
                    return;
                };
                if l.session != session {
                    return;
                }
                let ended = l.endpointer.frame(&frame);
                l.buf.extend_from_slice(&frame);
                let level = self.mic_meter.update(audio::rms(&frame));
                self.flush_listen(false);
                let now = Instant::now();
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
                keywords: self.cfg.keywords.clone(),
            });
        }
    }

    async fn stop_listening(&mut self) {
        if self.listen.is_none() {
            return;
        }
        self.backend.stop_capture();
        self.emit_level(VoiceEvent::MicLevel(0.0));
        if !self.stt_ready {
            self.listen = None;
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
        }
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
