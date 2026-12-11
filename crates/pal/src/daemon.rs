//! The `pal daemon` process: config, single-instance guard, IPC server, and the director task
//! that wires the overlay, the window tracker, the tray and IPC commands together.
//!
//! Threads and tasks:
//! - overlay thread (`pal-overlay`) and tracker thread (`pal-tracker`), each with its own
//!   Wayland connection; their std `mpsc` events are forwarded into one tokio channel by two
//!   small forwarder threads;
//! - one director task owning [`Core`] (director + perch + config); every input (overlay,
//!   tracker, tray, IPC) is a message to it, so there is no shared mutable state;
//! - the tray task (`ksni`, optional) and one task per IPC connection.
//!
//! Failure policy: no overlay → headless (state still changes, `status` says why); no tracker
//! → screen-edge only; no tray → retried in the background.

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
use pal_tracker::TrackerEvent;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::director::{Action, Director, TICK_SECS};
use crate::ipc::{self, Command, MAX_LINE_BYTES, Mode, Paths, Request, Response, State};
use crate::scene::{CharacterScene, SceneControl, SceneParams};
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
    Shutdown,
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
}

impl Core {
    fn new(config: Config, config_path: PathBuf, overlay: Result<Overlay, String>) -> Self {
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
        }
    }

    fn tray_model(&self) -> TrayModel {
        TrayModel {
            visible: self.director.visible(),
            colour: self.config.colour,
            listening: self.director.activity() == Mode::Listening,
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
                let m = self.director.talk();
                // M1 stub: voice arrives in M2.
                info!(mode = m.as_str(), "talk (voice not implemented yet)");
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
        }
        self.flush();
        Ok(self.snapshot())
    }

    /// Live colour change, persisted to `config.toml`.
    fn set_colour(&mut self, c: Colour) {
        if self.config.colour != c {
            self.config.colour = c;
            if let Err(e) = self.config.save(&self.config_path) {
                warn!("colour changed but not saved: {e}");
            }
        }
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

    let core = Core::new(config, config_path, overlay);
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
    Ok(())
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
                    Input::Ipc(cmd, reply) => {
                        let resp = match core.apply(&cmd) {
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
                    Input::Tray(TrayEvent::Status(s)) => core.tray_status = s,
                    Input::Tray(TrayEvent::Quit) => {
                        info!("tray: quit");
                        let _ = quit.send(true);
                    }
                    Input::Tray(ev) => {
                        let cmd = match ev {
                            TrayEvent::ToggleVisible => Command::Toggle,
                            TrayEvent::Talk => Command::Talk,
                            TrayEvent::Colour(c) => Command::Colour { name: c.as_str().to_owned() },
                            TrayEvent::Quit | TrayEvent::Status(_) => Command::Status,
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
        }
        let m = core.tray_model();
        if m != tray_model {
            tray_model = m;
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

    fn core() -> Core {
        Core::new(
            Config::default(),
            PathBuf::from("/nonexistent/pal-test/config.toml"),
            Err("no Wayland in tests".to_owned()),
        )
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
        assert_eq!(c.apply(&Command::Talk)?.mode, Mode::Idle);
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
        let mut c = Core::new(Config::default(), path.clone(), Err("headless".into()));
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
    async fn respond_reports_errors_and_routes_commands() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let r = respond("{\"v\":9,\"cmd\":\"show\"}", &tx).await;
        assert!(!r.ok);
        assert!(r.error.is_some_and(|e| e.contains("version 9")));
        let server = tokio::spawn(async move {
            let mut c = core();
            while let Some(Input::Ipc(cmd, reply)) = rx.recv().await {
                let _ = reply.send(match c.apply(&cmd) {
                    Ok(s) => Response::ok(s),
                    Err(e) => Response::err(e),
                });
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
