//! Director: where the character is and what it is doing (pure logic, fake-time testable).
//!
//! The director owns the [`Perch`] table and turns overlay gestures, tracker events and user
//! commands into overlay actions ([`Action`]): feet position, show/hide and the character's
//! state and inputs. It has no clock: the daemon calls [`Director::tick`] at 60 Hz only while
//! [`Director::needs_tick`] is true, so a resting character costs no director wake-ups.
//!
//! Motion modes:
//! - `Resting` on the bottom edge of an output (feet y = output height − [`REST_INSET`]);
//! - `Perched` on a window: the feet follow [`Perch::anchor`] through a critically damped
//!   spring (interactive resizes send no geometry, the spring smooths the final jump);
//! - `PerchHidden`: the anchor is hidden (minimised, other workspace, fullscreen app,
//!   occluded): the overlay is hidden until the anchor is visible again;
//! - `Falling` with gravity to the bottom edge, then `Resting` (landing squash is played by
//!   the character when it leaves `CharState::Falling`);
//! - `Dragging`: the feet follow the pointer exactly;
//! - `Surprised`: the perched window closed; a short jump, then `Falling`.
//!
//! Coordinates are output-local logical pixels plus the output name.

use pal_character::{CharState, FEET, Spring};
use pal_overlay::OutputInfo;
use pal_tracker::TrackerEvent;
use pal_tracker::perch::{AnchorState, HiddenReason, Perch, PerchEvent};

use crate::ipc::{Mode, OutputSummary};

/// Gap between the feet and the output's bottom edge when resting (logical px).
pub const REST_INSET: f32 = 8.0;
/// Initial feet x, measured from the right edge of the first output.
pub const START_FROM_RIGHT: f32 = 160.0;
/// Gravity while falling (logical px/s²).
pub const GRAVITY: f32 = 2500.0;
/// Maximum fall speed (logical px/s).
pub const MAX_FALL_SPEED: f32 = 3000.0;
/// How long the surprised jump lasts before falling (s).
pub const SURPRISE_SECS: f32 = 0.6;
/// Natural frequency of the perch-follow spring (rad/s).
pub const FOLLOW_OMEGA: f32 = 16.0;
/// Duration of the "didn't get that" reaction (s).
pub const REACT_SECS: f32 = 0.5;
/// Tick period used by the daemon (s).
pub const TICK_SECS: f32 = 1.0 / 60.0;

/// Where the character is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Motion {
    /// No output known yet: nothing is shown.
    Unplaced,
    Resting,
    Perched {
        id: u64,
    },
    PerchHidden {
        id: u64,
        reason: HiddenReason,
    },
    Falling,
    Dragging,
    Surprised {
        left: f32,
    },
}

/// What the daemon must tell the overlay. Emitted by [`Director::actions`], in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Character state and inputs changed.
    Scene {
        state: CharState,
        velocity: (f32, f32),
        look_at: Option<(f32, f32)>,
    },
    /// Put the feet at `(x, y)` on `output`.
    Move {
        output: String,
        x: f32,
        y: f32,
    },
    Show,
    Hide,
}

#[derive(Debug, Clone, PartialEq)]
enum TrackerStatus {
    Running,
    Unavailable(String),
}

type SceneKey = (CharState, (f32, f32), Option<(f32, f32)>);

#[derive(Debug, Default)]
struct Sent {
    pos: Option<(String, f32, f32)>,
    shown: bool,
    scene: Option<SceneKey>,
}

/// Motion and character-state logic. See the module docs.
#[derive(Debug)]
pub struct Director {
    perch: Perch,
    outputs: Vec<OutputInfo>,
    output: String,
    pos: (f32, f32),
    vel: (f32, f32),
    motion: Motion,
    follow: (Spring, Spring),
    drag_prev: (f32, f32),
    activity: Mode,
    forced: Option<CharState>,
    user_visible: bool,
    tracker: TrackerStatus,
    sent: Sent,
    /// Seconds left of the reaction started by [`Director::react`].
    react_left: f32,
}

