//! The `pal daemon` process: config, single-instance guard, IPC server, and the director task
//! that wires the overlay, the window tracker, the tray and IPC commands together.
//!
//! Threads and tasks:
//! - overlay thread (`pal-overlay`) and tracker thread (`pal-tracker`), each with its own
//!   Wayland connection; their std `mpsc` events are forwarded into one tokio channel by two
//!   small forwarder threads;
//! - one director task owning [`Core`] (director, perch, config, conversation controller and
//!   fast memory); every input (overlay, tracker, tray, IPC, voice, Pando) is a message to
//!   it, so there is no shared mutable state;
//! - the voice task (owns the `pal-voice` handle and executes voice commands in order) and the
//!   Pando task (owns the `pal-pando` conversation; one request at a time, each reply pumped
//!   back as messages tagged with its turn);
//! - the tray task (`ksni`, optional) and one task per IPC connection.
//!
//! Failure policy: no overlay → headless (state still changes, `status` says why); no tracker
//! → screen-edge only; no tray → retried in the background; no voice workers / models →
//! voice off (`pal ask` still works); Pando offline → spoken notice, local intents work;
//! memory cannot be opened → everything goes to Pando.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use pal_character::CharState;
use pal_config::{Colour, Config};
use pal_overlay::{OverlayCommand, OverlayConfig, OverlayEvent, OverlayHandle};
use pal_pando::{Ask, PandoStatus, ReplyEvent};
use pal_tracker::TrackerEvent;
use pal_voice::VoiceEvent;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::conversation::{self, Controller, Effect, Event, Focus};
use crate::decision::{DecideRequest, Decider, DecisionResult, Verdict};
use crate::director::{Action, Director, TICK_SECS};
use crate::ipc::{self, Command, MAX_LINE_BYTES, Mode, Paths, Request, Response, State};
use crate::reload::ReloadPlan;
use crate::scene::{CharacterScene, SceneControl, SceneParams};
use crate::services;
use crate::tray::{self, TrayEvent, TrayHandle, TrayModel, palette_of};

/// Everything the director task receives.
#[derive(Debug)]
enum Input {
    Overlay(OverlayEvent),
    /// The overlay thread ended (after `Quit`, or a fatal Wayland error).
    OverlayGone,
    Tracker(TrackerEvent),
    Ipc(Command, oneshot::Sender<Response>),
    Tray(TrayEvent),
    Voice(VoiceEvent),
    Reply {
        turn: u64,
        ev: ReplyEvent,
    },
    AskFailed {
        turn: u64,
        offline: bool,
        error: String,
    },
    Pando(PandoStatus),
    /// System One decision of `turn`.
    Decided {
        turn: u64,
        result: DecisionResult,
    },
    DecisionStatus(String),
    Shutdown,
}

/// Commands for the voice task (executed in order).
#[derive(Debug)]
enum VoiceCmd {
    Start,
    Stop,
    Speak(String, u64),
    StopSpeaking,
}

/// Commands for the Pando task (executed in order).
#[derive(Debug)]
enum PandoCmd {
    Ask {
        turn: u64,
        ask: Ask,
    },
    /// System One decision (runs in its own task; never blocks the queue).
    Decide {
        turn: u64,
        req: DecideRequest,
    },
    Cancel,
    Reset,
    /// Model for the next turns (`reload_config`).
    SetModel(Option<String>),
    /// Pando's chat models for `pando_models` (answered from its own task).
    Models {
        reply: oneshot::Sender<std::result::Result<Vec<ipc::ModelChoice>, String>>,
    },
}

/// The overlay, when it started.
struct Overlay {
    handle: OverlayHandle,
    scene: SceneControl,
}

impl std::fmt::Debug for Overlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overlay").finish_non_exhaustive()
    }
}

/// Daemon state owned by the director task. Pure apart from the overlay commands it sends
/// and the config file it writes.
#[derive(Debug)]
struct Core {
    director: Director,
    config: Config,
    config_path: PathBuf,
    started: Instant,
    overlay: Option<Overlay>,
    overlay_status: String,
    tray_status: String,
    conv: Controller,
    voice_tx: Option<mpsc::UnboundedSender<VoiceCmd>>,
    pando_tx: Option<mpsc::UnboundedSender<PandoCmd>>,
    /// (mic, speech) levels for the character.
    levels: (f32, f32),
    notice: Option<String>,
}

impl Core {
    fn new(
        config: Config,
        config_path: PathBuf,
        overlay: Result<Overlay, String>,
        conv: Controller,
    ) -> Self {
        let (overlay, overlay_status) = match overlay {
            Ok(o) => (Some(o), "ok".to_owned()),
            Err(e) => (None, format!("unavailable: {e}")),
        };
        Self {
            director: Director::new(true),
            config,
            config_path,
            started: Instant::now(),
            overlay,
            overlay_status,
            tray_status: "off".to_owned(),
            conv,
            voice_tx: None,
            pando_tx: None,
            levels: (0.0, 0.0),
            notice: None,
        }
    }

