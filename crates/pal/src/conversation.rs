//! Conversation controller: one turn at a time, from a click (or `pal talk`, the tray, `pal ask`)
//! to the end of the spoken answer (`docs/m2-design.md`, proposal §3.4–3.6).
//!
//! The controller is a synchronous state machine owned by the director task. It consumes
//! [`Event`]s (user actions, voice events, Pando reply events) and returns [`Effect`]s for the
//! daemon to carry out (voice commands, Pando requests, director actions). It never awaits and
//! has no clock of its own (`now` is passed in), so it is unit-tested with plain values. The
//! fast memory ([`pal_memory::Memory`]) is owned here; app launching and the local time go
//! through [`Ports`] so tests can fake them.
//!
//! Phases: `Idle → Listening → Transcribing → (local intent | Thinking) → Speaking → Idle`.
//!
//! - Talk while `Idle` starts listening; Talk while `Listening` (or VAD end of speech) stops
//!   it; the final transcript is resolved locally first (`Memory::resolve`). A confident
//!   intent runs locally; `Unsure` asks System One ([`crate::decision`], phase `Thinking`)
//!   when enabled and runs the intent it confirms; anything else (and every decision that
//!   fails, times out or is below its floor) goes to Pando with the relevant facts and the
//!   app context.
//! - Talk while `Thinking`/`Speaking` is a barge-in: stop speaking, cancel the Pando run, and
//!   listen again (a new turn).
//! - Every sentence is spoken with its own TTS utterance id; the turn ends when Pando is done
//!   and every id has reported `SpeakingFinished`.
//! - Pando offline: short spoken notice, character `Offline`; local intents keep working.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use pal_config::{AgentSettings, Colour, ContextConfig};
use pal_memory::{ForgetOutcome, Intent, Memory, Resolution};
use pal_pando::{AppContext, Approval, Ask, PandoStatus, ReplyEvent};
use pal_voice::{Role, VoiceEvent};
use tokio::sync::oneshot;

use crate::decision::{DecideRequest, DecisionResult, Verdict};
use crate::ipc::{DecisionReport, Latency, Mode, TurnReport};

/// Facts sent with each Pando question.
pub const FACTS_PER_ASK: usize = 5;
/// Longest wait for the final transcript after listening stopped.
pub const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(8);
/// Longest wait for Pando's reply to finish.
pub const THINK_TIMEOUT: Duration = Duration::from_secs(180);
/// Longest wait for playback to finish once nothing else is pending.
pub const SPEAK_TIMEOUT: Duration = Duration::from_secs(120);
/// Safety net on top of the decision task's own hard deadline.
pub const DECIDE_WATCHDOG: Duration = Duration::from_secs(3);
/// How long Pal listens for the confirm phrase after asking for it.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(8);
/// Longest action summary read out when asking for confirmation.
const CONFIRM_SUMMARY_CHARS: usize = 140;
/// Longest tool detail written to the audit log.
const AUDIT_DETAIL_CHARS: usize = 200;
/// Characters of the last transcript kept for `pal status`.
const TRANSCRIPT_CHARS: usize = 120;

/// Spoken notices (Spanish first, v0.1).
pub mod say {
    pub const OFFLINE: &str = "Pando no está disponible ahora mismo.";
    pub const QUESTION: &str = "Pando te ha hecho una pregunta; ábrelo para responder.";
    pub const PANDO_ERROR: &str = "Pando ha tenido un problema con eso.";
    pub const PANDO_SLOW: &str = "Pando está tardando demasiado; lo dejo.";
    pub const REMEMBERED: &str = "Vale, lo recordaré.";
    pub const FORGOTTEN: &str = "Hecho, lo he olvidado.";
    pub const FORGET_AMBIGUOUS: &str = "Hay varias cosas parecidas; dime cuál.";
    pub const FORGET_NOT_FOUND: &str = "No recordaba nada de eso.";
    pub const ALIAS: &str = "Entendido.";
    pub const SHORTCUT: &str = "Atajo guardado.";
    pub const NOT_SAVED: &str = "No he podido guardarlo.";
    pub const NO_MEMORY: &str = "Ahora mismo no puedo recordar cosas.";
    pub const NEW_CONVERSATION: &str = "Vale, empezamos una conversación nueva.";
    pub const NOTHING_TO_REPEAT: &str = "Todavía no he dicho nada.";
    pub const UNMUTED: &str = "Vale, vuelvo a hablar.";
    pub const AGENT_OFF: &str = "Eso necesita permisos que no tengo: activa el modo agente.";
    pub const NEEDS_AGENT: &str = "Eso necesita el modo agente: pídemelo con un clic en el muñeco.";
    pub const CONFIRMED: &str = "Vale, sigo.";
    pub const NOT_CONFIRMED: &str = "No lo hago.";

    /// Asks for the confirm phrase before an action Pando never auto-approves.
    pub fn confirm(summary: &str, phrase: &str) -> String {
        format!("Pando quiere hacer algo delicado: {summary}. Di «{phrase}» para seguir.")
    }
}

/// Tray tooltip notices.
pub mod notice {
    pub const QUESTION: &str = "Pando asked a question: open Pando to answer";
    pub const VOICE_DOWN: &str = "Voice is not available (see `pal status`)";
    pub const MUTED: &str = "Muted: answers are not spoken";
    pub const CONFIRM: &str = "Pando waits for your confirmation: say the confirm phrase";
}

/// Where the conversation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    /// Listening stopped; waiting for the final transcript.
    Transcribing,
    /// Waiting for Pando (or for the first audio of a local answer).
    Thinking,
    Speaking,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Listening => "listening",
            Phase::Transcribing => "transcribing",
            Phase::Thinking => "thinking",
            Phase::Speaking => "speaking",
        }
    }
}

/// Inputs of the controller.
#[derive(Debug)]
pub enum Event {
    /// Click on the character, `pal talk`, tray Talk.
    Talk,
    /// `pal ask`: a turn from text (no STT). `silent`: do not speak. `agent`: an agent turn
    /// when `[agent]` allows it.
    Ask {
        text: String,
        silent: bool,
        agent: bool,
        reply: Option<oneshot::Sender<TurnReport>>,
    },
    /// `pal say`: speak `text` (debug).
    Say {
        text: String,
        reply: Option<oneshot::Sender<TurnReport>>,
    },
    Voice(VoiceEvent),
    /// An event of the Pando reply of `turn`.
    Reply {
        turn: u64,
        ev: ReplyEvent,
    },
    /// The Pando request of `turn` could not be sent.
    AskFailed {
        turn: u64,
        offline: bool,
        error: String,
    },
    Pando(PandoStatus),
    /// The System One decision of `turn` (see [`Effect::Decide`]).
    Decided {
        turn: u64,
        result: DecisionResult,
    },
    /// New System One status label (daemon start, config refresh).
    DecisionStatus(String),
}

/// What the daemon must do, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    StartListening,
    /// Listen for a reply to what was just spoken; give up after this long without speech.
    ListenFor(Duration),
    StopListening,
    /// Speak `text` as TTS utterance `id`.
    Speak {
        text: String,
        id: u64,
    },
    StopSpeaking,
    /// Ask Pando; reply events must come back tagged with `turn`. The daemon fills
    /// `ask.context` (see [`app_context`]).
    Ask {
        turn: u64,
        ask: Ask,
    },
    /// Classify an unsure utterance with System One; answer with [`Event::Decided`] tagged
    /// with `turn` (always, also on failure).
    Decide {
        turn: u64,
        req: DecideRequest,
    },
    /// Cancel the Pando run in flight.
    Cancel,
    /// Start a new Pando session.
    Reset,
    Show,
    Hide,
    Colour(Colour),
    /// Short "didn't get that" reaction of the character.
    React,
    /// Tray tooltip notice (`None` clears it).
    Notice(Option<String>),
    /// Answer a tool approval Pando waits for.
    Permission {
        approval: Approval,
        allow: bool,
    },
    /// One line for the agent audit log (`actions.log`).
    Audit(String),
    /// Presentation mode: send this key to the focused window (the daemon checks the app).
    Key(crate::keys::Key),
}

/// Side effects the controller performs synchronously (faked in tests).
pub trait Ports: Send {
    /// Launches the app called `name` (desktop entry lookup, no shell). Returns the name to
    /// say back, or why it failed.
    fn launch_app(&mut self, name: &str) -> Result<String, String>;
    /// Local wall-clock time `(hour 0..24, minute 0..60)`.
    fn local_time(&self) -> (u32, u32);
    /// An unpredictable number in `0..n` (`n > 0`), for the confirmation challenge.
    fn pick(&mut self, n: usize) -> usize;
}

/// Words added to the confirm phrase (distinct, easy to say and to recognise).
pub const CHALLENGE_WORDS: &[&str] = &[
    "naranja",
    "montaña",
    "ventana",
    "guitarra",
    "tortuga",
    "planeta",
    "caramelo",
    "bicicleta",
    "girasol",
    "castillo",
    "tormenta",
    "elefante",
];

/// The window the user is working in, for Pando's request context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub app_id: String,
    pub title: String,
}

/// Decision Q5: app id always (unless excluded), title only when `send_title`.
pub fn app_context(focus: Option<Focus>, cfg: &ContextConfig) -> Option<AppContext> {
    let f = focus?;
    if f.app_id.is_empty()
        || cfg
            .exclude_apps
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&f.app_id))
    {
        return None;
    }
    let title = (cfg.send_title && !f.title.trim().is_empty()).then_some(f.title);
    Some(AppContext {
        app_id: f.app_id,
        title,
    })
}

/// Per-turn timing marks.
#[derive(Debug, Default)]
struct Marks {
    eos: Option<Instant>,
    start: Option<Instant>,
    first_speak: Option<(u64, Instant)>,
}

/// See the module docs.
pub struct Controller {
    memory: Option<Memory>,
    memory_error: Option<String>,
    ports: Box<dyn Ports>,
    phase: Phase,
    since: Option<Instant>,
    turn: u64,
    next_speak: u64,
    /// TTS utterances of this turn that have not finished.
    outstanding: HashSet<u64>,
    /// Waiting for Pando events in this turn.
    pando_pending: bool,
    /// Waiting for the System One decision of this turn (the utterance).
    decision_pending: Option<DecideRequest>,
    /// Ask System One about unsure utterances (`[decision] enabled`).
    decision_enabled: bool,
    decision_status: String,
    last_decision: Option<String>,
    /// This turn is about Pando being offline (character `Offline`).
    offline_turn: bool,
    silent: bool,
    /// This turn came from the microphone and its answer may be replied to.
    can_follow_up: bool,
    /// This turn started by listening for a reply ([`Effect::ListenFor`]).
    following_up: bool,
    /// How long to listen for a reply after a spoken answer (zero = never).
    follow_up: Duration,
    muted: bool,
    sleeping: bool,
    stt_ok: bool,
    tts_ok: bool,
    voice_status: String,
    pando: PandoStatus,
    report: TurnReport,
    marks: Marks,
    waiter: Option<oneshot::Sender<TurnReport>>,
    last_answer: String,
    last_transcript: String,
    last_latency: Latency,
    /// `[agent]` settings (live).
    agent: AgentSettings,
    /// This turn is an agent turn.
    turn_agent: bool,
    /// Pando waits for the user's confirm phrase for this request.
    awaiting: Option<Approval>,
    /// What the user must say for it (confirm phrase, plus the challenge word).
    expected: String,
    /// Presentation mode: command phrases send keys, answers are not spoken.
    presentation: bool,
}