impl Director {
    /// New director; `visible` is the user's initial show/hide choice.
    pub fn new(visible: bool) -> Self {
        Self {
            perch: Perch::new(),
            outputs: Vec::new(),
            output: String::new(),
            pos: (0.0, 0.0),
            vel: (0.0, 0.0),
            motion: Motion::Unplaced,
            follow: (
                Spring::critical(0.0, FOLLOW_OMEGA),
                Spring::critical(0.0, FOLLOW_OMEGA),
            ),
            drag_prev: (0.0, 0.0),
            activity: Mode::Idle,
            forced: None,
            user_visible: visible,
            tracker: TrackerStatus::Running,
            sent: Sent::default(),
            react_left: 0.0,
        }
    }

    // --- queries ----------------------------------------------------------------------------

    #[cfg(test)]
    pub fn motion(&self) -> Motion {
        self.motion
    }

    #[cfg(test)]
    /// Feet position and output.
    pub fn position(&self) -> (&str, f32, f32) {
        (&self.output, self.pos.0, self.pos.1)
    }

    pub fn visible(&self) -> bool {
        self.user_visible
    }

    pub fn activity(&self) -> Mode {
        self.activity
    }

    pub fn forced(&self) -> Option<CharState> {
        self.forced
    }

    #[cfg(test)]
    pub fn perch(&self) -> &Perch {
        &self.perch
    }

    pub fn tracker_available(&self) -> bool {
        self.tracker == TrackerStatus::Running
    }

    /// Human-readable tracker status for `pal status`.
    pub fn tracker_label(&self) -> String {
        match &self.tracker {
            TrackerStatus::Running => {
                format!("running ({} windows)", self.perch.windows().count())
            }
            TrackerStatus::Unavailable(r) => format!("unavailable: {r} (screen-edge only)"),
        }
    }