    fn snapshot(&self) -> State {
        State {
            visible: self.director.visible(),
            mode: self.director.activity(),
            colour: self.config.colour.as_str().to_owned(),
            pid: std::process::id(),
            uptime_secs: self.started.elapsed().as_secs(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            config_path: self.config_path.clone(),
            overlay: self.overlay_status.clone(),
            tracker: self.director.tracker_label(),
            tray: self.tray_status.clone(),
            motion: self.director.motion_label(),
            character: self.director.char_state().name().to_owned(),
            forced_state: self.director.forced().is_some(),
            outputs: self.director.outputs(),
            voice: self.conv.voice_status().to_owned(),
            pando: self.conv.pando_label(),
            memory: self.conv.memory_label(),
            conversation: self.conv.phase().as_str().to_owned(),
            last_transcript: self.conv.last_transcript().to_owned(),
            last_latency: self.conv.last_latency(),
            decision: self.conv.decision_label(),
        }
    }

    fn tray_model(&self) -> TrayModel {
        TrayModel {
            visible: self.director.visible(),
            colour: self.config.colour,
            listening: self.director.activity() == Mode::Listening,
            notice: self.notice.clone(),
        }
    }

    /// Feeds the conversation controller and carries out its effects (which may feed it
    /// again, e.g. a Pando request without a Pando task).
    fn converse(&mut self, ev: Event) {
        let mut queue = std::collections::VecDeque::from([ev]);
        while let Some(ev) = queue.pop_front() {
            let fx = self.conv.handle(ev, Instant::now());
            self.run_effects(fx, &mut queue);
        }
        self.director.set_activity(self.conv.mode());
        self.flush();
    }

    /// Conversation watchdog (about once a second).
    fn conv_tick(&mut self) {
        let fx = self.conv.tick(Instant::now());
        if !fx.is_empty() {
            let mut queue = std::collections::VecDeque::new();
            self.run_effects(fx, &mut queue);
            while let Some(ev) = queue.pop_front() {
                let fx = self.conv.handle(ev, Instant::now());
                self.run_effects(fx, &mut queue);
            }
            self.director.set_activity(self.conv.mode());
            self.flush();
        }
    }

    fn run_effects(&mut self, fx: Vec<Effect>, queue: &mut std::collections::VecDeque<Event>) {
        for e in fx {
            debug!(effect = ?e, "conversation effect");
            match e {
                Effect::StartListening => {
                    self.voice(VoiceCmd::Start);
                }
                Effect::StopListening => {
                    self.voice(VoiceCmd::Stop);
                }
                Effect::Speak { text, id } => {
                    if !self.voice(VoiceCmd::Speak(text, id)) {
                        queue.push_back(Event::Voice(VoiceEvent::SpeakingFinished(id)));
                    }
                }
                Effect::StopSpeaking => {
                    self.voice(VoiceCmd::StopSpeaking);
                }
                Effect::Ask { turn, mut ask } => {
                    let focus = self
                        .director
                        .focus()
                        .map(|(app_id, title)| Focus { app_id, title });
                    ask.context = conversation::app_context(focus, &self.config.context);
                    info!(turn, context = ?ask.context, facts = ask.facts.len(), "asking pando");
                    if !self.pando(PandoCmd::Ask { turn, ask }) {
                        queue.push_back(Event::AskFailed {
                            turn,
                            offline: true,
                            error: "pando task not running".to_owned(),
                        });
                    }
                }
                Effect::Decide { turn, req } => {
                    if !self.pando(PandoCmd::Decide { turn, req }) {
                        queue.push_back(Event::Decided {
                            turn,
                            result: DecisionResult {
                                verdict: Verdict::Unavailable {
                                    kind: "unreachable".to_owned(),
                                    detail: "pando task not running".to_owned(),
                                },
                                ms: 0,
                                model: None,
                            },
                        });
                    }
                }
                Effect::Cancel => {
                    self.pando(PandoCmd::Cancel);
                }
                Effect::Reset => {
                    self.pando(PandoCmd::Reset);
                }
                Effect::Show => self.director.set_visible(true),
                Effect::Hide => self.director.set_visible(false),
                Effect::Colour(c) => self.set_colour(c),
                Effect::React => self.director.react(),
                Effect::Notice(n) => self.notice = n,
            }
        }
    }

    /// Sends to the voice task; `false` when there is none.
    fn voice(&self, cmd: VoiceCmd) -> bool {
        self.voice_tx.as_ref().is_some_and(|t| t.send(cmd).is_ok())
    }

    /// Sends to the Pando task; `false` when there is none.
    fn pando(&self, cmd: PandoCmd) -> bool {
        self.pando_tx.as_ref().is_some_and(|t| t.send(cmd).is_ok())
    }

    /// Microphone / speech levels go straight to the scene (25–30 Hz).
    fn on_voice(&mut self, ev: VoiceEvent) {
        match ev {
            VoiceEvent::MicLevel(l) => self.set_levels((l, self.levels.1)),
            VoiceEvent::SpeechLevel(l) => self.set_levels((self.levels.0, l)),
            other => {
                if !matches!(other, VoiceEvent::Partial(_)) {
                    info!(event = ?other, "voice");
                }
                if matches!(other, VoiceEvent::SpeakingFinished(_)) {
                    self.levels.1 = 0.0;
                }
                self.converse(Event::Voice(other));
            }
        }
    }

    fn set_levels(&mut self, levels: (f32, f32)) {
        let levels = if self.conv.phase() == conversation::Phase::Listening {
            levels
        } else {
            (0.0, levels.1)
        };
        if levels == self.levels {
            return;
        }
        self.levels = levels;
        if let Some(o) = &self.overlay
            && let Some(mut p) = o.scene.get()
        {
            p.mic_level = levels.0;
            p.speech_level = levels.1;
            o.scene.set(p);
            o.handle.send(SceneControl::poke());
        }
    }

    /// IPC entry point: synchronous commands answer at once; `ask` / `say` answer when the
    /// turn ends.
    fn submit(&mut self, cmd: Command, reply: oneshot::Sender<Response>) {
        match cmd {
            Command::Ask { text, silent } => {
                if text.trim().is_empty() {
                    let _ = reply.send(Response::err("ask needs some text"));
                    return;
                }
                let (tx, rx) = oneshot::channel();
                self.converse(Event::Ask {
                    text,
                    silent,
                    reply: Some(tx),
                });
                defer_turn(rx, reply);
            }
            Command::Say { text } => {
                if text.trim().is_empty() {
                    let _ = reply.send(Response::err("say needs some text"));
                    return;
                }
                let (tx, rx) = oneshot::channel();
                self.converse(Event::Say {
                    text,
                    reply: Some(tx),
                });
                defer_turn(rx, reply);
            }
            Command::ReloadConfig => {
                let resp = match self.reload_config() {
                    Ok(summary) => {
                        info!(%summary, "config reloaded");
                        self.flush();
                        Response::ok_with_text(self.snapshot(), summary)
                    }
                    Err(e) => {
                        warn!("reload_config refused: {e}");
                        Response::err(e)
                    }
                };
                let _ = reply.send(resp);
            }
            Command::PandoModels => {
                let (tx, rx) = oneshot::channel();
                if !self.pando(PandoCmd::Models { reply: tx }) {
                    let _ = reply.send(Response::err("Pando is not running in this daemon"));
                    return;
                }
                tokio::spawn(async move {
                    let resp = match rx.await {
                        Ok(Ok(models)) => match serde_json::to_string(&models) {
                            Ok(text) => Response::text(text),
                            Err(e) => Response::err(e.to_string()),
                        },
                        Ok(Err(e)) => Response::err(e),
                        Err(_) => Response::err("Pando task stopped"),
                    };
                    let _ = reply.send(resp);
                });
            }
            Command::Memory { op, key } => {
                let resp = match self.conv.memory_command(&op, key.as_deref()) {
                    Ok(text) => Response::text(text),
                    Err(e) => Response::err(e),
                };
                let _ = reply.send(resp);
            }
            cmd => {
                let resp = match self.apply(&cmd) {
                    Ok(state) => {
                        if cmd == Command::Status {
                            debug!("status");
                        } else {
                            info!(
                                cmd = cmd.name(),
                                visible = state.visible,
                                mode = state.mode.as_str(),
                                character = %state.character,
                                "command"
                            );
                        }
                        Response::ok(state)
                    }
                    Err(e) => {
                        warn!(cmd = cmd.name(), "refused: {e}");
                        Response::err(e)
                    }
                };
                let _ = reply.send(resp);
            }
        }
    }

    /// Applies one IPC command. `Err` = refused (bad argument).
    fn apply(&mut self, cmd: &Command) -> Result<State, String> {
        match cmd {
            Command::Show => self.director.set_visible(true),
            Command::Hide => self.director.set_visible(false),
            Command::Toggle => {
                let v = self.director.visible();
                self.director.set_visible(!v);
            }
            Command::Talk => {
                self.director.set_visible(true);
                self.converse(Event::Talk);
            }
            Command::Status => {}
            Command::State { name } => {
                if name.trim().eq_ignore_ascii_case("auto") {
                    self.director.force(None);
                } else {
                    let st: CharState = name.parse().map_err(|e| format!("{e}"))?;
                    self.director.force(Some(st));
                }
            }
            Command::Colour { name } => {
                let c: Colour = name.parse().map_err(|e| format!("{e}"))?;
                self.set_colour(c);
            }
            Command::Say { .. }
            | Command::Ask { .. }
            | Command::Memory { .. }
            | Command::PandoModels
            | Command::ReloadConfig => {
                return Err(format!("{} is answered asynchronously", cmd.name()));
            }
        }
        self.flush();
        Ok(self.snapshot())
    }

    /// Re-reads `config.toml` (written by `pal-settings`) and applies what can change live.
    /// A file that does not parse is refused and the running config is kept.
    fn reload_config(&mut self) -> Result<String, String> {
        let text = fs::read_to_string(&self.config_path)
            .map_err(|e| format!("{}: {e}", self.config_path.display()))?;
        let new = Config::parse(&text, &self.config_path).map_err(|e| e.to_string())?;
        let plan = ReloadPlan::new(&self.config, &new);
        if let Some(on) = plan.logging {
            self.conv.set_memory_logging(on);
        }
        // Live fields take the new values; restart-only fields keep describing what runs.
        if plan.model {
            self.config.model.clone_from(&new.model);
            self.pando(PandoCmd::SetModel(new.model.clone()));
        }
        self.config.context = new.context.clone();
        self.config.memory.log_utterances = new.memory.log_utterances;
        self.config.hotkey_help.clone_from(&new.hotkey_help);
        self.config.colour = new.colour;
        if plan.colour.is_some() {
            self.apply_palette(new.colour);
        }
        Ok(plan.summary())
    }

    /// Live colour change, persisted to `config.toml`.
    fn set_colour(&mut self, c: Colour) {
        if self.config.colour != c {
            self.config.colour = c;
            if let Err(e) = self.save_colour(c) {
                warn!("colour changed but not saved: {e}");
            }
        }
        self.apply_palette(c);
    }

    /// Persists only the colour: the file may hold restart-only changes (from settings) that
    /// the running config does not have yet, so it is read back rather than overwritten.
    fn save_colour(&self, c: Colour) -> Result<(), pal_config::ConfigError> {
        let mut on_disk = match fs::read_to_string(&self.config_path) {
            Ok(text) => Config::parse(&text, &self.config_path).unwrap_or_else(|e| {
                warn!("{e}; saving the running config");
                self.config.clone()
            }),
            Err(_) => self.config.clone(),
        };
        on_disk.colour = c;
        on_disk.save(&self.config_path)
    }

    /// Pushes the palette of `c` to the overlay.
    fn apply_palette(&self, c: Colour) {
        if let Some(o) = &self.overlay
            && let Some(mut p) = o.scene.get()
        {
            p.palette = palette_of(c);
            o.scene.set(p);
            o.handle.send(SceneControl::poke());
        }
    }

    fn on_overlay(&mut self, ev: OverlayEvent) {
        match ev {
            OverlayEvent::Outputs(list) => {
                info!(count = list.len(), "outputs changed");
                self.director.on_outputs(list);
            }
            OverlayEvent::Clicked => {
                self.director.on_click();
                self.converse(Event::Talk);
            }
            OverlayEvent::DragStart { output, x, y } => self.director.on_drag_start(output, x, y),
            OverlayEvent::DragMove { output, x, y } => self.director.on_drag_move(output, x, y),
            OverlayEvent::Drop { output, x, y } => self.director.on_drop(output, x, y),
            OverlayEvent::Closed => {
                warn!("compositor closed the overlay surface; hidden until `pal show`");
                self.director.on_overlay_closed();
            }
        }
        self.flush();
    }

    fn on_overlay_gone(&mut self) {
        if self.overlay.take().is_some() {
            warn!("overlay thread ended; running headless");
            self.overlay_status = "unavailable: overlay thread ended".to_owned();
        }
    }

    fn on_tracker(&mut self, ev: TrackerEvent) {
        self.director.on_tracker(ev);
        self.flush();
    }

    fn tick(&mut self, dt: f32) {
        self.director.tick(dt);
        self.flush();
    }

    /// Sends the director's pending actions to the overlay (dropped when headless).
    fn flush(&mut self) {
        let actions = self.director.actions();
        let Some(o) = &self.overlay else {
            return;
        };
        for a in actions {
            match a {
                Action::Scene {
                    state,
                    velocity,
                    look_at,
                } => {
                    o.scene.set(SceneParams {
                        state,
                        palette: palette_of(self.config.colour),
                        velocity,
                        look_at,
                        mic_level: self.levels.0,
                        speech_level: self.levels.1,
                    });
                    o.handle.send(SceneControl::poke());
                }
                Action::Move { output, x, y } => {
                    o.handle.send(OverlayCommand::MoveFeetTo { output, x, y })
                }
                Action::Show => o.handle.send(OverlayCommand::Show),
                Action::Hide => o.handle.send(OverlayCommand::Hide),
            }
        }
    }
}

/// Answers an `ask` / `say` request when its turn report arrives.
fn defer_turn(rx: oneshot::Receiver<ipc::TurnReport>, reply: oneshot::Sender<Response>) {
    tokio::spawn(async move {
        let resp = match rx.await {
            Ok(report) => Response::turn(report),
            Err(_) => Response::err("the turn was dropped (daemon shutting down?)"),
        };
        let _ = reply.send(resp);
    });
}

/// Holds the single-instance lock and removes the socket on drop.
#[derive(Debug)]
struct Guard {
    _lock: File,
    socket: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.socket)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(socket = %self.socket.display(), "cannot remove socket: {e}");
        }
    }
}

