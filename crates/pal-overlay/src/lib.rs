//! Pando Pal overlay: one `zwlr_layer_shell_v1` surface on its own thread.
//!
//! The overlay owns a Wayland connection (from `WAYLAND_DISPLAY`) and a calloop event loop on
//! a dedicated thread. It renders a [`Scene`] with tiny-skia into `wl_shm` buffers at the
//! output scale, keeps the input region equal to [`Scene::hit_region`] (everything else is
//! click-through), and reports pointer gestures and outputs as [`OverlayEvent`]s.
//!
//! - Commands go in through [`OverlayHandle::send`] (a calloop channel: cheap, thread-safe,
//!   `Clone`). Dropping every handle stops the overlay, like [`OverlayCommand::Quit`].
//! - Events come out through a `std::sync::mpsc::Receiver`. From tokio, read it in
//!   `spawn_blocking` (or a plain thread) and forward to an async channel. The receiver
//!   disconnects when the overlay thread ends (after `Quit`, or on a fatal Wayland error).
//! - The overlay starts **hidden**: send `MoveFeetTo` then `Show` once `Outputs` arrives.
//! - `Hide` destroys the layer surface (no buffers, no frames, no input); `Show` recreates it
//!   at the last position. Moving to another output also recreates it.
//! - All positions are output-local logical pixels plus the output name (`wl_output.name`).
//!
//! No Wayland type crosses this API. `tiny_skia` is re-exported because [`Scene`] uses it.

mod logic;
mod wayland;

use std::sync::mpsc;
use std::thread;

pub use tiny_skia;
pub use tiny_skia::Rect;

use smithay_client_toolkit::reexports::calloop::channel as cchannel;

/// What the overlay draws. Runs on the overlay thread.
pub trait Scene: Send + 'static {
    /// Advance the animation by `dt` seconds. Returns true while another frame is needed.
    fn step(&mut self, dt: f32) -> bool;
    /// Draw the canvas into `pixmap` (cleared to transparent, premultiplied RGBA). `pixmap`
    /// is `canvas × scale` pixels; apply `Transform::from_scale(scale, scale)` to draw in
    /// logical canvas coordinates. With a size factor below 1 the overlay passes
    /// `scale × size` and a pixmap that only holds the scaled canvas.
    fn render(&self, pixmap: &mut tiny_skia::PixmapMut, scale: f32);
    /// Clickable areas in canvas logical coordinates (the overlay applies the size factor).
    /// Everything else is click-through.
    fn hit_region(&self) -> Vec<Rect>;
}

/// Overlay geometry and pacing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayConfig {
    /// Logical side of the square canvas (the layer surface size).
    pub canvas: f32,
    /// The character's anchor ("feet") inside the canvas, logical px.
    pub feet: (f32, f32),
    /// Frame rate while animating and not moving (60 fps while dragging or moving).
    pub idle_fps: u32,
    /// Size factor applied to the canvas, the feet and the scene (see [`clamp_size`]).
    pub size: f32,
}

impl OverlayConfig {
    /// Logical side of the surface: `canvas × size`.
    pub fn side(&self) -> f32 {
        self.canvas * clamp_size(self.size)
    }

    /// The feet inside the scaled surface: `feet × size`.
    pub fn scaled_feet(&self) -> (f32, f32) {
        let k = clamp_size(self.size);
        (self.feet.0 * k, self.feet.1 * k)
    }
}

/// Smallest size factor the overlay accepts.
pub const MIN_SIZE: f32 = 0.2;

/// `size` clamped to `[MIN_SIZE, 1.0]` (1.0 when not finite).
pub fn clamp_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_SIZE, 1.0)
    } else {
        1.0
    }
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            canvas: 192.0,
            feet: (96.0, 176.0),
            idle_fps: 30,
            size: 1.0,
        }
    }
}

/// Closure run on the scene by [`OverlayCommand::WithScene`].
pub type SceneFn = Box<dyn FnOnce(&mut dyn Scene) + Send>;