    /// Human-readable motion mode for `pal status`.
    pub fn motion_label(&self) -> String {
        let app = |id: u64| {
            self.perch
                .window(id)
                .map(|t| t.app_id.clone())
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| format!("window {id}"))
        };
        match self.motion {
            Motion::Unplaced => "unplaced (no outputs)".to_owned(),
            Motion::Resting => format!("resting on {}", self.output),
            Motion::Perched { id } => format!("perched on {} ({})", app(id), self.output),
            Motion::PerchHidden { id, reason } => {
                format!("perched on {}, hidden ({reason:?})", app(id))
            }
            Motion::Falling => "falling".to_owned(),
            Motion::Dragging => "dragging".to_owned(),
            Motion::Surprised { .. } => "surprised".to_owned(),
        }
    }

    pub fn outputs(&self) -> Vec<OutputSummary> {
        self.outputs
            .iter()
            .map(|o| OutputSummary {
                name: o.name.clone(),
                x: o.x,
                y: o.y,
                width: o.width,
                height: o.height,
                scale: o.scale,
            })
            .collect()
    }

    /// The character state to draw.
    ///
    /// Merge rule: a forced state (`pal state`) wins; then motion states that move the body
    /// (dragging, falling, surprised jump) win over the conversation; otherwise the
    /// conversation activity (listening / thinking / speaking / offline / sleeping) overrides
    /// the resting or perched pose, and `Idle` keeps it. A short reaction shows `Surprised`
    /// over a resting or perched pose only.
    pub fn char_state(&self) -> CharState {
        if let Some(f) = self.forced {
            return f;
        }
        if self.react_left > 0.0
            && matches!(
                self.motion,
                Motion::Unplaced | Motion::Resting | Motion::Perched { .. }
            )
        {
            return CharState::Surprised;
        }
        match self.motion {
            Motion::Dragging => CharState::Dragging,
            Motion::Falling => CharState::Falling,
            Motion::Surprised { .. } => CharState::Surprised,
            Motion::Perched { .. } | Motion::PerchHidden { .. } => match self.activity {
                Mode::Idle => CharState::Perched,
                m => activity_state(m),
            },
            Motion::Unplaced | Motion::Resting => activity_state(self.activity),
        }
    }

    /// True while the daemon must call [`tick`](Self::tick) (60 Hz).
    pub fn needs_tick(&self) -> bool {
        if self.react_left > 0.0 {
            return true;
        }
        match self.motion {
            Motion::Falling | Motion::Dragging | Motion::Surprised { .. } => true,
            Motion::Perched { .. } => !(self.follow.0.is_settled() && self.follow.1.is_settled()),
            Motion::Unplaced | Motion::Resting | Motion::PerchHidden { .. } => false,
        }
    }

    // --- inputs -----------------------------------------------------------------------------

    /// New output list from the overlay.
    pub fn on_outputs(&mut self, list: Vec<pal_overlay::OutputInfo>) {
        self.outputs = list;
        let Some(first) = self.outputs.first().cloned() else {
            return;
        };
        let current = self.find_output(&self.output).cloned();
        match (self.motion, current) {
            (Motion::Unplaced, _) | (_, None) => {
                // First placement, or our output was unplugged: bottom-right of the first one.
                if !matches!(self.motion, Motion::Unplaced) {
                    self.perch.set_perched(None);
                }
                self.output = first.name.clone();
                self.pos = (
                    (first.width as f32 - START_FROM_RIGHT).max(0.0),
                    floor_of(&first),
                );
                self.vel = (0.0, 0.0);
                self.motion = Motion::Resting;
            }
            (Motion::Resting, Some(o)) => {
                // Resolution or scale change: stay on the (new) bottom edge.
                self.pos = (self.pos.0.clamp(0.0, o.width as f32), floor_of(&o));
            }
            _ => {}
        }
    }

    /// The pointer grabbed the character.
    pub fn on_drag_start(&mut self, output: String, x: f32, y: f32) {
        if matches!(
            self.motion,
            Motion::Perched { .. } | Motion::PerchHidden { .. }
        ) {
            self.perch.set_perched(None);
        }
        self.output = output;
        self.pos = (x, y);
        self.drag_prev = (x, y);
        self.vel = (0.0, 0.0);
        self.motion = Motion::Dragging;
    }

    /// The pointer moved while dragging: the feet follow exactly.
    pub fn on_drag_move(&mut self, output: String, x: f32, y: f32) {
        if self.motion != Motion::Dragging {
            self.on_drag_start(output, x, y);
            return;
        }
        self.output = output;
        self.pos = (x, y);
    }

    /// The pointer released the character: perch on a window top edge, else fall.
    pub fn on_drop(&mut self, output: String, x: f32, y: f32) {
        let (output, x, y) = self.to_containing_output(output, x, y);
        self.output = output;
        self.pos = (x, y);
        let target = if self.tracker_available() {
            self.perch.drop_target(&self.output, x, y)
        } else {
            None
        };
        match target {
            Some(t) => {
                self.follow = (
                    Spring::critical(x, FOLLOW_OMEGA),
                    Spring::critical(y, FOLLOW_OMEGA),
                );
                self.motion = Motion::Perched { id: t.id };
                let evs = self.perch.set_perched(Some(t));
                self.on_perch_events(evs);
                tracing::info!(
                    window = t.id,
                    ratio = t.ratio,
                    "dropped on a window: perched"
                );
            }
            None => {
                self.vel = (0.0, self.vel.1.clamp(0.0, MAX_FALL_SPEED));
                self.motion = Motion::Falling;
                tracing::debug!("dropped on the desktop: falling");
            }
        }
    }

    /// Click on the body (the daemon routes it to the conversation controller).
    pub fn on_click(&mut self) {
        tracing::info!("character clicked");
    }

    /// The conversation's activity (see the merge rule in [`Director::char_state`]).
    pub fn set_activity(&mut self, mode: Mode) {
        self.activity = mode;
    }

    /// Short "didn't get that" reaction: a surprised look for [`REACT_SECS`] (not while in
    /// the air).
    pub fn react(&mut self) {
        self.react_left = REACT_SECS;
    }

    /// The window the user is working in: the perched window, else the most recently
    /// activated one. `(app_id, title)`.
    pub fn focus(&self) -> Option<(String, String)> {
        if let Some(t) = self.perch.perched().and_then(|p| self.perch.window(p.id)) {
            return Some((t.app_id.clone(), t.title.clone()));
        }
        self.perch.active_window().map(|w| (w.app_id, w.title))
    }

    /// User show/hide.
    pub fn set_visible(&mut self, visible: bool) {
        if !visible && self.motion == Motion::Dragging {
            // Hide destroys the surface and ends the gesture without a Drop.
            self.motion = Motion::Falling;
        }
        self.user_visible = visible;
    }

    /// `pal state <name>` (Some) / `pal state auto` (None).
    pub fn force(&mut self, state: Option<CharState>) {
        self.forced = state;
    }

    /// The compositor closed the surface: it stays hidden until the user shows it again.
    pub fn on_overlay_closed(&mut self) {
        self.sent.shown = false;
        self.user_visible = false;
    }

    /// Feeds a tracker event to the perch table and reacts to the result.
    pub fn on_tracker(&mut self, ev: TrackerEvent) {
        let evs = self.perch.on_event(ev);
        self.on_perch_events(evs);
    }

    fn on_perch_events(&mut self, evs: Vec<PerchEvent>) {
        for ev in evs {
            match ev {
                PerchEvent::PerchedWindowClosed { id } => {
                    if self.is_perched() {
                        tracing::info!(window = id, "perched window closed: surprised");
                        self.vel = (0.0, 0.0);
                        self.motion = Motion::Surprised {
                            left: SURPRISE_SECS,
                        };
                    }
                }
                PerchEvent::AnchorMoved(a) => self.on_anchor(a),
                PerchEvent::TrackingUnavailable(reason) => {
                    tracing::warn!(%reason, "window tracking unavailable: screen-edge only");
                    self.tracker = TrackerStatus::Unavailable(reason);
                    if self.is_perched() {
                        self.start_falling();
                    }
                }
            }
        }
    }

    fn on_anchor(&mut self, a: AnchorState) {
        let Some(id) = (match self.motion {
            Motion::Perched { id } | Motion::PerchHidden { id, .. } => Some(id),
            _ => None,
        }) else {
            return;
        };
        match a {
            AnchorState::Visible { output, x, y } => {
                let was_hidden = matches!(self.motion, Motion::PerchHidden { .. });
                if was_hidden || output != self.output {
                    // Reappear (or jump monitors) right on the anchor.
                    self.output = output;
                    self.pos = (x, y);
                    self.follow = (
                        Spring::critical(x, FOLLOW_OMEGA),
                        Spring::critical(y, FOLLOW_OMEGA),
                    );
                    self.vel = (0.0, 0.0);
                } else {
                    self.follow.0.target = x;
                    self.follow.1.target = y;
                }
                self.motion = Motion::Perched { id };
            }
            AnchorState::Hidden(reason) => {
                tracing::debug!(?reason, "perch hidden");
                self.vel = (0.0, 0.0);
                self.motion = Motion::PerchHidden { id, reason };
            }
            AnchorState::None => self.start_falling(),
        }
    }

    fn is_perched(&self) -> bool {
        matches!(
            self.motion,
            Motion::Perched { .. } | Motion::PerchHidden { .. }
        )
    }

    fn start_falling(&mut self) {
        self.perch.set_perched(None);
        self.vel = (0.0, 0.0);
        self.motion = Motion::Falling;
    }

    // --- time -------------------------------------------------------------------------------

    /// Advances motion by `dt` seconds.
    pub fn tick(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(0.1);
        if self.react_left > 0.0 {
            self.react_left = (self.react_left - dt).max(0.0);
        }
        match self.motion {
            Motion::Dragging => {
                let inst = (
                    (self.pos.0 - self.drag_prev.0) / dt,
                    (self.pos.1 - self.drag_prev.1) / dt,
                );
                self.vel = (
                    self.vel.0 * 0.6 + inst.0 * 0.4,
                    self.vel.1 * 0.6 + inst.1 * 0.4,
                );
                self.drag_prev = self.pos;
            }
            Motion::Falling => {
                let floor = self.floor();
                self.vel.1 = (self.vel.1 + GRAVITY * dt).min(MAX_FALL_SPEED);
                self.pos.1 += self.vel.1 * dt;
                if let Some(o) = self.find_output(&self.output) {
                    self.pos.0 = self.pos.0.clamp(0.0, o.width as f32);
                }
                if self.pos.1 >= floor {
                    self.pos.1 = floor;
                    self.vel = (0.0, 0.0);
                    self.motion = Motion::Resting;
                }
            }
            Motion::Surprised { left } => {
                let left = left - dt;
                if left <= 0.0 {
                    self.start_falling();
                } else {
                    self.motion = Motion::Surprised { left };
                }
            }
            Motion::Perched { .. } => {
                self.follow.0.step(dt);
                self.follow.1.step(dt);
                if self.follow.0.is_settled() && self.follow.1.is_settled() {
                    self.follow.0.snap();
                    self.follow.1.snap();
                }
                self.pos = (self.follow.0.value, self.follow.1.value);
                self.vel = (self.follow.0.velocity, self.follow.1.velocity);
            }
            Motion::Unplaced | Motion::Resting | Motion::PerchHidden { .. } => {}
        }
    }

    // --- outputs ----------------------------------------------------------------------------

    /// Overlay actions needed to reach the desired state since the last call.
    pub fn actions(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        let scene = (
            self.char_state(),
            quantize(self.scene_velocity(), 10.0),
            self.look_at().map(|p| quantize(p, 1.0)),
        );
        if self.sent.scene != Some(scene) {
            self.sent.scene = Some(scene);
            out.push(Action::Scene {
                state: scene.0,
                velocity: scene.1,
                look_at: scene.2,
            });
        }
        if self.motion == Motion::Unplaced {
            return out;
        }
        let pos = (self.output.clone(), self.pos.0, self.pos.1);
        let moved = match &self.sent.pos {
            Some((o, x, y)) => *o != pos.0 || (x - pos.1).abs() > 0.25 || (y - pos.2).abs() > 0.25,
            None => true,
        };
        if moved {
            out.push(Action::Move {
                output: pos.0.clone(),
                x: pos.1,
                y: pos.2,
            });
            self.sent.pos = Some(pos);
        }
        let shown = self.user_visible && !matches!(self.motion, Motion::PerchHidden { .. });
        if shown != self.sent.shown {
            self.sent.shown = shown;
            out.push(if shown { Action::Show } else { Action::Hide });
        }
        out
    }

    fn scene_velocity(&self) -> (f32, f32) {
        match self.motion {
            Motion::Dragging | Motion::Falling | Motion::Perched { .. } => self.vel,
            _ => (0.0, 0.0),
        }
    }

    /// Perched: look towards the window centre (canvas coordinates). Otherwise straight.
    fn look_at(&self) -> Option<(f32, f32)> {
        let Motion::Perched { id } = self.motion else {
            return None;
        };
        let r = self.perch.window(id)?.rect?;
        let (cx, cy) = (
            r.x as f32 + r.width as f32 / 2.0,
            r.y as f32 + r.height as f32 / 2.0,
        );
        Some((cx - self.pos.0 + FEET.0, cy - self.pos.1 + FEET.1))
    }

    fn find_output(&self, name: &str) -> Option<&OutputInfo> {
        self.outputs.iter().find(|o| o.name == name)
    }

    /// Resting feet y on the current output (current y when the output is unknown).
    fn floor(&self) -> f32 {
        self.find_output(&self.output)
            .map(floor_of)
            .unwrap_or(self.pos.1)
    }

    /// A drop outside the drag output's bounds lands on the output that contains it.
    fn to_containing_output(&self, output: String, x: f32, y: f32) -> (String, f32, f32) {
        let Some(src) = self.find_output(&output) else {
            return (output, x, y);
        };
        let inside = |o: &OutputInfo, gx: f32, gy: f32| {
            gx >= o.x as f32
                && gx < (o.x + o.width) as f32
                && gy >= o.y as f32
                && gy < (o.y + o.height) as f32
        };
        if inside(src, src.x as f32 + x, src.y as f32 + y) {
            return (output, x, y);
        }
        let (gx, gy) = (src.x as f32 + x, src.y as f32 + y);
        match self.outputs.iter().find(|o| inside(o, gx, gy)) {
            Some(o) => (o.name.clone(), gx - o.x as f32, gy - o.y as f32),
            None => (
                output,
                x.clamp(0.0, src.width as f32),
                y.clamp(0.0, src.height as f32),
            ),
        }
    }
}