/// Takes the lock file (another daemon holds it => error), then removes a stale socket.
fn acquire(paths: &Paths) -> Result<Guard> {
    if let Some(dir) = paths.socket.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)
        .with_context(|| format!("opening lock {}", paths.lock.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            bail!(
                "another pal daemon is already running (lock {} is held)",
                paths.lock.display()
            )
        }
        Err(fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("locking {}", paths.lock.display()));
        }
    }
    // We own the lock, so anything at the socket path is left over from a dead daemon.
    remove_stale_socket(&paths.socket)?;
    Ok(Guard {
        _lock: lock,
        socket: paths.socket.clone(),
    })
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            info!(socket = %path.display(), "removing stale socket");
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))
        }
        Ok(_) => bail!(
            "{} exists and is not a socket; refusing to replace it",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("checking {}", path.display())),
    }
}

/// Forwards a std receiver into the director channel on a plain thread (it may block in
/// `recv` forever, so it must not be a tokio blocking task that would delay runtime shutdown).
fn forward<T: Send + 'static>(
    name: &str,
    rx: std_mpsc::Receiver<T>,
    tx: mpsc::UnboundedSender<Input>,
    wrap: fn(T) -> Input,
    on_end: Option<Input>,
) -> Result<()> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            while let Ok(ev) = rx.recv() {
                if tx.send(wrap(ev)).is_err() {
                    return;
                }
            }
            if let Some(end) = on_end {
                let _ = tx.send(end);
            }
        })
        .with_context(|| format!("starting {name} thread"))?;
    Ok(())
}