/// Requests to the overlay thread.
pub enum OverlayCommand {
    /// Map the surface (on the last requested output and position).
    Show,
    /// Destroy the surface. Any gesture in progress ends without an event.
    Hide,
    /// Put the feet at `(x, y)` on `output` (output-local logical px). Horizontally the canvas
    /// stays inside the output; vertically the feet are clamped to `[24, height]` and the
    /// canvas may overflow the output.
    /// A different output recreates the surface there. An unknown output name is remembered
    /// and applied when that output appears; meanwhile the compositor picks the output.
    MoveFeetTo { output: String, x: f32, y: f32 },
    /// Change the size factor ([`OverlayConfig::size`]): the surface is recreated at the new
    /// size with the feet where they were.
    SetSize(f32),
    /// Run a closure on the scene, on the overlay thread, then redraw.
    WithScene(SceneFn),
    /// Redraw now (and resume stepping the scene).
    Redraw,
    /// Stop the overlay thread.
    Quit,
}

impl std::fmt::Debug for OverlayCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Show => f.write_str("Show"),
            Self::Hide => f.write_str("Hide"),
            Self::MoveFeetTo { output, x, y } => f
                .debug_struct("MoveFeetTo")
                .field("output", output)
                .field("x", x)
                .field("y", y)
                .finish(),
            Self::SetSize(k) => f.debug_tuple("SetSize").field(k).finish(),
            Self::WithScene(_) => f.write_str("WithScene(..)"),
            Self::Redraw => f.write_str("Redraw"),
            Self::Quit => f.write_str("Quit"),
        }
    }
}

/// A connected output, in the compositor's logical space.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputInfo {
    /// `wl_output.name`, e.g. `DP-1`.
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Effective scale (physical mode width / logical width; integer scale as fallback).
    pub scale: f64,
}

/// Notifications from the overlay thread. Positions are feet positions, output-local.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayEvent {
    /// Full output list, at start and after any hotplug or change. May be empty.
    Outputs(Vec<OutputInfo>),
    /// Left press and release on the body without moving more than 4 px.
    Clicked,
    DragStart {
        output: String,
        x: f32,
        y: f32,
    },
    DragMove {
        output: String,
        x: f32,
        y: f32,
    },
    Drop {
        output: String,
        x: f32,
        y: f32,
    },
    /// The compositor closed the surface. It stays hidden until the next `Show`.
    Closed,
}

/// Errors starting the overlay.
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("cannot connect to Wayland: {0}")]
    Connect(String),
    #[error("required Wayland global missing: {0}")]
    MissingGlobal(&'static str),
    #[error("Wayland setup failed: {0}")]
    Setup(String),
    #[error("cannot start overlay thread: {0}")]
    Thread(String),
}

/// Thread-safe, cloneable handle to the overlay thread.
#[derive(Clone)]
pub struct OverlayHandle {
    tx: cchannel::Sender<OverlayCommand>,
}

impl std::fmt::Debug for OverlayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverlayHandle").finish_non_exhaustive()
    }
}

impl OverlayHandle {
    /// Queue a command. Silently ignored once the overlay thread has stopped.
    pub fn send(&self, cmd: OverlayCommand) {
        if self.tx.send(cmd).is_err() {
            tracing::debug!("overlay thread gone; command dropped");
        }
    }
}

/// Start the overlay thread. Fails if there is no Wayland connection or no layer-shell.
pub fn spawn(
    cfg: OverlayConfig,
    scene: Box<dyn Scene>,
) -> Result<(OverlayHandle, mpsc::Receiver<OverlayEvent>), OverlayError> {
    let (cmd_tx, cmd_rx) = cchannel::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("pal-overlay".into())
        .spawn(move || wayland::run(cfg, scene, cmd_rx, ev_tx, ready_tx))
        .map_err(|e| OverlayError::Thread(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok((OverlayHandle { tx: cmd_tx }, ev_rx)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(OverlayError::Thread(
            "overlay thread exited during setup".into(),
        )),
    }
}