impl std::fmt::Debug for Controller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Controller")
            .field("phase", &self.phase)
            .field("turn", &self.turn)
            .field("voice", &self.voice_status)
            .field("pando", &self.pando)
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// `memory`: the opened store, or why it is not available (`Err("off")` when disabled).
    pub fn new(memory: Result<Memory, String>, ports: Box<dyn Ports>) -> Self {
        let (memory, memory_error) = match memory {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        Self {
            memory,
            memory_error,
            ports,
            phase: Phase::Idle,
            since: None,
            turn: 0,
            next_speak: 1,
            outstanding: HashSet::new(),
            pando_pending: false,
            decision_pending: None,
            decision_enabled: false,
            decision_status: "off".to_owned(),
            last_decision: None,
            offline_turn: false,
            silent: false,
            can_follow_up: false,
            following_up: false,
            follow_up: Duration::ZERO,
            muted: false,
            sleeping: false,
            stt_ok: false,
            tts_ok: false,
            voice_status: "starting".to_owned(),
            pando: PandoStatus::Connecting,
            report: TurnReport::default(),
            marks: Marks::default(),
            waiter: None,
            last_answer: String::new(),
            last_transcript: String::new(),
            last_latency: Latency::default(),
            agent: AgentSettings::default(),
            turn_agent: false,
            awaiting: None,
            expected: String::new(),
            presentation: false,
        }
    }

    /// Presentation mode on/off (the daemon also tunes the voice engine).
    pub fn set_presentation(&mut self, on: bool) {
        self.presentation = on;
    }

    /// New `[agent]` settings (daemon start, `reload_config`); used from the next turn on.
    pub fn set_agent(&mut self, agent: AgentSettings) {
        self.agent = agent;
    }

    /// `off`, `on (click)` or `on (pal ask --agent only)`, for `pal status`.
    pub fn agent_label(&self) -> String {
        match (self.agent.enabled, self.agent.click) {
            (false, _) => "off".to_owned(),
            (true, true) => "on (click, pal ask --agent)".to_owned(),
            (true, false) => "on (pal ask --agent)".to_owned(),
        }
    }

    // --- queries ----------------------------------------------------------------------------

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The character activity for the director (see the merge rule in `director.rs`).
    pub fn mode(&self) -> Mode {
        match self.phase {
            Phase::Idle if self.sleeping => Mode::Sleeping,
            Phase::Idle if pando_down(&self.pando) => Mode::Offline,
            Phase::Idle => Mode::Idle,
            Phase::Listening => Mode::Listening,
            _ if self.offline_turn => Mode::Offline,
            Phase::Transcribing | Phase::Thinking => Mode::Thinking,
            Phase::Speaking => Mode::Speaking,
        }
    }

    /// The turn whose Pando events are accepted.
    #[cfg(test)]
    pub fn turn(&self) -> u64 {
        self.turn
    }

    pub fn voice_status(&self) -> &str {
        &self.voice_status
    }

    /// Marks the voice layer as unavailable for good (it could not be started).
    pub fn set_voice_off(&mut self, reason: &str) {
        self.stt_ok = false;
        self.tts_ok = false;
        self.voice_status = format!("off: {reason}");
    }

    pub fn pando_label(&self) -> String {
        match &self.pando {
            PandoStatus::Connecting => "connecting".to_owned(),
            PandoStatus::Online { version } => format!("online ({version})"),
            PandoStatus::Offline { reason } => format!("offline: {reason}"),
            PandoStatus::Unauthorized => "unauthorized (credentials rejected)".to_owned(),
            PandoStatus::TooOld { min, found } => format!("too old ({found} < {min})"),
        }
    }

    pub fn memory_label(&self) -> String {
        match (&self.memory, &self.memory_error) {
            (Some(m), _) => match (m.list_facts(), m.list_shortcuts()) {
                (Ok(f), Ok(s)) => format!("ok ({} facts, {} shortcuts)", f.len(), s.len()),
                (Err(e), _) | (_, Err(e)) => format!("error: {e}"),
            },
            (None, Some(e)) => e.clone(),
            (None, None) => "off".to_owned(),
        }
    }

    /// Pause or resume the utterance log (`reload_config`); no-op without memory.
    pub fn set_memory_logging(&mut self, enabled: bool) {
        if let Some(m) = self.memory.as_mut() {
            m.set_logging(enabled);
        }
    }

    /// How long to listen for a reply after a spoken answer (zero = never).
    pub fn set_follow_up(&mut self, wait: Duration) {
        self.follow_up = wait;
    }

    /// Enables the System One fast path (the daemon passes `[decision] enabled`).
    pub fn set_decision(&mut self, enabled: bool) {
        self.decision_enabled = enabled;
        self.decision_status = if enabled { "starting" } else { "off" }.to_owned();
    }

    /// `pal status` label of the System One fast path.
    pub fn decision_label(&self) -> String {
        match &self.last_decision {
            Some(last) => format!("{}; last: {last}", self.decision_status),
            None => self.decision_status.clone(),
        }
    }

    pub fn last_transcript(&self) -> &str {
        &self.last_transcript
    }

    pub fn last_latency(&self) -> Latency {
        self.last_latency
    }

    // --- inputs -----------------------------------------------------------------------------

    /// Feeds one event; returns the effects to carry out, in order.
    pub fn handle(&mut self, ev: Event, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        match ev {
            Event::Talk => self.talk(now, &mut fx),
            Event::Ask {
                text,
                silent,
                agent,
                reply,
            } => {
                self.interrupt(now, &mut fx);
                self.begin_turn(now, &mut fx);
                self.waiter = reply;
                self.silent = silent;
                if agent && !self.agent.enabled {
                    tracing::warn!("agent turn asked while [agent] is off: chat turn");
                }
                self.set_turn_agent(agent && self.agent.enabled, "ask", &mut fx);
                self.marks.start = Some(now);
                self.process_text(text, now, &mut fx);
            }
            Event::Say { text, reply } => {
                self.interrupt(now, &mut fx);
                self.begin_turn(now, &mut fx);
                self.waiter = reply;
                self.marks.start = Some(now);
                self.report.text = text.clone();
                self.report.route = "say".to_owned();
                if !self.tts_ok {
                    self.report.error = Some(format!("voice {}", self.voice_status));
                } else if self.muted {
                    self.report.error = Some("muted".to_owned());
                }
                self.set_phase(Phase::Thinking, now);
                self.speak(&text, now, &mut fx);
                self.maybe_finish(now, &mut fx);
            }
            Event::Voice(v) => self.on_voice(v, now, &mut fx),
            Event::Reply { turn, ev } => {
                if turn == self.turn && self.pando_pending {
                    self.on_reply(ev, now, &mut fx);
                }
            }
            Event::AskFailed {
                turn,
                offline,
                error,
            } => {
                if turn == self.turn && self.pando_pending {
                    self.pando_pending = false;
                    if offline {
                        self.offline_notice(now, &mut fx);
                    } else {
                        self.report.error = Some(error);
                        self.speak(say::PANDO_ERROR, now, &mut fx);
                    }
                    self.maybe_finish(now, &mut fx);
                }
            }
            Event::Pando(s) => self.pando = s,
            Event::Decided { turn, result } => {
                if turn == self.turn
                    && let Some(req) = self.decision_pending.take()
                {
                    self.on_decided(req, result, now, &mut fx);
                }
            }
            Event::DecisionStatus(s) => self.decision_status = s,
        }
        fx
    }

    /// Watchdog: call about once a second.
    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        let Some(since) = self.since else {
            return fx;
        };
        let age = now.saturating_duration_since(since);
        match self.phase {
            Phase::Thinking if self.decision_pending.is_some() && age >= DECIDE_WATCHDOG => {
                tracing::warn!("no System One decision after {age:?}; asking Pando");
                if let Some(req) = self.decision_pending.take() {
                    self.report.decision = Some(DecisionReport {
                        outcome: "timeout".to_owned(),
                        candidate: crate::decision::intent_key(&req.candidate).to_owned(),
                        ms: ms(now, since),
                        detail: Some("watchdog".to_owned()),
                        ..DecisionReport::default()
                    });
                    self.ask_pando(req.text, now, &mut fx);
                }
                self.maybe_finish(now, &mut fx);
            }
            Phase::Transcribing if age >= TRANSCRIBE_TIMEOUT && self.awaiting.is_some() => {
                tracing::warn!("no transcript of the confirmation after {age:?}");
                self.deny_awaiting("no transcript", now, &mut fx);
            }
            Phase::Transcribing if age >= TRANSCRIBE_TIMEOUT => {
                tracing::warn!("no transcript after {age:?}; giving up");
                self.report.error = Some("no transcript".to_owned());
                fx.push(Effect::React);
                self.finish(now);
            }
            Phase::Thinking | Phase::Speaking if self.pando_pending && age >= THINK_TIMEOUT => {
                tracing::warn!("pando did not finish in {age:?}; cancelling");
                self.pando_pending = false;
                fx.push(Effect::Cancel);
                self.report.error = Some("pando timed out".to_owned());
                self.speak(say::PANDO_SLOW, now, &mut fx);
                self.since = Some(now);
                self.maybe_finish(now, &mut fx);
            }
            Phase::Thinking | Phase::Speaking if !self.pando_pending && age >= SPEAK_TIMEOUT => {
                tracing::warn!("playback did not finish in {age:?}");
                fx.push(Effect::StopSpeaking);
                self.outstanding.clear();
                self.finish(now);
            }
            _ => {}
        }
        fx
    }

    fn set_phase(&mut self, p: Phase, now: Instant) {
        if self.phase != p {
            self.phase = p;
            self.since = Some(now);
        }
    }

    fn talk(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        match self.phase {
            Phase::Idle => self.start_listening(now, fx),
            Phase::Listening => self.stop_listening(now, fx),
            Phase::Transcribing => {}
            Phase::Thinking | Phase::Speaking => {
                tracing::info!("barge-in");
                self.interrupt(now, fx);
                self.start_listening(now, fx);
            }
        }
    }

    /// Sets the mode of the turn that just began; agent turns are logged.
    fn set_turn_agent(&mut self, agent: bool, origin: &str, fx: &mut Vec<Effect>) {
        self.turn_agent = agent;
        self.report.agent = agent;
        if agent {
            fx.push(Effect::Audit(format!(
                "turn {} agent ({origin})",
                self.turn
            )));
        }
    }

    /// A click (or `pal talk`, tray Talk, the hotkey): an agent turn when `[agent]` allows it.
    fn start_listening(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        self.begin_turn(now, fx);
        self.set_turn_agent(self.agent.enabled && self.agent.click, "click", fx);
        if !self.stt_ok {
            tracing::info!(voice = %self.voice_status, "talk: speech recognition unavailable");
            fx.push(Effect::Notice(Some(notice::VOICE_DOWN.to_owned())));
            fx.push(Effect::React);
            return;
        }
        fx.push(Effect::StartListening);
        self.can_follow_up = true;
        self.set_phase(Phase::Listening, now);
    }

    /// The wake phrase was said: the engine is listening already.
    fn on_wake(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        match self.phase {
            Phase::Idle | Phase::Thinking => {
                self.interrupt(now, fx);
                self.begin_turn(now, fx);
                self.can_follow_up = true;
                fx.push(Effect::Show);
                self.set_phase(Phase::Listening, now);
            }
            // A click or a follow-up came first: both sides are listening already.
            Phase::Listening => {}
            // Pal began to speak meanwhile.
            _ => fx.push(Effect::StopListening),
        }
    }

    fn stop_listening(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        self.marks.eos = Some(now);
        fx.push(Effect::StopListening);
        self.set_phase(Phase::Transcribing, now);
    }

    /// Starts a new turn (call from `Idle`).
    fn begin_turn(&mut self, _now: Instant, fx: &mut Vec<Effect>) {
        self.turn += 1;
        self.outstanding.clear();
        self.pando_pending = false;
        self.decision_pending = None;
        self.offline_turn = false;
        self.silent = false;
        self.can_follow_up = false;
        self.following_up = false;
        self.sleeping = false;
        self.report = TurnReport::default();
        self.marks = Marks::default();
        self.turn_agent = false;
        self.awaiting = None;
        fx.push(Effect::Notice(self.muted.then(|| notice::MUTED.to_owned())));
    }

    /// Ends whatever is active (barge-in, `pal ask` while busy). No-op when idle.
    fn interrupt(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        match self.phase {
            Phase::Idle => return,
            Phase::Listening => fx.push(Effect::StopListening),
            Phase::Transcribing => {}
            Phase::Thinking | Phase::Speaking => {
                fx.push(Effect::StopSpeaking);
                if self.pando_pending {
                    fx.push(Effect::Cancel);
                }
            }
        }
        if let Some(a) = self.awaiting.take() {
            fx.push(Effect::Audit(format!(
                "turn {} denied {} (interrupted)",
                self.turn,
                a.summary()
            )));
            fx.push(Effect::Permission {
                approval: a,
                allow: false,
            });
        }
        self.pando_pending = false;
        self.decision_pending = None;
        self.outstanding.clear();
        self.report.interrupted = true;
        self.finish(now);
    }

    fn finish(&mut self, now: Instant) {
        if let Some(start) = self.marks.start {
            self.report.latency.total_ms = Some(ms(now, start));
        }
        if !self.report.answer.trim().is_empty() {
            self.last_answer = self.report.answer.trim().to_owned();
        }
        self.last_latency = self.report.latency;
        self.set_phase(Phase::Idle, now);
        self.since = None;
        self.offline_turn = false;
        self.pando_pending = false;
        self.decision_pending = None;
        let report = std::mem::take(&mut self.report);
        tracing::info!(
            route = %report.route,
            decision = report.decision.as_ref().map_or("-", |d| d.outcome.as_str()),
            interrupted = report.interrupted,
            latency = %report.latency.summary(),
            "turn finished"
        );
        if let Some(w) = self.waiter.take() {
            let _ = w.send(report);
        }
    }

    fn maybe_finish(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        // The confirmation request has been spoken: listen for the answer in the same turn.
        if matches!(self.phase, Phase::Thinking | Phase::Speaking)
            && self.awaiting.is_some()
            && self.outstanding.is_empty()
        {
            fx.push(Effect::ListenFor(CONFIRM_WAIT));
            self.set_phase(Phase::Listening, now);
            return;
        }
        if matches!(self.phase, Phase::Thinking | Phase::Speaking)
            && !self.pando_pending
            && self.decision_pending.is_none()
            && self.outstanding.is_empty()
        {
            let reply = self.phase == Phase::Speaking
                && self.can_follow_up
                && self.report.error.is_none()
                && !self.follow_up.is_zero()
                && self.stt_ok;
            let agent = self.turn_agent;
            self.finish(now);
            if reply {
                self.begin_turn(now, fx);
                // A follow-up keeps the mode of the turn it answers.
                self.set_turn_agent(agent, "follow-up", fx);
                self.can_follow_up = true;
                self.following_up = true;
                fx.push(Effect::ListenFor(self.follow_up));
                self.set_phase(Phase::Listening, now);
            }
        }
    }

    /// Speaks `text` (markdown stripped) unless muted / silent / no TTS. Records it as the
    /// answer of the turn.
    fn speak(&mut self, text: &str, now: Instant, fx: &mut Vec<Effect>) {
        let clean = strip_markdown(text);
        if clean.is_empty() {
            return;
        }
        if self.report.route != "pando" {
            if !self.report.answer.is_empty() {
                self.report.answer.push(' ');
            }
            self.report.answer.push_str(&clean);
        }
        if self.muted || self.silent || self.presentation || !self.tts_ok {
            return;
        }
        let id = self.next_speak;
        self.next_speak += 1;
        self.outstanding.insert(id);
        if self.marks.first_speak.is_none() {
            self.marks.first_speak = Some((id, now));
        }
        fx.push(Effect::Speak { text: clean, id });
    }

    fn process_text(&mut self, text: String, now: Instant, fx: &mut Vec<Effect>) {
        if let Some(a) = self.awaiting.take() {
            let allow = is_confirmation(&text, &self.expected);
            tracing::info!(%text, allow, "confirmation answer");
            fx.push(Effect::Audit(format!(
                "turn {} {} {} (said: {})",
                self.turn,
                if allow { "confirmed" } else { "denied" },
                a.summary(),
                clip(&text, AUDIT_DETAIL_CHARS)
            )));
            fx.push(Effect::Permission { approval: a, allow });
            fx.push(Effect::Notice(None));
            self.set_phase(Phase::Thinking, now);
            self.speak(
                if allow {
                    say::CONFIRMED
                } else {
                    say::NOT_CONFIRMED
                },
                now,
                fx,
            );
            self.maybe_finish(now, fx);
            return;
        }
        let text = text.trim().to_owned();
        self.report.text = text.clone();
        if text.is_empty() {
            self.report.route = "empty".to_owned();
            // Noise after an answer is no reason to react: nobody asked Pal to listen.
            if !self.following_up {
                fx.push(Effect::React);
            }
            self.finish(now);
            return;
        }
        if self.following_up && is_closer(&text) {
            tracing::info!(text = %text, "conversation closed");
            self.report.route = "local:close".to_owned();
            self.finish(now);
            return;
        }
        self.last_transcript = text.chars().take(TRANSCRIPT_CHARS).collect();
        self.set_phase(Phase::Thinking, now);
        let resolution = self
            .memory
            .as_ref()
            .map_or(Resolution::None, |m| m.resolve(&text));
        tracing::info!(text = %text, resolution = ?resolution, "utterance");
        if let Some(m) = self.memory.as_mut()
            && let Err(e) = m.log_utterance(&text, &resolution)
        {
            tracing::warn!("cannot log utterance: {e}");
        }
        match resolution {
            Resolution::Intent { intent, .. } => self.run_local(intent, now, fx),
            Resolution::Unsure { best, confidence } if self.decision_enabled => {
                let req = DecideRequest {
                    text,
                    candidate: best,
                    local_confidence: confidence,
                };
                self.decision_pending = Some(req.clone());
                fx.push(Effect::Decide {
                    turn: self.turn,
                    req,
                });
            }
            Resolution::Unsure { .. } | Resolution::None => self.ask_pando(text, now, fx),
        }
        self.maybe_finish(now, fx);
    }

    /// System One answered (or failed): run the confirmed intent, otherwise ask Pando.
    fn on_decided(
        &mut self,
        req: DecideRequest,
        result: DecisionResult,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        let (choice, p, detail) = match &result.verdict {
            Verdict::Accept { key, p, .. } | Verdict::Reject { key, p, .. } => {
                (Some(key.clone()), Some(*p), None)
            }
            Verdict::Unavailable { detail, .. } => (None, None, Some(detail.clone())),
        };
        tracing::info!(
            text = %req.text,
            candidate = ?req.candidate,
            local = req.local_confidence,
            decision = %result.summary(),
            detail = detail.as_deref().unwrap_or(""),
            "system one"
        );
        self.last_decision = Some(result.summary());
        self.report.latency.decision_ms = Some(result.ms);
        self.report.decision = Some(DecisionReport {
            outcome: result.verdict.outcome().to_owned(),
            candidate: crate::decision::intent_key(&req.candidate).to_owned(),
            choice,
            p,
            ms: result.ms,
            model: result.model.clone(),
            detail,
        });
        match result.verdict {
            Verdict::Accept { intent, .. } => self.run_local(intent, now, fx),
            Verdict::Reject { .. } | Verdict::Unavailable { .. } => {
                self.ask_pando(req.text, now, fx);
            }
        }
        self.maybe_finish(now, fx);
    }

    fn ask_pando(&mut self, text: String, now: Instant, fx: &mut Vec<Effect>) {
        self.report.route = "pando".to_owned();
        if pando_down(&self.pando) {
            self.offline_notice(now, fx);
            return;
        }
        let facts = self
            .memory
            .as_ref()
            .map(|m| m.relevant_facts(&text, FACTS_PER_ASK))
            .unwrap_or_default();
        self.pando_pending = true;
        self.set_phase(Phase::Thinking, now);
        let agent = self.turn_agent;
        fx.push(Effect::Ask {
            turn: self.turn,
            ask: Ask {
                text,
                context: None,
                facts,
                // Filled by the daemon, like the context.
                assistant: String::new(),
                agent,
            },
        });
    }

    fn offline_notice(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        self.offline_turn = true;
        self.report.route = "offline".to_owned();
        self.report.error = Some(format!("pando {}", self.pando_label()));
        self.speak(say::OFFLINE, now, fx);
    }

    fn run_local(&mut self, intent: Intent, now: Instant, fx: &mut Vec<Effect>) {
        self.report.route = format!("local:{}", intent_name(&intent));
        match intent {
            Intent::Show => fx.push(Effect::Show),
            Intent::Hide => fx.push(Effect::Hide),
            Intent::Sleep => self.sleeping = true,
            Intent::SetColour(name) => match name.parse::<Colour>() {
                Ok(c) => fx.push(Effect::Colour(c)),
                Err(_) => self.speak(&format!("No conozco el color {name}."), now, fx),
            },
            Intent::StopTalking => fx.push(Effect::StopSpeaking),
            Intent::Repeat => {
                let text = if self.last_answer.is_empty() {
                    say::NOTHING_TO_REPEAT.to_owned()
                } else {
                    self.last_answer.clone()
                };
                self.speak(&text, now, fx);
            }
            Intent::Mute(true) => {
                self.muted = true;
                fx.push(Effect::StopSpeaking);
                fx.push(Effect::Notice(Some(notice::MUTED.to_owned())));
            }
            Intent::Mute(false) => {
                self.muted = false;
                fx.push(Effect::Notice(None));
                self.speak(say::UNMUTED, now, fx);
            }
            Intent::Time => {
                let (h, m) = self.ports.local_time();
                self.speak(&spanish_time(h, m), now, fx);
            }
            Intent::LaunchApp(name) => match self.ports.launch_app(&name) {
                Ok(shown) => self.speak(&format!("Abriendo {shown}."), now, fx),
                Err(e) => {
                    tracing::info!(app = %name, "launch failed: {e}");
                    self.report.error = Some(e);
                    self.speak(&format!("No encuentro {name}."), now, fx);
                }
            },
            Intent::NewConversation => {
                fx.push(Effect::Reset);
                self.speak(say::NEW_CONVERSATION, now, fx);
            }
            Intent::CannedPrompt(prompt) => self.ask_pando(prompt, now, fx),
            learning @ (Intent::RememberFact(_)
            | Intent::ForgetFact(_)
            | Intent::Alias { .. }
            | Intent::Shortcut { .. }) => {
                let reply = self.learn(&learning);
                self.speak(reply, now, fx);
            }
        }
    }

    /// Applies a learning intent; returns the spoken confirmation.
    fn learn(&mut self, intent: &Intent) -> &'static str {
        let Some(m) = self.memory.as_mut() else {
            return say::NO_MEMORY;
        };
        let res = match intent {
            Intent::ForgetFact(t) => m.forget(t).map(|o| match o {
                ForgetOutcome::Removed(_) => say::FORGOTTEN,
                ForgetOutcome::Ambiguous(_) => say::FORGET_AMBIGUOUS,
                ForgetOutcome::NotFound => say::FORGET_NOT_FOUND,
            }),
            other => m.apply_learning(other).map(|_| match other {
                Intent::Alias { .. } => say::ALIAS,
                Intent::Shortcut { .. } => say::SHORTCUT,
                _ => say::REMEMBERED,
            }),
        };
        res.unwrap_or_else(|e| {
            tracing::warn!("learning failed: {e}");
            self.report.error = Some(e.to_string());
            say::NOT_SAVED
        })
    }

    fn on_reply(&mut self, ev: ReplyEvent, now: Instant, fx: &mut Vec<Effect>) {
        match ev {
            ReplyEvent::Delta(d) => self.report.answer.push_str(&d),
            ReplyEvent::Sentence(s) => {
                if self.report.latency.final_to_first_sentence_ms.is_none()
                    && let Some(start) = self.marks.start
                {
                    self.report.latency.final_to_first_sentence_ms = Some(ms(now, start));
                }
                self.speak(&s, now, fx);
            }
            ReplyEvent::Tool { name, detail } => {
                tracing::info!(tool = %name, %detail, "pando tool call");
                if self.turn_agent {
                    fx.push(Effect::Audit(format!(
                        "turn {} tool {name}: {}",
                        self.turn,
                        clip(&detail, AUDIT_DETAIL_CHARS)
                    )));
                }
                self.report.tools.push(name);
            }
            ReplyEvent::NeedsApproval(a) => self.on_approval(a, now, fx),
            ReplyEvent::Question(q) => {
                tracing::info!(question = %q, "pando asked a question");
                self.pando_pending = false;
                self.can_follow_up = false;
                fx.push(Effect::Notice(Some(notice::QUESTION.to_owned())));
                self.speak(say::QUESTION, now, fx);
            }
            ReplyEvent::Done => self.pando_pending = false,
            ReplyEvent::Error(e) => {
                self.pando_pending = false;
                self.report.error = Some(e);
                self.speak(say::PANDO_ERROR, now, fx);
            }
            ReplyEvent::Offline(reason) => {
                self.pando_pending = false;
                self.pando = PandoStatus::Offline { reason };
                self.offline_notice(now, fx);
            }
        }
        self.maybe_finish(now, fx);
    }

    /// A tool approval reached Pal (ADR 0003). Chat turns deny it; agent turns allow what
    /// Pando would have auto-approved (the request raced the auto-approve switch) and ask
    /// the user's confirm phrase for what Pando never auto-approves.
    fn on_approval(&mut self, a: Approval, now: Instant, fx: &mut Vec<Effect>) {
        tracing::info!(what = %a.summary(), explicit = a.explicit, agent = self.turn_agent, "pando needs approval");
        let turn = self.turn;
        if !self.turn_agent {
            fx.push(Effect::Audit(format!(
                "turn {turn} denied {} (chat turn)",
                a.summary()
            )));
            self.report.error = Some(format!("denied in a chat turn: {}", a.summary()));
            fx.push(Effect::Permission {
                approval: a,
                allow: false,
            });
            let line = if self.agent.enabled && self.agent.click {
                say::NEEDS_AGENT
            } else {
                say::AGENT_OFF
            };
            self.speak(line, now, fx);
            return;
        }
        if !a.explicit {
            fx.push(Effect::Audit(format!(
                "turn {turn} allowed {}",
                a.summary()
            )));
            fx.push(Effect::Permission {
                approval: a,
                allow: true,
            });
            return;
        }
        if self.silent || !self.stt_ok || self.awaiting.is_some() {
            // Nobody can say the confirm phrase (or one is pending already): fail closed.
            fx.push(Effect::Audit(format!(
                "turn {turn} denied {} (cannot confirm)",
                a.summary()
            )));
            self.report.error = Some(format!("needs confirmation: {}", a.summary()));
            fx.push(Effect::Permission {
                approval: a,
                allow: false,
            });
            return;
        }
        let summary = clip(&a.summary(), CONFIRM_SUMMARY_CHARS);
        fx.push(Effect::Audit(format!(
            "turn {turn} asks confirmation {}",
            a.summary()
        )));
        fx.push(Effect::Notice(Some(notice::CONFIRM.to_owned())));
        // A follow-up turn would cancel the run that waits in Pando: the answer is heard in
        // this turn (see `maybe_finish`).
        self.can_follow_up = false;
        self.awaiting = Some(a);
        self.expected = self.agent.confirm_phrase.trim().to_owned();
        if self.agent.challenge {
            let word = CHALLENGE_WORDS[self.ports.pick(CHALLENGE_WORDS.len())];
            self.expected = format!("{} {word}", self.expected);
        }
        self.speak(&say::confirm(&summary, &self.expected), now, fx);
    }

    /// The confirmation never came: deny and keep waiting for Pando.
    fn deny_awaiting(&mut self, why: &str, now: Instant, fx: &mut Vec<Effect>) {
        if let Some(a) = self.awaiting.take() {
            fx.push(Effect::Audit(format!(
                "turn {} denied {} ({why})",
                self.turn,
                a.summary()
            )));
            fx.push(Effect::Permission {
                approval: a,
                allow: false,
            });
            fx.push(Effect::Notice(None));
            self.set_phase(Phase::Thinking, now);
            self.speak(say::NOT_CONFIRMED, now, fx);
            self.maybe_finish(now, fx);
        }
    }

    fn on_voice(&mut self, v: VoiceEvent, now: Instant, fx: &mut Vec<Effect>) {
        match v {
            VoiceEvent::Ready => {
                self.stt_ok = true;
                self.tts_ok = true;
                self.voice_status = "ready".to_owned();
            }
            VoiceEvent::WorkerDown {
                role,
                reason,
                fatal,
            } => {
                let kind = if fatal { "fatal" } else { "down" };
                self.voice_status = format!("{kind}: {role:?} worker: {reason}");
                match role {
                    Role::Stt => {
                        self.stt_ok = false;
                        if matches!(self.phase, Phase::Listening | Phase::Transcribing) {
                            self.report.error = Some(self.voice_status.clone());
                            fx.push(Effect::React);
                            self.finish(now);
                        }
                    }
                    _ => {
                        self.tts_ok = false;
                        self.outstanding.clear();
                        self.maybe_finish(now, fx);
                    }
                }
            }
            VoiceEvent::Final(text) => {
                if self.phase == Phase::Transcribing {
                    if let Some(eos) = self.marks.eos {
                        self.report.latency.eos_to_final_ms = Some(ms(now, eos));
                    }
                    self.marks.start = Some(now);
                    self.process_text(text, now, fx);
                } else {
                    tracing::debug!(%text, "late transcript ignored");
                }
            }
            VoiceEvent::EndOfSpeech => {
                if self.phase == Phase::Listening {
                    self.stop_listening(now, fx);
                }
            }
            VoiceEvent::Wake => self.on_wake(now, fx),
            VoiceEvent::Command(phrase) => match crate::presentation::key_for(&phrase) {
                Some(key) if self.presentation => {
                    tracing::info!(%phrase, key = key.name(), "presentation command");
                    fx.push(Effect::Key(key));
                }
                _ => tracing::debug!(%phrase, "command phrase ignored"),
            },
            VoiceEvent::NoSpeech if self.awaiting.is_some() => {
                self.deny_awaiting("no answer", now, fx);
            }
            VoiceEvent::NoSpeech => {
                if matches!(self.phase, Phase::Listening | Phase::Transcribing) {
                    self.report.route = "empty".to_owned();
                    self.finish(now);
                }
            }
            VoiceEvent::SpeakingStarted(id) => {
                if self.outstanding.contains(&id) {
                    if let Some((first, at)) = self.marks.first_speak
                        && first == id
                        && self.report.latency.first_sentence_to_audio_ms.is_none()
                    {
                        self.report.latency.first_sentence_to_audio_ms = Some(ms(now, at));
                    }
                    self.set_phase(Phase::Speaking, now);
                }
            }
            VoiceEvent::SpeakingFinished(id) => {
                if self.outstanding.remove(&id) {
                    self.maybe_finish(now, fx);
                }
            }
            VoiceEvent::Error(e) if self.awaiting.is_some() => {
                tracing::warn!("voice: {e}");
                if self.phase == Phase::Listening {
                    fx.push(Effect::StopListening);
                }
                self.deny_awaiting("voice error", now, fx);
            }
            VoiceEvent::Error(e) => {
                tracing::warn!("voice: {e}");
                if matches!(self.phase, Phase::Listening | Phase::Transcribing) {
                    self.report.error = Some(e);
                    if self.phase == Phase::Listening {
                        fx.push(Effect::StopListening);
                    }
                    fx.push(Effect::React);
                    self.finish(now);
                }
            }
            VoiceEvent::Partial(p) => tracing::debug!(partial = %p, "partial transcript"),
            VoiceEvent::MicLevel(_)
            | VoiceEvent::SpeechLevel(_)
            | VoiceEvent::Speaker(_)
            | VoiceEvent::NotRecognised { .. } => {}
        }
    }

    // --- memory commands (IPC) --------------------------------------------------------------

    /// `pal memory list|forget <key>|export`.
    pub fn memory_command(&mut self, op: &str, key: Option<&str>) -> Result<String, String> {
        let Some(m) = self.memory.as_mut() else {
            return Err(format!("memory unavailable: {}", self.memory_label()));
        };
        match op {
            "list" => {
                let facts = m.list_facts().map_err(|e| e.to_string())?;
                let shortcuts = m.list_shortcuts().map_err(|e| e.to_string())?;
                let mut out = format!("facts ({})\n", facts.len());
                for f in &facts {
                    let kind = serde_json::to_value(f.kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    out.push_str(&format!("  #{} [{kind}] {} = {}\n", f.id, f.key, f.value));
                }
                out.push_str(&format!("shortcuts ({})\n", shortcuts.len()));
                for s in &shortcuts {
                    let action = serde_json::to_string(&s.action).unwrap_or_default();
                    let off = if s.enabled { "" } else { " (disabled)" };
                    out.push_str(&format!(
                        "  #{} \"{}\" -> {action} (uses {}){off}\n",
                        s.id, s.phrase, s.uses
                    ));
                }
                Ok(out.trim_end().to_owned())
            }
            "forget" => {
                let key = key
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .ok_or("forget needs a key")?;
                // `#<id>` deletes one fact by id; otherwise the spoken "olvida …" matching.
                if let Some(id) = key.strip_prefix('#').and_then(|n| n.parse::<i64>().ok()) {
                    return match m.delete_fact(id).map_err(|e| e.to_string())? {
                        true => Ok(format!("forgot fact #{id}")),
                        false => Err(format!("no fact #{id}")),
                    };
                }
                match m.forget(key).map_err(|e| e.to_string())? {
                    ForgetOutcome::Removed(v) => Ok(format!(
                        "forgot: {}",
                        v.iter()
                            .map(|f| f.value.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    )),
                    ForgetOutcome::Ambiguous(v) => Err(format!(
                        "ambiguous, nothing removed; use `#<id>`: {}",
                        v.iter()
                            .map(|f| format!("#{} {}", f.id, f.value))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )),
                    ForgetOutcome::NotFound => Err(format!("nothing matches {key:?}")),
                }
            }
            "export" => m.export_json().map_err(|e| e.to_string()),
            other => Err(format!(
                "unknown memory operation {other:?} (list|forget|export)"
            )),
        }
    }
}

/// Short thanks or goodbyes that end a conversation instead of asking Pando something, which
/// would answer and listen again.
fn is_closer(text: &str) -> bool {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        })
        .filter(|w: &String| !w.is_empty())
        .collect();
    matches!(
        words.join(" ").as_str(),
        "gracias"
            | "muchas gracias"
            | "vale gracias"
            | "no gracias"
            | "nada"
            | "nada más"
            | "nada más gracias"
            | "ya está"
            | "eso es todo"
            | "adiós"
            | "hasta luego"
            | "thanks"
            | "thank you"
            | "that's all"
            | "thats all"
            | "bye"
    )
}