/// Entry point of `pal daemon`.
pub fn run() -> Result<()> {
    let (config, config_path) = Config::load_default().context("loading config")?;
    info!(path = %config_path.display(), colour = config.colour.as_str(), "config loaded");
    let paths = ipc::paths().map_err(anyhow::Error::msg)?;
    let guard = acquire(&paths)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting tokio")?;
    let res = rt.block_on(serve(&paths.socket, config, config_path));
    rt.shutdown_timeout(Duration::from_secs(2));
    drop(guard);
    if res.is_ok() {
        info!("pal daemon stopped");
    }
    res
}

async fn serve(socket: &Path, config: Config, config_path: PathBuf) -> Result<()> {
    let listener =
        UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    // $XDG_RUNTIME_DIR is 0700 already; 0600 on the socket is defence in depth.
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 0600 {}", socket.display()))?;
    info!(socket = %socket.display(), pid = std::process::id(), "pal daemon listening");

    let (tx, rx) = mpsc::unbounded_channel::<Input>();

    // Overlay: optional (headless when it fails).
    let palette = palette_of(config.colour);
    let (scene, control) = CharacterScene::new(palette, u64::from(std::process::id()));
    let overlay = match pal_overlay::spawn(OverlayConfig::default(), Box::new(scene)) {
        Ok((handle, events)) => {
            forward(
                "pal-overlay-fwd",
                events,
                tx.clone(),
                Input::Overlay,
                Some(Input::OverlayGone),
            )?;
            info!("overlay started");
            Ok(Overlay {
                handle,
                scene: control,
            })
        }
        Err(e) => {
            warn!("overlay unavailable, running headless: {e}");
            Err(e.to_string())
        }
    };

    // Tracker: optional (screen-edge only when unavailable; it reports that as an event).
    match pal_tracker::spawn() {
        Ok(events) => forward("pal-tracker-fwd", events, tx.clone(), Input::Tracker, None)?,
        Err(e) => {
            warn!("cannot start the window tracker: {e}");
            let _ = tx.send(Input::Tracker(TrackerEvent::Unavailable(e.to_string())));
        }
    }

    // Conversation: memory (soft), voice (soft), Pando (always a task; offline is a state).
    let memory = services::open_memory(&config);
    match &memory {
        Ok(_) => info!("fast memory opened"),
        Err(e) => warn!("fast memory unavailable: {e}"),
    }
    let mut conv = Controller::new(memory, Box::new(services::SystemPorts));
    conv.set_decision(config.decision.enabled);
    let (voice_tx, voice_task) = match start_voice(&config, &tx) {
        Ok((vtx, task)) => (Some(vtx), Some(task)),
        Err(e) => {
            warn!("voice unavailable: {e}");
            conv.set_voice_off(&e);
            (None, None)
        }
    };
    let (pando_tx, pando_rx) = mpsc::unbounded_channel();
    let pando_task = tokio::spawn(pando_loop(
        services::pando_config(&config),
        Decider::new(config.decision.clone()),
        pando_rx,
        tx.clone(),
    ));

    let mut core = Core::new(config, config_path, overlay, conv);
    core.voice_tx = voice_tx;
    core.pando_tx = Some(pando_tx);
    let tray_tx = tx.clone();
    let tray = tray::spawn(
        core.tray_model(),
        Arc::new(move |ev| {
            let _ = tray_tx.send(Input::Tray(ev));
        }),
    );
    let (quit_tx, mut quit_rx) = watch::channel(false);
    let director = tokio::spawn(director_loop(core, rx, tray, quit_tx));

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing SIGTERM handler")?;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle(stream, tx).await {
                            debug!("connection ended: {e:#}");
                        }
                    });
                }
                Err(e) => warn!("accept failed: {e}"),
            },
            _ = tokio::signal::ctrl_c() => { info!("SIGINT, shutting down"); break; }
            _ = term.recv() => { info!("SIGTERM, shutting down"); break; }
            _ = quit_rx.changed() => { info!("quit requested, shutting down"); break; }
        }
    }
    drop(listener);
    let _ = tx.send(Input::Shutdown);
    if tokio::time::timeout(Duration::from_secs(4), director)
        .await
        .is_err()
    {
        warn!("director did not stop in time");
    }
    // The director dropped its senders: both tasks wind down (voice waits for the workers).
    if let Some(t) = voice_task
        && tokio::time::timeout(Duration::from_secs(4), t)
            .await
            .is_err()
    {
        warn!("voice did not stop in time");
    }
    if tokio::time::timeout(Duration::from_secs(3), pando_task)
        .await
        .is_err()
    {
        warn!("pando task did not stop in time");
    }
    Ok(())
}