fn floor_of(o: &OutputInfo) -> f32 {
    (o.height as f32 - REST_INSET).max(0.0)
}

fn activity_state(m: Mode) -> CharState {
    match m {
        Mode::Idle => CharState::Idle,
        Mode::Listening => CharState::Listening,
        Mode::Thinking => CharState::Thinking,
        Mode::Speaking => CharState::Speaking,
        Mode::Sleeping => CharState::Sleeping,
        Mode::Offline => CharState::Offline,
    }
}

fn quantize(v: (f32, f32), step: f32) -> (f32, f32) {
    ((v.0 / step).round() * step, (v.1 / step).round() * step)
}

#[cfg(test)]
mod tests {
    use pal_tracker::{Rect, Toplevel};

    use super::*;

    const DT: f32 = TICK_SECS;

    fn output(name: &str, x: i32, w: i32, h: i32) -> OutputInfo {
        OutputInfo {
            name: name.to_owned(),
            x,
            y: 0,
            width: w,
            height: h,
            scale: 1.0,
        }
    }

    fn window(id: u64, rect: Rect, seq: u64) -> Toplevel {
        Toplevel {
            id,
            app_id: format!("app.{id}"),
            title: format!("Window {id}"),
            output: Some("DP-1".to_owned()),
            rect: Some(rect),
            activated: true,
            on_active_workspace: true,
            activation_seq: seq,
            ..Toplevel::default()
        }
    }