fn pando_down(s: &PandoStatus) -> bool {
    !matches!(s, PandoStatus::Online { .. } | PandoStatus::Connecting)
}

fn ms(now: Instant, since: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(since).as_millis()).unwrap_or(u64::MAX)
}

fn intent_name(i: &Intent) -> &'static str {
    match i {
        Intent::Show => "show",
        Intent::Hide => "hide",
        Intent::Sleep => "sleep",
        Intent::SetColour(_) => "colour",
        Intent::StopTalking => "stop",
        Intent::Repeat => "repeat",
        Intent::Mute(_) => "mute",
        Intent::Time => "time",
        Intent::RememberFact(_) => "remember",
        Intent::ForgetFact(_) => "forget",
        Intent::Alias { .. } => "alias",
        Intent::Shortcut { .. } => "shortcut",
        Intent::LaunchApp(_) => "launch",
        Intent::NewConversation => "new_conversation",
        Intent::CannedPrompt(_) => "canned_prompt",
    }
}

/// "Son las tres y cuarto de la tarde." (12-hour clock, Spanish).
/// Lower case, no accents, letters and digits only, split in words.
fn words(text: &str) -> Vec<String> {
    let folded: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' => 'a',
            'é' | 'è' | 'ë' => 'e',
            'í' | 'ì' | 'ï' => 'i',
            'ó' | 'ò' | 'ö' => 'o',
            'ú' | 'ù' | 'ü' => 'u',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    folded.split_whitespace().map(str::to_owned).collect()
}