/// Starts the voice engine and its task. `Err` = voice off (reason).
fn start_voice(
    config: &Config,
    tx: &mpsc::UnboundedSender<Input>,
) -> Result<(mpsc::UnboundedSender<VoiceCmd>, tokio::task::JoinHandle<()>), String> {
    let vc = services::voice_config(config)?;
    info!(
        stt = %vc.stt_worker.display(),
        tts = %vc.tts_worker.display(),
        models = %vc.models_dir.display(),
        voice = %vc.voice,
        "starting voice workers"
    );
    let (handle, mut events) = pal_voice::spawn(vc).map_err(|e| e.to_string())?;
    let etx = tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            if etx.send(Input::Voice(ev)).is_err() {
                break;
            }
        }
    });
    let (vtx, mut vrx) = mpsc::unbounded_channel::<VoiceCmd>();
    let task = tokio::spawn(async move {
        while let Some(cmd) = vrx.recv().await {
            match cmd {
                VoiceCmd::Start => handle.start_listening().await,
                VoiceCmd::Stop => handle.stop_listening().await,
                VoiceCmd::Speak(text, id) => handle.speak(text, id).await,
                VoiceCmd::StopSpeaking => handle.stop_speaking().await,
            }
        }
        handle.shutdown().await;
        debug!("voice stopped");
    });
    Ok((vtx, task))
}