    /// Placed on a 1920x1080 DP-1 with initial actions drained.
    fn placed() -> Director {
        let mut d = Director::new(true);
        d.on_outputs(vec![output("DP-1", 0, 1920, 1080)]);
        d.actions();
        d
    }

    /// Ticks until the director no longer needs ticks (or `max_secs`). Returns seconds used.
    fn run(d: &mut Director, max_secs: f32) -> f32 {
        let mut t = 0.0;
        while d.needs_tick() && t < max_secs {
            d.tick(DT);
            t += DT;
        }
        t
    }

    fn perched_on_window(rect: Rect) -> Director {
        let mut d = placed();
        d.on_tracker(TrackerEvent::Upsert(window(1, rect, 1)));
        d.on_drag_start("DP-1".into(), 1700.0, 1072.0);
        d.on_drag_move("DP-1".into(), 500.0, 210.0);
        d.on_drop("DP-1".into(), 500.0, 210.0);
        d
    }

    #[test]
    fn nothing_until_outputs_then_bottom_right() {
        let mut d = Director::new(true);
        let a = d.actions();
        assert!(a.iter().all(|a| matches!(a, Action::Scene { .. })));
        d.on_outputs(vec![]);
        assert_eq!(d.motion(), Motion::Unplaced);
        d.on_outputs(vec![output("DP-1", 0, 1920, 1080)]);
        assert_eq!(d.motion(), Motion::Resting);
        let a = d.actions();
        assert_eq!(
            a,
            vec![
                Action::Move {
                    output: "DP-1".into(),
                    x: 1760.0,
                    y: 1072.0
                },
                Action::Show
            ]
        );
        assert!(!d.needs_tick(), "resting must not tick");
        assert!(d.actions().is_empty(), "no repeated actions");
        assert_eq!(d.char_state(), CharState::Idle);
    }