/// Words that turn a confirmation into a refusal ("no confirmo", "para, no lo confirmo").
const NEGATIONS: &[&str] = &[
    "no", "nunca", "cancela", "cancelar", "para", "espera", "stop",
];
/// Extra words tolerated around the confirm phrase ("vale, confirmo").
const CONFIRM_SLACK: usize = 3;

/// The answer is the confirm phrase: its words in order, few other words, no negation.
/// Fail-closed: anything unclear is a refusal.
pub fn is_confirmation(text: &str, phrase: &str) -> bool {
    let said = words(text);
    let want = words(phrase);
    if want.is_empty() || said.len() > want.len() + CONFIRM_SLACK {
        return false;
    }
    if said.iter().any(|w| NEGATIONS.contains(&w.as_str())) {
        return false;
    }
    said.windows(want.len()).any(|w| w == want.as_slice())
}

/// Cuts `s` to `max` characters (one line), adding `…` when cut.
fn clip(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    let mut out: String = one.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn spanish_time(hour: u32, minute: u32) -> String {
    const HOURS: [&str; 12] = [
        "doce", "una", "dos", "tres", "cuatro", "cinco", "seis", "siete", "ocho", "nueve", "diez",
        "once",
    ];
    let hour = hour % 24;
    let h12 = (hour % 12) as usize;
    let lead = if h12 == 1 { "Es la" } else { "Son las" };
    let mins = match minute {
        0 => " en punto".to_owned(),
        15 => " y cuarto".to_owned(),
        30 => " y media".to_owned(),
        m => format!(" y {m}"),
    };
    let part = match hour {
        0..=5 => "de la madrugada",
        6..=11 => "de la mañana",
        12..=19 => "de la tarde",
        _ => "de la noche",
    };
    format!("{lead} {}{mins} {part}.", HOURS[h12])
}

/// Removes markdown that TTS would read aloud: emphasis/code marks, headings, list markers,
/// and replaces URLs with "enlace". Whitespace is collapsed.
pub fn strip_markdown(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut l = line.trim_start();
        l = l.trim_start_matches('#').trim_start();
        l = l.strip_prefix('>').map_or(l, str::trim_start);
        for marker in ["- ", "* ", "+ ", "• "] {
            if let Some(rest) = l.strip_prefix(marker) {
                l = rest;
                break;
            }
        }
        // "1. " / "2) " list markers.
        let digits = l.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && digits < 4 {
            let rest = &l[digits..];
            if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                l = r;
            }
        }
        lines.push(l.to_owned());
    }
    let joined = lines.join(" ");
    let words: Vec<String> = joined
        .split_whitespace()
        .map(|w| {
            // Markdown links: keep the label, drop the target.
            let w = match w.find("](") {
                Some(i) => &w[..i],
                None => w,
            };
            let bare = w.trim_start_matches(['(', '<', '[']);
            if bare.starts_with("http://")
                || bare.starts_with("https://")
                || bare.starts_with("www.")
            {
                let tail: String = w
                    .chars()
                    .rev()
                    .take_while(|c| matches!(c, '.' | ',' | ';' | ':' | ')' | '>'))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .filter(|c| !matches!(c, ')' | '>'))
                    .collect();
                format!("enlace{tail}")
            } else {
                w.chars()
                    .filter(|c| !matches!(c, '*' | '_' | '`' | '[' | ']' | '#'))
                    .collect()
            }
        })
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pal_memory::MemoryOptions;

    use super::*;

    #[derive(Debug, Default)]
    struct FakePorts {
        launched: Arc<Mutex<Vec<String>>>,
    }

    impl Ports for FakePorts {
        fn launch_app(&mut self, name: &str) -> Result<String, String> {
            if name.eq_ignore_ascii_case("firefox") {
                if let Ok(mut v) = self.launched.lock() {
                    v.push(name.to_owned());
                }
                Ok("Firefox".to_owned())
            } else {
                Err(format!("no desktop entry for {name}"))
            }
        }
        fn pick(&mut self, _n: usize) -> usize {
            0
        }
        fn local_time(&self) -> (u32, u32) {
            (15, 15)
        }
    }

    struct T {
        c: Controller,
        now: Instant,
        launched: Arc<Mutex<Vec<String>>>,
    }

    impl T {
        fn new() -> Self {
            let mem = Memory::open_in_memory(MemoryOptions::default()).map_err(|e| e.to_string());
            let ports = FakePorts::default();
            let launched = ports.launched.clone();
            let mut c = Controller::new(mem, Box::new(ports));
            let now = Instant::now();
            c.handle(Event::Voice(VoiceEvent::Ready), now);
            c.handle(
                Event::Pando(PandoStatus::Online {
                    version: "v1.6.0".into(),
                }),
                now,
            );
            Self { c, now, launched }
        }
        fn at(&mut self, ms: u64) -> Instant {
            self.now += Duration::from_millis(ms);
            self.now
        }
        fn ev(&mut self, ms: u64, e: Event) -> Vec<Effect> {
            let now = self.at(ms);
            self.c.handle(e, now)
        }
        fn voice(&mut self, ms: u64, v: VoiceEvent) -> Vec<Effect> {
            self.ev(ms, Event::Voice(v))
        }
        fn reply(&mut self, ms: u64, ev: ReplyEvent) -> Vec<Effect> {
            let turn = self.c.turn();
            self.ev(ms, Event::Reply { turn, ev })
        }
        /// Talk, talk, final transcript.
        fn utter(&mut self, text: &str) -> Vec<Effect> {
            let fx = self.ev(0, Event::Talk);
            assert!(fx.contains(&Effect::StartListening), "{fx:?}");
            assert_eq!(self.c.phase(), Phase::Listening);
            assert_eq!(self.c.mode(), Mode::Listening);
            let fx = self.ev(1500, Event::Talk);
            assert_eq!(fx, vec![Effect::StopListening]);
            assert_eq!(self.c.phase(), Phase::Transcribing);
            self.voice(20, VoiceEvent::Final(text.to_owned()))
        }
    }

    fn speaks(fx: &[Effect]) -> Vec<(String, u64)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Speak { text, id } => Some((text.clone(), *id)),
                _ => None,
            })
            .collect()
    }

    fn asked(fx: &[Effect]) -> Option<(u64, Ask)> {
        fx.iter().find_map(|e| match e {
            Effect::Ask { turn, ask } => Some((*turn, ask.clone())),
            _ => None,
        })
    }

    #[test]
    fn pando_turn_end_to_end_with_latencies() {
        let mut t = T::new();
        let fx = t.utter("¿Cuál es la capital de Francia?");
        let (turn, ask) = asked(&fx).unwrap_or_default();
        assert_eq!(turn, t.c.turn());
        assert_eq!(ask.text, "¿Cuál es la capital de Francia?");
        assert_eq!(t.c.phase(), Phase::Thinking);
        assert_eq!(t.c.mode(), Mode::Thinking);
        assert!(
            t.reply(100, ReplyEvent::Delta("**París**.".into()))
                .is_empty()
        );
        let fx = t.reply(0, ReplyEvent::Sentence("**París**.".into()));
        let s = speaks(&fx);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "París.");
        t.reply(10, ReplyEvent::Delta(" Bonita.".into()));
        let s2 = speaks(&t.reply(0, ReplyEvent::Sentence("Bonita.".into())));
        t.voice(70, VoiceEvent::SpeakingStarted(s[0].1));
        assert_eq!(t.c.phase(), Phase::Speaking);
        assert_eq!(t.c.mode(), Mode::Speaking);
        assert!(t.reply(5, ReplyEvent::Done).is_empty());
        t.voice(900, VoiceEvent::SpeakingFinished(s[0].1));
        assert_eq!(
            t.c.phase(),
            Phase::Speaking,
            "second sentence still playing"
        );
        t.voice(600, VoiceEvent::SpeakingFinished(s2[0].1));
        assert_eq!(t.c.phase(), Phase::Idle);
        assert_eq!(t.c.mode(), Mode::Idle);
        let l = t.c.last_latency();
        assert_eq!(l.eos_to_final_ms, Some(20));
        assert_eq!(l.final_to_first_sentence_ms, Some(100));
        assert_eq!(l.first_sentence_to_audio_ms, Some(80));
        assert_eq!(t.c.last_transcript(), "¿Cuál es la capital de Francia?");
    }

    #[test]
    fn done_before_audio_waits_for_playback_and_late_events_are_ignored() {
        let mut t = T::new();
        t.utter("cuéntame algo");
        let s = speaks(&t.reply(50, ReplyEvent::Sentence("Algo.".into())));
        t.reply(0, ReplyEvent::Done);
        assert_eq!(t.c.phase(), Phase::Thinking);
        // A stale reply from an older turn does nothing.
        let old = t.c.turn() - 1;
        let fx = t.ev(
            0,
            Event::Reply {
                turn: old,
                ev: ReplyEvent::Sentence("viejo".into()),
            },
        );
        assert!(fx.is_empty());
        t.voice(0, VoiceEvent::SpeakingStarted(s[0].1));
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn end_of_speech_stops_listening() {
        let mut t = T::new();
        t.ev(0, Event::Talk);
        assert_eq!(
            t.voice(2000, VoiceEvent::EndOfSpeech),
            vec![Effect::StopListening]
        );
        assert_eq!(t.c.phase(), Phase::Transcribing);
        // EndOfSpeech again is ignored.
        assert!(t.voice(0, VoiceEvent::EndOfSpeech).is_empty());
    }

    #[test]
    fn empty_transcript_reacts_and_goes_idle() {
        let mut t = T::new();
        let fx = t.utter("  ");
        assert!(fx.contains(&Effect::React));
        assert!(asked(&fx).is_none());
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn barge_in_while_thinking_and_speaking() {
        let mut t = T::new();
        t.utter("explícame la relatividad");
        let fx = t.ev(500, Event::Talk);
        assert_eq!(
            fx[..],
            [
                Effect::StopSpeaking,
                Effect::Cancel,
                Effect::Notice(None),
                Effect::StartListening
            ]
        );
        assert_eq!(t.c.phase(), Phase::Listening);
        // Speaking: barge-in again.
        t.ev(100, Event::Talk);
        t.voice(10, VoiceEvent::Final("otra cosa".into()));
        let s = speaks(&t.reply(10, ReplyEvent::Sentence("Vale.".into())));
        t.voice(10, VoiceEvent::SpeakingStarted(s[0].1));
        let fx = t.ev(10, Event::Talk);
        assert!(fx.contains(&Effect::StopSpeaking));
        assert!(fx.contains(&Effect::Cancel));
        assert!(fx.contains(&Effect::StartListening));
        // The finished event of the interrupted sentence does not end the new turn.
        t.voice(5, VoiceEvent::SpeakingFinished(s[0].1));
        assert_eq!(t.c.phase(), Phase::Listening);
    }

    #[test]
    fn local_time_intent_does_not_ask_pando() {
        let mut t = T::new();
        let fx = t.utter("qué hora es");
        assert!(asked(&fx).is_none(), "{fx:?}");
        let s = speaks(&fx);
        assert_eq!(s[0].0, "Son las tres y cuarto de la tarde.");
        t.voice(60, VoiceEvent::SpeakingStarted(s[0].1));
        t.voice(900, VoiceEvent::SpeakingFinished(s[0].1));
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn ask_event_reports_back_silently() {
        let mut t = T::new();
        let (tx, mut rx) = oneshot::channel();
        let fx = t.ev(
            0,
            Event::Ask {
                text: "qué hora es".into(),
                silent: true,
                agent: false,
                reply: Some(tx),
            },
        );
        assert!(speaks(&fx).is_empty());
        assert_eq!(t.c.phase(), Phase::Idle);
        let r = rx.try_recv().unwrap_or_default();
        assert_eq!(r.route, "local:time");
        assert_eq!(r.answer, "Son las tres y cuarto de la tarde.");
    }

    #[test]
    fn learning_then_facts_go_with_pando_questions() {
        let mut t = T::new();
        let (tx, mut rx) = oneshot::channel();
        t.ev(
            0,
            Event::Ask {
                text: "recuerda que mi proyecto principal es Pando".into(),
                silent: true,
                agent: false,
                reply: Some(tx),
            },
        );
        let r = rx.try_recv().unwrap_or_default();
        assert_eq!(r.route, "local:remember");
        assert_eq!(r.answer, say::REMEMBERED);
        let list = t.c.memory_command("list", None).unwrap_or_default();
        assert!(list.contains("mi proyecto principal es Pando"), "{list}");
        let fx = t.utter("¿en qué estado está mi proyecto principal?");
        let (_, ask) = asked(&fx).unwrap_or_default();
        assert_eq!(ask.facts, vec!["mi proyecto principal es Pando".to_owned()]);
        // Forget through IPC.
        t.ev(0, Event::Talk);
        assert!(t.c.memory_command("forget", Some("proyecto")).is_ok());
        assert!(
            t.c.memory_command("list", None)
                .unwrap_or_default()
                .contains("facts (0)")
        );
        assert!(t.c.memory_command("export", None).is_ok());
        assert!(t.c.memory_command("forget", None).is_err());
        assert!(t.c.memory_command("drop", None).is_err());
    }

    #[test]
    fn launch_app_uses_ports() {
        let mut t = T::new();
        let fx = t.utter("abre firefox");
        assert_eq!(speaks(&fx)[0].0, "Abriendo Firefox.");
        assert_eq!(
            t.launched.lock().map(|v| v.clone()).unwrap_or_default(),
            vec!["firefox"]
        );
    }

    #[test]
    fn director_intents_and_mute() {
        let mut t = T::new();
        assert!(t.utter("escóndete").contains(&Effect::Hide));
        assert_eq!(t.c.phase(), Phase::Idle);
        assert!(t.utter("aparece").contains(&Effect::Show));
        assert!(
            t.utter("ponte de color menta")
                .contains(&Effect::Colour(Colour::Menta))
        );
        t.utter("duérmete");
        assert_eq!(t.c.mode(), Mode::Sleeping);
        let fx = t.utter("silénciate");
        assert!(fx.contains(&Effect::Notice(Some(notice::MUTED.to_owned()))));
        // Muted: Pando answers are not spoken, the turn ends on Done.
        t.utter("cuéntame un chiste");
        assert!(speaks(&t.reply(10, ReplyEvent::Sentence("Ja.".into()))).is_empty());
        t.reply(10, ReplyEvent::Done);
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn offline_pando_speaks_notice_and_local_intents_still_work() {
        let mut t = T::new();
        t.ev(
            0,
            Event::Pando(PandoStatus::Offline {
                reason: "connection refused".into(),
            }),
        );
        assert_eq!(t.c.mode(), Mode::Offline);
        let fx = t.utter("¿qué tiempo hace?");
        assert!(asked(&fx).is_none());
        let s = speaks(&fx);
        assert_eq!(s[0].0, say::OFFLINE);
        assert_eq!(t.c.mode(), Mode::Offline);
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        assert_eq!(t.c.phase(), Phase::Idle);
        let fx = t.utter("qué hora es");
        assert!(speaks(&fx)[0].0.starts_with("Son las"));
    }

    #[test]
    fn offline_mid_reply_and_ask_failures() {
        let mut t = T::new();
        t.utter("hola");
        let s = speaks(&t.reply(10, ReplyEvent::Offline("reset".into())));
        assert_eq!(s[0].0, say::OFFLINE);
        assert_eq!(t.c.mode(), Mode::Offline);
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        // Pando back.
        t.ev(
            0,
            Event::Pando(PandoStatus::Online {
                version: "v1".into(),
            }),
        );
        t.utter("hola otra vez");
        let turn = t.c.turn();
        let fx = t.ev(
            0,
            Event::AskFailed {
                turn,
                offline: false,
                error: "409 busy".into(),
            },
        );
        assert_eq!(speaks(&fx)[0].0, say::PANDO_ERROR);
    }

    /// Speaks `answer` from Pando to the end of playback; returns the effects of its end.
    fn answered(t: &mut T, answer: &str) -> Vec<Effect> {
        let s = speaks(&t.reply(10, ReplyEvent::Sentence(answer.into())));
        t.voice(0, VoiceEvent::SpeakingStarted(s[0].1));
        t.reply(0, ReplyEvent::Done);
        t.voice(10, VoiceEvent::SpeakingFinished(s[0].1))
    }

    #[test]
    fn listens_for_a_reply_after_an_answer() {
        let wait = Duration::from_secs(5);
        let mut t = T::new();
        t.utter("¿qué tiempo hace?");
        answered(&mut t, "Sol.");
        assert_eq!(t.c.phase(), Phase::Idle, "off unless configured");

        t.c.set_follow_up(wait);
        t.utter("¿qué tiempo hace?");
        let fx = answered(&mut t, "Sol.");
        assert!(fx.contains(&Effect::ListenFor(wait)), "{fx:?}");
        assert_eq!(t.c.phase(), Phase::Listening);
        // A reply is a normal turn, and can be replied to again.
        t.voice(0, VoiceEvent::EndOfSpeech);
        let fx = t.voice(0, VoiceEvent::Final("¿y mañana?".into()));
        assert!(asked(&fx).is_some());
        let fx = answered(&mut t, "Lluvia.");
        assert!(fx.contains(&Effect::ListenFor(wait)));
        // Nobody speaks: back to idle, without a reaction.
        let fx = t.voice(0, VoiceEvent::NoSpeech);
        assert!(fx.is_empty(), "{fx:?}");
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn click_closes_the_wait_for_a_reply() {
        let mut t = T::new();
        t.c.set_follow_up(Duration::from_secs(5));
        t.utter("¿qué tiempo hace?");
        answered(&mut t, "Sol.");
        assert_eq!(t.ev(0, Event::Talk), [Effect::StopListening]);
        assert!(t.voice(0, VoiceEvent::NoSpeech).is_empty());
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn thanks_and_noise_end_the_conversation() {
        let mut t = T::new();
        t.c.set_follow_up(Duration::from_secs(5));
        for end in ["Muchas gracias.", ""] {
            t.utter("¿qué tiempo hace?");
            answered(&mut t, "Sol.");
            t.voice(0, VoiceEvent::EndOfSpeech);
            let fx = t.voice(0, VoiceEvent::Final(end.into()));
            assert!(fx.is_empty(), "{end:?}: {fx:?}");
            assert_eq!(t.c.phase(), Phase::Idle);
        }
        // Said first, it is a question like any other.
        assert!(asked(&t.utter("gracias")).is_some());
    }

    #[test]
    fn no_reply_expected_after_text_turns_errors_or_approvals() {
        let mut t = T::new();
        t.c.set_follow_up(Duration::from_secs(5));
        t.ev(
            0,
            Event::Ask {
                text: "¿qué tiempo hace?".into(),
                silent: false,
                agent: false,
                reply: None,
            },
        );
        answered(&mut t, "Sol.");
        assert_eq!(t.c.phase(), Phase::Idle);
        for ev in [
            ReplyEvent::Question("¿cuál?".into()),
            ReplyEvent::Error("boom".into()),
        ] {
            t.utter("haz algo");
            let s = speaks(&t.reply(0, ev));
            t.voice(0, VoiceEvent::SpeakingStarted(s[0].1));
            t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
            assert_eq!(t.c.phase(), Phase::Idle);
        }
    }

    #[test]
    fn wake_phrase_starts_a_turn() {
        let mut t = T::new();
        let fx = t.voice(0, VoiceEvent::Wake);
        assert!(fx.contains(&Effect::Show));
        assert!(!fx.contains(&Effect::StartListening), "already listening");
        assert_eq!(t.c.phase(), Phase::Listening);
        t.voice(0, VoiceEvent::EndOfSpeech);
        let fx = t.voice(0, VoiceEvent::Final("¿qué tiempo hace?".into()));
        assert!(asked(&fx).is_some());
        // While Pando thinks it interrupts, like a click.
        let fx = t.voice(0, VoiceEvent::Wake);
        assert!(fx.contains(&Effect::Cancel));
        assert_eq!(t.c.phase(), Phase::Listening);
        // A click a moment earlier: the same listening, not a second one.
        assert!(t.voice(0, VoiceEvent::Wake).is_empty());
        assert_eq!(t.c.phase(), Phase::Listening);
        // Out of place: the engine must not be left listening.
        t.voice(0, VoiceEvent::EndOfSpeech);
        let fx = t.voice(0, VoiceEvent::Wake);
        assert_eq!(fx, [Effect::StopListening]);
        assert_eq!(t.c.phase(), Phase::Transcribing);
    }

    fn approval(explicit: bool) -> Approval {
        Approval {
            id: "p1".into(),
            session_id: "s1".into(),
            tool: "bash".into(),
            description: "Execute command: rm -rf build".into(),
            explicit,
        }
    }

    fn permissions(fx: &[Effect]) -> Vec<bool> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Permission { allow, .. } => Some(*allow),
                _ => None,
            })
            .collect()
    }

    fn audits(fx: &[Effect]) -> Vec<String> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Audit(l) => Some(l.clone()),
                _ => None,
            })
            .collect()
    }

    fn agent_on() -> AgentSettings {
        AgentSettings {
            enabled: true,
            ..AgentSettings::default()
        }
    }

    #[test]
    fn chat_turns_deny_approvals() {
        let mut t = T::new();
        let (_, ask) = asked(&t.utter("borra el fichero")).unwrap_or_default();
        assert!(!ask.agent);
        let fx = t.reply(10, ReplyEvent::NeedsApproval(approval(false)));
        assert_eq!(permissions(&fx), [false]);
        assert_eq!(speaks(&fx)[0].0, say::AGENT_OFF);
        // The run goes on in Pando: the turn waits for it.
        assert_eq!(t.c.phase(), Phase::Thinking);
        t.c.set_agent(agent_on());
        t.utter("x");
        t.c.turn_agent = false;
        let fx = t.reply(10, ReplyEvent::NeedsApproval(approval(false)));
        assert_eq!(speaks(&fx)[0].0, say::NEEDS_AGENT);
    }

    #[test]
    fn click_starts_an_agent_turn_and_follow_ups_keep_it() {
        let mut t = T::new();
        t.c.set_agent(agent_on());
        t.c.set_follow_up(Duration::from_secs(5));
        let fx = t.ev(0, Event::Talk);
        assert!(
            audits(&fx).iter().any(|l| l.ends_with("agent (click)")),
            "{fx:?}"
        );
        t.ev(1500, Event::Talk);
        let (_, ask) = asked(&t.voice(20, VoiceEvent::Final("compila el proyecto".into())))
            .unwrap_or_default();
        assert!(ask.agent);
        let fx = t.reply(
            5,
            ReplyEvent::Tool {
                name: "bash".into(),
                detail: "cargo build".into(),
            },
        );
        assert_eq!(audits(&fx).len(), 1);
        // A request that raced the auto-approve switch: allowed.
        let fx = t.reply(5, ReplyEvent::NeedsApproval(approval(false)));
        assert_eq!(permissions(&fx), [true]);
        let fx = answered(&mut t, "Hecho.");
        assert!(fx.contains(&Effect::ListenFor(Duration::from_secs(5))));
        t.voice(0, VoiceEvent::EndOfSpeech);
        let (_, ask) =
            asked(&t.voice(20, VoiceEvent::Final("y ahora los tests".into()))).unwrap_or_default();
        assert!(ask.agent, "follow-up keeps the mode");
    }

    #[test]
    fn wake_phrase_and_disabled_agent_give_chat_turns() {
        let mut t = T::new();
        t.c.set_agent(agent_on());
        t.voice(0, VoiceEvent::Wake);
        t.voice(0, VoiceEvent::EndOfSpeech);
        let (_, ask) =
            asked(&t.voice(0, VoiceEvent::Final("borra todo".into()))).unwrap_or_default();
        assert!(!ask.agent);
        t.c.set_agent(AgentSettings::default());
        let fx = t.ev(
            0,
            Event::Ask {
                text: "borra todo".into(),
                silent: true,
                agent: true,
                reply: None,
            },
        );
        assert!(!asked(&fx).unwrap_or_default().1.agent);
        t.c.set_agent(AgentSettings {
            enabled: true,
            click: false,
            ..AgentSettings::default()
        });
        assert!(!asked(&t.utter("borra todo")).unwrap_or_default().1.agent);
    }

    #[test]
    fn explicit_approval_needs_the_confirm_phrase() {
        for (said, allow) in [
            ("Confirmo naranja.", true),
            ("vale, confirmo naranja", true),
            ("confirmo", false),
            ("confirmo ventana", false),
            ("no confirmo naranja", false),
            ("sí", false),
        ] {
            let mut t = T::new();
            t.c.set_agent(agent_on());
            t.utter("limpia el proyecto");
            let fx = t.reply(10, ReplyEvent::NeedsApproval(approval(true)));
            assert!(permissions(&fx).is_empty());
            assert!(fx.contains(&Effect::Notice(Some(notice::CONFIRM.to_owned()))));
            let s = speaks(&fx);
            assert!(
                s[0].0.contains("rm -rf build") && s[0].0.contains("«confirmo naranja»"),
                "{s:?}"
            );
            t.voice(0, VoiceEvent::SpeakingStarted(s[0].1));
            let fx = t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
            assert!(fx.contains(&Effect::ListenFor(CONFIRM_WAIT)), "{fx:?}");
            assert_eq!(t.c.phase(), Phase::Listening);
            t.voice(900, VoiceEvent::EndOfSpeech);
            let fx = t.voice(20, VoiceEvent::Final(said.into()));
            assert_eq!(permissions(&fx), [allow], "{said}");
            assert!(
                asked(&fx).is_none(),
                "the answer is not a question for Pando"
            );
            let s = speaks(&fx);
            assert_eq!(
                s[0].0,
                if allow {
                    say::CONFIRMED
                } else {
                    say::NOT_CONFIRMED
                }
            );
            // Same turn: Pando's run goes on and finishes it.
            t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
            assert_eq!(t.c.phase(), Phase::Thinking);
            answered(&mut t, "Listo.");
            assert_eq!(t.c.phase(), Phase::Idle);
        }
    }

    #[test]
    fn without_challenge_the_bare_phrase_confirms() {
        let mut t = T::new();
        t.c.set_agent(AgentSettings {
            challenge: false,
            ..agent_on()
        });
        t.utter("limpia el proyecto");
        let fx = t.reply(10, ReplyEvent::NeedsApproval(approval(true)));
        let s = speaks(&fx);
        assert!(s[0].0.contains("«confirmo»"), "{s:?}");
        t.voice(0, VoiceEvent::SpeakingStarted(s[0].1));
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        t.voice(900, VoiceEvent::EndOfSpeech);
        let fx = t.voice(20, VoiceEvent::Final("confirmo".into()));
        assert_eq!(permissions(&fx), [true]);
    }

    #[test]
    fn explicit_approval_fails_closed() {
        // No answer.
        let mut t = T::new();
        t.c.set_agent(agent_on());
        t.utter("limpia");
        let s = speaks(&t.reply(10, ReplyEvent::NeedsApproval(approval(true))));
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        let fx = t.voice(8000, VoiceEvent::NoSpeech);
        assert_eq!(permissions(&fx), [false]);
        assert_eq!(t.c.phase(), Phase::Thinking);
        // A click while Pal waits stops listening: the transcript is the answer.
        t.utter("limpia");
        let s = speaks(&t.reply(10, ReplyEvent::NeedsApproval(approval(true))));
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        let fx = t.ev(0, Event::Talk);
        assert_eq!(t.c.phase(), Phase::Transcribing, "{fx:?}");
        // `pal ask --silent`: nobody can confirm.
        let mut t = T::new();
        t.c.set_agent(agent_on());
        t.ev(
            0,
            Event::Ask {
                text: "limpia".into(),
                silent: true,
                agent: true,
                reply: None,
            },
        );
        let fx = t.reply(10, ReplyEvent::NeedsApproval(approval(true)));
        assert_eq!(permissions(&fx), [false]);
    }

    #[test]
    fn confirmation_matching() {
        assert!(is_confirmation("Confirmo", "confirmo"));
        assert!(is_confirmation("¡confirmo!", "Confirmo"));
        assert!(is_confirmation("sí, lo confirmo", "confirmo"));
        assert!(is_confirmation("adelante pips", "adelante pips"));
        assert!(!is_confirmation("no, no confirmo", "confirmo"));
        assert!(!is_confirmation(
            "confirmo que no quiero eso ahora mismo",
            "confirmo"
        ));
        assert!(!is_confirmation("conforme", "confirmo"));
        assert!(!is_confirmation("", "confirmo"));
        assert!(!is_confirmation("confirmo", ""));
    }

    #[test]
    fn presentation_commands_become_keys_and_answers_are_silent() {
        let mut t = T::new();
        let fx = t.voice(0, VoiceEvent::Command("siguiente".into()));
        assert!(fx.is_empty(), "off: ignored");
        t.c.set_presentation(true);
        let fx = t.voice(0, VoiceEvent::Command("siguiente".into()));
        assert_eq!(fx, [Effect::Key(crate::keys::Key::Right)]);
        assert_eq!(t.c.phase(), Phase::Idle, "no turn");
        let fx = t.voice(0, VoiceEvent::Command("borra todo".into()));
        assert!(fx.is_empty());
        let fx = t.utter("¿qué hora es?");
        assert!(speaks(&fx).is_empty(), "{fx:?}");
    }

    #[test]
    fn question_notice() {
        let mut t = T::new();
        t.utter("haz algo");
        let fx = t.reply(10, ReplyEvent::Question("¿cuál?".into()));
        assert_eq!(speaks(&fx)[0].0, say::QUESTION);
    }

    #[test]
    fn voice_down_reacts_and_say_works_without_tts() {
        let mem = Memory::open_in_memory(MemoryOptions::default()).map_err(|e| e.to_string());
        let mut c = Controller::new(mem, Box::new(FakePorts::default()));
        c.set_voice_off("pando-stt not found");
        let now = Instant::now();
        let fx = c.handle(Event::Talk, now);
        assert!(fx.contains(&Effect::React));
        assert_eq!(c.phase(), Phase::Idle);
        assert!(c.voice_status().starts_with("off"));
        let (tx, mut rx) = oneshot::channel();
        let fx = c.handle(
            Event::Say {
                text: "Hola".into(),
                reply: Some(tx),
            },
            now,
        );
        assert!(speaks(&fx).is_empty());
        assert_eq!(rx.try_recv().map(|r| r.route).unwrap_or_default(), "say");
    }

    #[test]
    fn stt_crash_while_listening_ends_the_turn() {
        let mut t = T::new();
        t.ev(0, Event::Talk);
        let fx = t.voice(
            10,
            VoiceEvent::WorkerDown {
                role: Role::Stt,
                reason: "exit 1".into(),
                fatal: false,
            },
        );
        assert!(fx.contains(&Effect::React));
        assert_eq!(t.c.phase(), Phase::Idle);
        assert!(t.c.voice_status().starts_with("down"));
        assert!(t.ev(0, Event::Talk).contains(&Effect::React));
        t.voice(0, VoiceEvent::Ready);
        assert!(t.ev(0, Event::Talk).contains(&Effect::StartListening));
    }

    #[test]
    fn watchdog_gives_up_on_missing_transcript() {
        let mut t = T::new();
        t.ev(0, Event::Talk);
        t.ev(100, Event::Talk);
        let now = t.at(1000);
        assert!(t.c.tick(now).is_empty());
        let now = t.at(TRANSCRIBE_TIMEOUT.as_millis() as u64);
        assert!(t.c.tick(now).contains(&Effect::React));
        assert_eq!(t.c.phase(), Phase::Idle);
    }

    #[test]
    fn repeat_and_new_conversation() {
        let mut t = T::new();
        let fx = t.utter("repite");
        assert_eq!(speaks(&fx)[0].0, say::NOTHING_TO_REPEAT);
        let id = speaks(&fx)[0].1;
        t.voice(0, VoiceEvent::SpeakingFinished(id));
        t.utter("hola");
        t.reply(0, ReplyEvent::Delta("¡Hola, José!".into()));
        let s = speaks(&t.reply(0, ReplyEvent::Sentence("¡Hola, José!".into())));
        t.reply(0, ReplyEvent::Done);
        t.voice(0, VoiceEvent::SpeakingFinished(s[0].1));
        let fx = t.utter("repítelo");
        assert_eq!(speaks(&fx)[0].0, "¡Hola, José!");
        t.voice(0, VoiceEvent::SpeakingFinished(speaks(&fx)[0].1));
        let fx = t.utter("olvida esta conversación");
        assert!(fx.contains(&Effect::Reset), "{fx:?}");
    }

    fn decided(effects: &[Effect]) -> Option<(u64, DecideRequest)> {
        effects.iter().find_map(|e| match e {
            Effect::Decide { turn, req } => Some((*turn, req.clone())),
            _ => None,
        })
    }

    /// A controller with System One on and an app catalogue, so "abre fairfox" is `Unsure`.
    fn with_decision() -> T {
        let mut t = T::new();
        t.c.set_decision(true);
        if let Some(m) = t.c.memory.as_mut() {
            m.set_known_apps(["firefox"]);
        }
        t
    }

    fn result(verdict: Verdict, ms: u64) -> DecisionResult {
        DecisionResult {
            verdict,
            ms,
            model: Some("tev1:0.8b".into()),
        }
    }

    #[test]
    fn unsure_asks_system_one_and_runs_the_confirmed_intent() {
        let mut t = with_decision();
        let fx = t.utter("abre fairfox");
        let (turn, req) = decided(&fx).unwrap_or_else(|| panic!("no decide in {fx:?}"));
        assert_eq!(req.candidate, Intent::LaunchApp("fairfox".into()));
        assert!(asked(&fx).is_none());
        assert_eq!(t.c.phase(), Phase::Thinking);
        assert_eq!(t.c.mode(), Mode::Thinking);
        // Nothing finishes while the decision is pending.
        assert!(t.c.tick(t.now).is_empty());
        let fx = t.ev(
            70,
            Event::Decided {
                turn,
                result: result(
                    Verdict::Accept {
                        intent: Intent::Hide,
                        key: "hide".into(),
                        p: 0.93,
                    },
                    70,
                ),
            },
        );
        assert!(fx.contains(&Effect::Hide), "{fx:?}");
        assert!(asked(&fx).is_none());
        assert_eq!(t.c.phase(), Phase::Idle);
        assert_eq!(t.c.last_latency().decision_ms, Some(70));
        assert!(
            t.c.decision_label().contains("accepted hide"),
            "{}",
            t.c.decision_label()
        );
    }

    #[test]
    fn rejected_or_failed_decisions_go_to_pando() {
        for verdict in [
            Verdict::Reject {
                key: "launch".into(),
                p: 0.6,
                reason: crate::decision::Reject::BelowFloor,
            },
            Verdict::Unavailable {
                kind: "timeout".into(),
                detail: "no answer within 600ms".into(),
            },
        ] {
            let mut t = with_decision();
            let (tx, mut rx) = oneshot::channel();
            let fx = t.ev(
                0,
                Event::Ask {
                    text: "abre fairfox".into(),
                    silent: true,
                    agent: false,
                    reply: Some(tx),
                },
            );
            let (turn, _) = decided(&fx).unwrap_or_else(|| panic!("no decide in {fx:?}"));
            // A decision of another turn is ignored.
            let stale = t.ev(
                5,
                Event::Decided {
                    turn: turn + 7,
                    result: result(verdict.clone(), 5),
                },
            );
            assert!(stale.is_empty());
            let outcome = verdict.outcome();
            let fx = t.ev(
                600,
                Event::Decided {
                    turn,
                    result: result(verdict, 600),
                },
            );
            let (_, ask) = asked(&fx).unwrap_or_default();
            assert_eq!(ask.text, "abre fairfox");
            t.reply(10, ReplyEvent::Done);
            let report = rx.try_recv().unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(report.route, "pando");
            let d = report.decision.unwrap_or_default();
            assert_eq!(d.outcome, outcome);
            assert_eq!(d.candidate, "launch");
            assert_eq!(report.latency.decision_ms, Some(600));
        }
    }

    #[test]
    fn decision_watchdog_and_disabled_fast_path() {
        let mut t = with_decision();
        let fx = t.utter("abre fairfox");
        assert!(decided(&fx).is_some());
        let now = t.at(DECIDE_WATCHDOG.as_millis() as u64);
        let fx = t.c.tick(now);
        assert_eq!(
            asked(&fx).map(|(_, a)| a.text).as_deref(),
            Some("abre fairfox")
        );
        // Off: unsure goes straight to Pando, as in v0.1.
        let mut t = with_decision();
        t.c.set_decision(false);
        let fx = t.utter("abre fairfox");
        assert!(decided(&fx).is_none());
        assert!(asked(&fx).is_some());
    }

    #[test]
    fn context_respects_q5() {
        let f = || {
            Some(Focus {
                app_id: "org.mozilla.firefox".into(),
                title: "Inbox".into(),
            })
        };
        let mut cfg = ContextConfig::default();
        assert_eq!(
            app_context(f(), &cfg),
            Some(AppContext {
                app_id: "org.mozilla.firefox".into(),
                title: Some("Inbox".into())
            })
        );
        cfg.send_title = false;
        assert_eq!(app_context(f(), &cfg).and_then(|c| c.title), None);
        cfg.exclude_apps = vec!["org.mozilla.Firefox".into()];
        assert_eq!(app_context(f(), &cfg), None);
        assert_eq!(app_context(None, &cfg), None);
    }

    #[test]
    fn spanish_times() {
        assert_eq!(spanish_time(13, 0), "Es la una en punto de la tarde.");
        assert_eq!(spanish_time(0, 30), "Son las doce y media de la madrugada.");
        assert_eq!(spanish_time(9, 5), "Son las nueve y 5 de la mañana.");
        assert_eq!(spanish_time(22, 45), "Son las diez y 45 de la noche.");
    }

    #[test]
    fn markdown_is_stripped_for_speech() {
        assert_eq!(strip_markdown("**Hola** _mundo_ `x`"), "Hola mundo x");
        assert_eq!(
            strip_markdown("# Título\n- uno\n2. dos\n> cita"),
            "Título uno dos cita"
        );
        assert_eq!(
            strip_markdown("Mira https://pando.dev/docs."),
            "Mira enlace."
        );
        assert_eq!(
            strip_markdown("Ver [la guía](https://x.y/z) ya"),
            "Ver la guía ya"
        );
        assert_eq!(strip_markdown("***"), "");
    }
}