/// Owns the Pando conversation: requests one at a time, each reply pumped back to the
/// director tagged with its turn, status changes forwarded.
async fn pando_loop(
    cfg: pal_pando::PandoConfig,
    decider: Decider,
    mut rx: mpsc::UnboundedReceiver<PandoCmd>,
    tx: mpsc::UnboundedSender<Input>,
) {
    let decider = Arc::new(decider);
    let conv = match pal_pando::Conversation::connect(cfg).await {
        Ok(c) => c,
        Err(e) => {
            let reason = e.to_string();
            warn!("pando conversation unavailable: {reason}");
            let _ = tx.send(Input::Pando(PandoStatus::Offline {
                reason: reason.clone(),
            }));
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    PandoCmd::Ask { turn, .. } => {
                        let _ = tx.send(Input::AskFailed {
                            turn,
                            offline: true,
                            error: reason.clone(),
                        });
                    }
                    // A `[decision] base_url` override may still answer without Pando.
                    PandoCmd::Decide { turn, req } => {
                        let r = reason.clone();
                        spawn_decision(&decider, &tx, turn, req, move || async move { Err(r) });
                    }
                    PandoCmd::Models { reply } => {
                        let _ = reply.send(Err(reason.clone()));
                    }
                    PandoCmd::Cancel | PandoCmd::Reset | PandoCmd::SetModel(_) => {}
                }
            }
            return;
        }
    };
    if decider.enabled() {
        let (d, c, dtx) = (decider.clone(), conv.clone(), tx.clone());
        tokio::spawn(async move {
            let status = d.refresh(|| fetch_decision_config(c)).await;
            info!(%status, "system one");
            let ready = status.starts_with("ready");
            let _ = dtx.send(Input::DecisionStatus(status));
            if ready {
                // Loads a local model (Ollama keep_alive) before the first real turn.
                match d.warm_up().await {
                    Ok(t) => info!(ms = t.as_millis(), "system one warm-up"),
                    Err(e) => warn!("system one warm-up failed: {e}"),
                }
            }
        });
    } else {
        let _ = tx.send(Input::DecisionStatus("off (disabled in config)".to_owned()));
    }
    let mut watch = conv.status_watch();
    let _ = tx.send(Input::Pando(watch.current()));
    let stx = tx.clone();
    let watcher = tokio::spawn(async move {
        while let Some(s) = watch.changed().await {
            info!(status = ?s, "pando status");
            if stx.send(Input::Pando(s)).is_err() {
                break;
            }
        }
    });
    while let Some(cmd) = rx.recv().await {
        match cmd {
            PandoCmd::Ask { turn, ask } => match conv.ask(ask).await {
                Ok(mut replies) => {
                    let rtx = tx.clone();
                    tokio::spawn(async move {
                        while let Some(ev) = replies.recv().await {
                            if rtx.send(Input::Reply { turn, ev }).is_err() {
                                break;
                            }
                        }
                    });
                }
                Err(e) => {
                    let offline = matches!(e, pal_pando::Error::Offline(_));
                    warn!(turn, "pando ask failed: {e}");
                    let _ = tx.send(Input::AskFailed {
                        turn,
                        offline,
                        error: e.to_string(),
                    });
                }
            },
            PandoCmd::Decide { turn, req } => {
                let c = conv.clone();
                spawn_decision(&decider, &tx, turn, req, move || fetch_decision_config(c));
            }
            PandoCmd::Models { reply } => {
                let c = conv.clone();
                tokio::spawn(async move {
                    let r = c
                        .list_models()
                        .await
                        .map(|l| model_choices(&l))
                        .map_err(|e| e.to_string());
                    let _ = reply.send(r);
                });
            }
            PandoCmd::SetModel(model) => {
                info!(?model, "pando model changed");
                conv.set_model(model);
            }
            PandoCmd::Cancel => conv.cancel().await,
            PandoCmd::Reset => {
                if let Err(e) = conv.reset().await {
                    warn!("pando reset failed: {e}");
                }
            }
        }
    }
    conv.cancel().await;
    watcher.abort();
}

/// Most models `pando_models` reports (keeps the IPC answer well under its line limit).
const MAX_MODEL_CHOICES: usize = 300;

/// Pando's model list as Pal offers it: concrete models only (no `auto` routers), in
/// Pando's order. Pando's `fast` badge is not used: nearly every model carries it.
fn model_choices(list: &pal_pando::ModelList) -> Vec<ipc::ModelChoice> {
    list.models
        .iter()
        .filter(|m| !m.id.is_empty() && m.provider != "auto" && !m.id.ends_with(".auto"))
        .take(MAX_MODEL_CHOICES)
        .map(|m| ipc::ModelChoice {
            id: m.id.clone(),
            name: m.name.clone(),
            provider: m.provider.clone(),
        })
        .collect()
}

/// Pando's decision-model config, for [`Decider`].
async fn fetch_decision_config(
    conv: pal_pando::Conversation,
) -> std::result::Result<pal_pando::DecisionModelConfig, String> {
    conv.decision_model_config()
        .await
        .map_err(|e| e.to_string())
}

/// Runs one System One decision in its own task and reports it to the director.
fn spawn_decision<F, Fut>(
    decider: &Arc<Decider>,
    tx: &mpsc::UnboundedSender<Input>,
    turn: u64,
    req: DecideRequest,
    fetch: F,
) where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = std::result::Result<pal_pando::DecisionModelConfig, String>>
        + Send,
{
    let (d, tx) = (decider.clone(), tx.clone());
    tokio::spawn(async move {
        let result = d.decide(&req, fetch).await;
        let _ = tx.send(Input::Decided { turn, result });
    });
}