    #[test]
    fn hidden_at_start_moves_but_does_not_show() {
        let mut d = Director::new(false);
        d.on_outputs(vec![output("DP-1", 0, 800, 600)]);
        let a = d.actions();
        assert!(a.iter().any(|a| matches!(a, Action::Move { .. })));
        assert!(!a.contains(&Action::Show));
        d.set_visible(true);
        assert_eq!(d.actions(), vec![Action::Show]);
        d.set_visible(false);
        assert_eq!(d.actions(), vec![Action::Hide]);
    }

    #[test]
    fn drag_follows_pointer_exactly_with_velocity() {
        let mut d = placed();
        d.on_drag_start("DP-1".into(), 1760.0, 1072.0);
        assert_eq!(d.char_state(), CharState::Dragging);
        for i in 1..=10 {
            d.on_drag_move("DP-1".into(), 1760.0 - 10.0 * i as f32, 1072.0);
            d.tick(DT);
            let a = d.actions();
            assert!(a.contains(&Action::Move {
                output: "DP-1".into(),
                x: 1760.0 - 10.0 * i as f32,
                y: 1072.0
            }));
        }
        // 10 px per 1/60 s = 600 px/s to the left (smoothed towards it).
        assert!(d.vel.0 < -500.0, "vel {:?}", d.vel);
        assert!(d.needs_tick());
    }