/// The single task that owns [`Core`]. Ticks at 60 Hz only while the director needs it.
async fn director_loop(
    mut core: Core,
    mut rx: mpsc::UnboundedReceiver<Input>,
    tray: TrayHandle,
    quit: watch::Sender<bool>,
) {
    core.flush();
    let mut interval = tokio::time::interval(Duration::from_secs_f32(TICK_SECS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_tick: Option<Instant> = None;
    let mut watchdog = tokio::time::interval(Duration::from_secs(1));
    watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tray_model = core.tray_model();
    loop {
        let ticking = core.director.needs_tick();
        if !ticking {
            last_tick = None;
        }
        tokio::select! {
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                match msg {
                    Input::Overlay(ev) => core.on_overlay(ev),
                    Input::OverlayGone => core.on_overlay_gone(),
                    Input::Tracker(ev) => core.on_tracker(ev),
                    Input::Ipc(cmd, reply) => core.submit(cmd, reply),
                    Input::Voice(ev) => core.on_voice(ev),
                    Input::Reply { turn, ev } => core.converse(Event::Reply { turn, ev }),
                    Input::AskFailed { turn, offline, error } => {
                        core.converse(Event::AskFailed { turn, offline, error });
                    }
                    Input::Pando(s) => core.converse(Event::Pando(s)),
                    Input::Decided { turn, result } => {
                        core.converse(Event::Decided { turn, result });
                    }
                    Input::DecisionStatus(s) => core.converse(Event::DecisionStatus(s)),
                    Input::Tray(TrayEvent::Status(s)) => core.tray_status = s,
                    Input::Tray(TrayEvent::Settings) => match crate::settings::spawn() {
                        Ok(path) => info!(path = %path.display(), "tray: settings opened"),
                        Err(e) => warn!("tray: cannot open settings: {e}"),
                    },
                    Input::Tray(TrayEvent::Quit) => {
                        info!("tray: quit");
                        let _ = quit.send(true);
                    }
                    Input::Tray(ev) => {
                        let cmd = match ev {
                            TrayEvent::ToggleVisible => Command::Toggle,
                            TrayEvent::Talk => Command::Talk,
                            TrayEvent::Colour(c) => Command::Colour { name: c.as_str().to_owned() },
                            TrayEvent::Quit | TrayEvent::Settings | TrayEvent::Status(_) => {
                                Command::Status
                            }
                        };
                        info!(cmd = cmd.name(), "tray action");
                        if let Err(e) = core.apply(&cmd) {
                            warn!("tray action refused: {e}");
                        }
                    }
                    Input::Shutdown => break,
                }
            }
            _ = interval.tick(), if ticking => {
                let now = Instant::now();
                let dt = last_tick.map_or(TICK_SECS, |t| now.duration_since(t).as_secs_f32());
                last_tick = Some(now);
                core.tick(dt.min(0.1));
            }
            _ = watchdog.tick() => core.conv_tick(),
        }
        let m = core.tray_model();
        if m != tray_model {
            tray_model = m.clone();
            tray.update(m);
        }
    }
    shutdown(core, rx, tray).await;
}

/// Stops the overlay (waits briefly for its thread) and the tray.
async fn shutdown(mut core: Core, mut rx: mpsc::UnboundedReceiver<Input>, tray: TrayHandle) {
    if let Some(o) = core.overlay.take() {
        o.handle.send(OverlayCommand::Quit);
        let wait = async {
            while let Some(msg) = rx.recv().await {
                if matches!(msg, Input::OverlayGone) {
                    break;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .is_err()
        {
            warn!("overlay did not stop in time");
        } else {
            debug!("overlay stopped");
        }
    }
    tray.shutdown().await;
}

/// Serves request lines on one connection until EOF.
async fn handle(stream: UnixStream, tx: mpsc::UnboundedSender<Input>) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    let mut line = String::new();
    loop {
        line.clear();
        // +1 so an over-long line is detected instead of silently split.
        let n = (&mut rd)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_line(&mut line)
            .await?;
        if n == 0 {
            return Ok(());
        }
        let too_long = n > MAX_LINE_BYTES;
        let resp = if too_long {
            Response::err(ipc::ProtoError::TooLong.to_string())
        } else {
            respond(line.trim_end(), &tx).await
        };
        wr.write_all(ipc::encode(&resp)?.as_bytes()).await?;
        if too_long {
            return Ok(());
        }
    }
}

async fn respond(line: &str, tx: &mpsc::UnboundedSender<Input>) -> Response {
    match ipc::decode_request(line) {
        Ok(Request { cmd, .. }) => {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx.send(Input::Ipc(cmd, reply_tx)).is_err() {
                return Response::err("daemon is shutting down");
            }
            reply_rx
                .await
                .unwrap_or_else(|_| Response::err("daemon is shutting down"))
        }
        Err(e) => {
            warn!("bad request: {e}");
            Response::err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use pal_overlay::OutputInfo;

    use super::*;

    #[derive(Debug)]
    struct NoPorts;

    impl conversation::Ports for NoPorts {
        fn launch_app(&mut self, name: &str) -> Result<String, String> {
            Err(format!("no {name} in tests"))
        }
        fn local_time(&self) -> (u32, u32) {
            (9, 30)
        }
    }

    #[test]
    fn model_choices_drop_routers() {
        let m = |id: &str, provider: &str, badges: &[&str]| pal_pando::ModelInfo {
            id: id.to_owned(),
            name: id.to_uppercase(),
            provider: provider.to_owned(),
            badges: badges.iter().map(|b| (*b).to_owned()).collect(),
            ..pal_pando::ModelInfo::default()
        };
        let list = pal_pando::ModelList {
            models: vec![
                m("auto", "auto", &["auto"]),
                m("copilot.gpt-6-luna", "copilot", &["fast", "cost"]),
                m("copilot.auto", "copilot", &["fast"]),
                m("copilot.big", "copilot", &["reasoning"]),
            ],
            ..pal_pando::ModelList::default()
        };
        let got = model_choices(&list);
        let ids: Vec<_> = got.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["copilot.gpt-6-luna", "copilot.big"]);
        assert_eq!(got[0].name, "COPILOT.GPT-6-LUNA");
    }

    fn controller() -> Controller {
        let mem = pal_memory::Memory::open_in_memory(pal_memory::MemoryOptions::default())
            .map_err(|e| e.to_string());
        Controller::new(mem, Box::new(NoPorts))
    }

    fn core_at(path: PathBuf) -> Core {
        let mut c = Core::new(
            Config::default(),
            path,
            Err("no Wayland in tests".to_owned()),
            controller(),
        );
        c.on_voice(VoiceEvent::Ready);
        c.converse(Event::Pando(PandoStatus::Online {
            version: "v1.6.0".into(),
        }));
        c
    }

    fn core() -> Core {
        core_at(PathBuf::from("/nonexistent/pal-test/config.toml"))
    }

    #[test]
    fn commands_change_state() -> Result<(), String> {
        let mut c = core();
        assert!(!c.apply(&Command::Hide)?.visible);
        assert!(c.apply(&Command::Toggle)?.visible);
        assert!(!c.apply(&Command::Toggle)?.visible);
        let st = c.apply(&Command::Talk)?;
        assert!(st.visible);
        assert_eq!(st.mode, Mode::Listening);
        assert_eq!(st.character, "listening");
        assert_eq!(st.conversation, "listening");
        // Second talk: waiting for the transcript (drawn as thinking).
        let st = c.apply(&Command::Talk)?;
        assert_eq!(st.conversation, "transcribing");
        assert_eq!(st.mode, Mode::Thinking);
        c.on_voice(VoiceEvent::Final(String::new()));
        let st = c.apply(&Command::Status)?;
        assert_eq!(st.mode, Mode::Idle);
        assert_eq!(st.character, "surprised", "didn't-hear reaction");
        assert_eq!(st.voice, "ready");
        assert!(st.pando.starts_with("online"));
        assert!(st.memory.starts_with("ok"));
        let st = c.apply(&Command::Status)?;
        assert_eq!(st.colour, "alamo");
        assert!(st.overlay.starts_with("unavailable"));
        assert!(st.motion.starts_with("unplaced"));
        Ok(())
    }

    #[test]
    fn state_command_forces_and_auto_releases() -> Result<(), String> {
        let mut c = core();
        let st = c.apply(&Command::State {
            name: "thinking".into(),
        })?;
        assert_eq!(st.character, "thinking");
        assert!(st.forced_state);
        assert!(
            c.apply(&Command::State {
                name: "dancing".into()
            })
            .is_err()
        );
        let st = c.apply(&Command::State {
            name: "auto".into(),
        })?;
        assert_eq!(st.character, "idle");
        assert!(!st.forced_state);
        Ok(())
    }

    #[test]
    fn colour_command_changes_and_persists() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let mut c = core_at(path.clone());
        let st = c.apply(&Command::Colour {
            name: "Menta".into(),
        })?;
        assert_eq!(st.colour, "menta");
        assert_eq!(Config::load_or_create(&path)?.colour, Colour::Menta);
        assert!(
            c.apply(&Command::Colour {
                name: "pink".into()
            })
            .is_err()
        );
        assert_eq!(c.tray_model().colour, Colour::Menta);
        Ok(())
    }

    #[test]
    fn status_reports_outputs_and_motion() -> Result<(), String> {
        let mut c = core();
        c.on_overlay(OverlayEvent::Outputs(vec![OutputInfo {
            name: "DP-1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.25,
        }]));
        c.on_tracker(TrackerEvent::Unavailable("not COSMIC".into()));
        let st = c.apply(&Command::Status)?;
        assert_eq!(st.outputs.len(), 1);
        assert_eq!(st.motion, "resting on DP-1");
        assert!(st.tracker.contains("not COSMIC"));
        c.on_overlay(OverlayEvent::Clicked);
        assert_eq!(c.apply(&Command::Status)?.mode, Mode::Listening);
        Ok(())
    }

    #[tokio::test]
    async fn ask_say_and_memory_over_ipc() -> Result<(), String> {
        let mut c = core();
        // Local intent: answered without Pando (no Pando task here: it would fail offline).
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Ask {
                text: "qué hora es".into(),
                silent: false,
            },
            tx,
        );
        let r = rx.await.map_err(|e| e.to_string())?;
        let t = r.turn.ok_or("no turn report")?;
        assert_eq!(t.route, "local:time");
        assert_eq!(t.answer, "Son las nueve y media de la mañana.");
        // A Pando question without a Pando task: offline notice, character offline.
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Ask {
                text: "Di hola en una frase".into(),
                silent: true,
            },
            tx,
        );
        let t = rx.await.map_err(|e| e.to_string())?.turn.ok_or("no turn")?;
        assert_eq!(t.route, "offline");
        assert_eq!(t.answer, conversation::say::OFFLINE);
        // Learning + memory list.
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Ask {
                text: "recuerda que mi proyecto principal es Pando".into(),
                silent: true,
            },
            tx,
        );
        assert_eq!(
            rx.await.map_err(|e| e.to_string())?.turn.map(|t| t.route),
            Some("local:remember".to_owned())
        );
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Memory {
                op: "list".into(),
                key: None,
            },
            tx,
        );
        let text = rx
            .await
            .map_err(|e| e.to_string())?
            .text
            .unwrap_or_default();
        assert!(text.contains("mi proyecto principal es Pando"), "{text}");
        // Say.
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Say {
                text: "Hola, soy Pal".into(),
            },
            tx,
        );
        let t = rx.await.map_err(|e| e.to_string())?.turn.ok_or("no turn")?;
        assert_eq!(
            (t.route.as_str(), t.answer.as_str()),
            ("say", "Hola, soy Pal")
        );
        // Empty ask is refused.
        let (tx, rx) = oneshot::channel();
        c.submit(
            Command::Ask {
                text: " ".into(),
                silent: true,
            },
            tx,
        );
        assert!(!rx.await.map_err(|e| e.to_string())?.ok);
        Ok(())
    }

    #[tokio::test]
    async fn respond_reports_errors_and_routes_commands() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let r = respond("{\"v\":9,\"cmd\":\"show\"}", &tx).await;
        assert!(!r.ok);
        assert!(r.error.is_some_and(|e| e.contains("version 9")));
        let server = tokio::spawn(async move {
            let mut c = core();
            while let Some(Input::Ipc(cmd, reply)) = rx.recv().await {
                c.submit(cmd, reply);
            }
        });
        assert!(respond("{\"v\":1,\"cmd\":\"hide\"}", &tx).await.ok);
        let r = respond("{\"v\":1,\"cmd\":\"state\",\"name\":\"nope\"}", &tx).await;
        assert!(!r.ok);
        drop(tx);
        let _ = server.await;
    }

    #[test]
    fn single_instance_and_stale_socket() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths {
            socket: dir.path().join("pal.sock"),
            lock: dir.path().join("pal.lock"),
        };
        // A stale socket from a dead daemon is removed.
        drop(std::os::unix::net::UnixListener::bind(&paths.socket)?);
        assert!(paths.socket.exists());
        let g = acquire(&paths)?;
        assert!(!paths.socket.exists());
        // A second daemon is refused while the first holds the lock.
        assert!(acquire(&paths).is_err());
        drop(g);
        assert!(acquire(&paths).is_ok());
        // A regular file at the socket path is never deleted.
        fs::write(&paths.socket, b"keep")?;
        assert!(acquire(&paths).is_err());
        Ok(())
    }
}