    #[test]
    fn drop_on_desktop_falls_to_bottom_and_rests() {
        let mut d = placed();
        d.on_drag_start("DP-1".into(), 1760.0, 1072.0);
        d.on_drop("DP-1".into(), 900.0, 300.0);
        assert_eq!(d.motion(), Motion::Falling);
        assert_eq!(d.char_state(), CharState::Falling);
        let t = run(&mut d, 5.0);
        // sqrt(2 * 764 / 2500) ≈ 0.78 s.
        assert!((0.6..1.0).contains(&t), "fall took {t}");
        assert_eq!(d.motion(), Motion::Resting);
        assert_eq!(d.position(), ("DP-1", 900.0, 1072.0));
        assert_eq!(d.char_state(), CharState::Idle);
        assert!(!d.needs_tick());
    }

    #[test]
    fn drop_near_window_top_perches_and_follows() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        assert_eq!(d.motion(), Motion::Perched { id: 1 });
        run(&mut d, 3.0);
        assert!(!d.needs_tick());
        let (_, x, y) = d.position();
        assert!(
            (x - 500.0).abs() < 0.01 && (y - 200.0).abs() < 0.01,
            "{x},{y}"
        );
        assert_eq!(d.char_state(), CharState::Perched);
        assert!(d.motion_label().contains("app.1"));
        // Looks towards the window centre (below the feet).
        let la = d.look_at();
        assert!(
            la.is_some_and(|(lx, ly)| lx > FEET.0 && ly > FEET.1),
            "{la:?}"
        );

        // Window moves: the feet follow with a spring and settle on the new anchor.
        d.on_tracker(TrackerEvent::Upsert(window(
            1,
            Rect::new(600, 300, 400, 300),
            1,
        )));
        assert!(d.needs_tick());
        d.tick(DT);
        let (_, x1, _) = d.position();
        assert!(x1 > 500.0 && x1 < 700.0, "spring lag {x1}");
        run(&mut d, 3.0);
        let (_, x, y) = d.position();
        assert!(
            (x - 700.0).abs() < 0.01 && (y - 300.0).abs() < 0.01,
            "{x},{y}"
        );
    }

    #[test]
    fn minimise_hides_and_restore_reappears_on_anchor() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        run(&mut d, 3.0);
        d.actions();
        let mut w = window(1, Rect::new(400, 200, 400, 300), 1);
        w.minimized = true;
        d.on_tracker(TrackerEvent::Upsert(w.clone()));
        assert!(matches!(
            d.motion(),
            Motion::PerchHidden {
                reason: HiddenReason::Minimized,
                ..
            }
        ));
        assert!(d.actions().contains(&Action::Hide));
        assert!(!d.needs_tick());
        // Restored somewhere else: snap there, then show.
        w.minimized = false;
        w.rect = Some(Rect::new(100, 100, 400, 300));
        d.on_tracker(TrackerEvent::Upsert(w));
        let a = d.actions();
        let mv = a.iter().position(|a| {
            *a == Action::Move {
                output: "DP-1".into(),
                x: 200.0,
                y: 100.0,
            }
        });
        let show = a.iter().position(|a| *a == Action::Show);
        assert!(mv.is_some() && show.is_some() && mv < show, "{a:?}");
    }

    #[test]
    fn occlusion_and_other_workspace_hide() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        run(&mut d, 3.0);
        d.on_tracker(TrackerEvent::Upsert(window(
            2,
            Rect::new(300, 100, 600, 400),
            2,
        )));
        assert!(matches!(
            d.motion(),
            Motion::PerchHidden {
                reason: HiddenReason::Occluded,
                ..
            }
        ));
        d.on_tracker(TrackerEvent::Closed(2));
        assert_eq!(d.motion(), Motion::Perched { id: 1 });
        let mut w = window(1, Rect::new(400, 200, 400, 300), 1);
        w.on_active_workspace = false;
        d.on_tracker(TrackerEvent::Upsert(w));
        assert!(matches!(
            d.motion(),
            Motion::PerchHidden {
                reason: HiddenReason::OtherWorkspace,
                ..
            }
        ));
    }

    #[test]
    fn window_closed_surprised_then_falls() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        run(&mut d, 3.0);
        d.on_tracker(TrackerEvent::Closed(1));
        assert!(matches!(d.motion(), Motion::Surprised { .. }));
        assert_eq!(d.char_state(), CharState::Surprised);
        let mut t = 0.0;
        while matches!(d.motion(), Motion::Surprised { .. }) {
            d.tick(DT);
            t += DT;
        }
        assert!((t - SURPRISE_SECS).abs() < 2.0 * DT, "surprised for {t}");
        assert_eq!(d.motion(), Motion::Falling);
        run(&mut d, 5.0);
        assert_eq!(d.motion(), Motion::Resting);
        assert_eq!(d.position().2, 1072.0);
        assert!(d.perch().perched().is_none());
    }

    #[test]
    fn tracker_unavailable_falls_and_disables_perching() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        d.on_tracker(TrackerEvent::Unavailable("gone".into()));
        assert_eq!(d.motion(), Motion::Falling);
        assert!(!d.tracker_available());
        assert!(d.tracker_label().contains("unavailable"));
        run(&mut d, 5.0);
        // Dropping near where a window was cannot perch any more.
        d.on_drag_start("DP-1".into(), 500.0, 1072.0);
        d.on_drop("DP-1".into(), 500.0, 210.0);
        assert_eq!(d.motion(), Motion::Falling);
    }

    #[test]
    fn activity_reaction_and_force_overrides() {
        let mut d = placed();
        d.on_click();
        d.set_activity(Mode::Listening);
        assert_eq!(d.char_state(), CharState::Listening);
        assert!(d.actions().iter().any(|a| matches!(
            a,
            Action::Scene {
                state: CharState::Listening,
                ..
            }
        )));
        d.set_activity(Mode::Idle);
        assert_eq!(d.char_state(), CharState::Idle);
        d.react();
        assert!(d.needs_tick());
        assert_eq!(d.char_state(), CharState::Surprised);
        run(&mut d, 2.0);
        assert!(!d.needs_tick());
        assert_eq!(d.char_state(), CharState::Idle);
        d.set_activity(Mode::Listening);
        d.force(Some(CharState::Thinking));
        assert_eq!(d.char_state(), CharState::Thinking);
        d.force(None);
        assert_eq!(d.char_state(), CharState::Listening);
    }

    #[test]
    fn motion_wins_over_conversation_and_perched_shows_activity() {
        let mut d = perched_on_window(Rect::new(400, 200, 400, 300));
        d.set_activity(Mode::Speaking);
        assert_eq!(d.char_state(), CharState::Speaking);
        assert_eq!(d.focus(), Some(("app.1".to_owned(), "Window 1".to_owned())));
        d.set_activity(Mode::Idle);
        assert_eq!(d.char_state(), CharState::Perched);
        d.set_activity(Mode::Thinking);
        d.on_drag_start("DP-1".into(), 500.0, 210.0);
        assert_eq!(d.char_state(), CharState::Dragging);
        d.react();
        assert_eq!(d.char_state(), CharState::Dragging);
    }

    #[test]
    fn drop_beyond_the_edge_lands_on_the_neighbour_output() {
        let mut d = Director::new(true);
        d.on_outputs(vec![
            output("DP-1", 0, 1920, 1080),
            output("HDMI-A-1", 1920, 1280, 1024),
        ]);
        d.on_drag_start("DP-1".into(), 1760.0, 1072.0);
        d.on_drop("DP-1".into(), 2020.0, 500.0);
        assert_eq!(d.position(), ("HDMI-A-1", 100.0, 500.0));
        run(&mut d, 5.0);
        assert_eq!(d.position(), ("HDMI-A-1", 100.0, 1016.0));
        // Unplugging that output sends the character back to the first one.
        d.on_outputs(vec![output("DP-1", 0, 1920, 1080)]);
        assert_eq!(d.position(), ("DP-1", 1760.0, 1072.0));
    }

    #[test]
    fn hide_while_dragging_falls() {
        let mut d = placed();
        d.on_drag_start("DP-1".into(), 800.0, 500.0);
        d.set_visible(false);
        assert_eq!(d.motion(), Motion::Falling);
    }

    #[test]
    fn overlay_closed_resends_show_only_after_user_shows() {
        let mut d = placed();
        d.on_overlay_closed();
        assert!(d.actions().is_empty());
        d.set_visible(true);
        assert_eq!(d.actions(), vec![Action::Show]);
    }
}
