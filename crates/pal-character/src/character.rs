//! The parametric character: state machine, springs and per-frame geometry.

use std::f32::consts::{PI, TAU};

use tiny_skia::{Point, Rect, Transform};

use crate::form::{BodyStyle, Face, Form, Layer, Levels};
use crate::geom::{Cmd, Ellipse, Shape, catmull_rom_closed, ellipse_samples};
use crate::palette::{Colors, Palette, Rgb};
use crate::rng::Rng;
use crate::spring::Spring;
use crate::state::{CharState, Inputs};
use crate::{CANVAS, FEET};

/// Body half-width at rest (logical px).
pub(crate) const RX: f32 = 56.0;
/// Body half-height at rest (logical px).
pub(crate) const RY: f32 = 50.0;
/// Number of radial control points of the body outline.
const POINTS: usize = 8;
/// Harmonics (over the angle) of the outline noise octaves.
const NOISE_HARM: [f32; 3] = [2.0, 3.0, 5.0];
/// Relative amplitudes of the outline noise octaves.
const NOISE_AMP: [f32; 3] = [0.020, 0.012, 0.006];
/// Temporal speeds (rad/s) of the outline noise octaves.
const NOISE_SPEED: [f32; 3] = [0.7, 1.13, 1.9];
/// Eye centre offset from the body centre (x is mirrored).
const EYE_POS: (f32, f32) = (19.0, -4.0);
/// Sclera radii at eye size 1.
const EYE_R: (f32, f32) = (9.5, 12.0);
/// Number of horizontal bands in `hit_region`.
const HIT_BANDS: usize = 10;

/// The animated desktop companion.
///
/// Drive it with [`Character::set_state`] / [`Character::set_inputs`], advance it with
/// [`Character::step`] and draw it with [`Character::render`]. Everything is deterministic
/// for a given seed and sequence of calls.
#[derive(Debug, Clone)]
pub struct Character {
    palette: Palette,
    form: Form,
    /// Rotation phase of the forms that spin (radians).
    spin: f32,
    state: CharState,
    inputs: Inputs,
    mouth_enabled: bool,
    rng: Rng,
    noise_phase: [f32; 3],
    time: f32,
    wobble_t: f32,
    breath_phase: f32,
    blink: Option<f32>,
    blink_timer: f32,
    glance: (f32, f32),
    glance_timer: f32,
    hop_timer: f32,
    stretch_dir: f32,
    air_speed: f32,
    sp: Springs,
}

#[derive(Debug, Clone)]
struct Springs {
    grow: Spring,
    squash: Spring,
    tilt: Spring,
    lift: Spring,
    flatten: Spring,
    stretch: Spring,
    eye_open: Spring,
    eye_size: Spring,
    pupil_x: Spring,
    pupil_y: Spring,
    pupil_size: Spring,
    desat: Spring,
    breath_amp: Spring,
    listen_w: Spring,
    think_w: Spring,
    sleep_w: Spring,
    offline_w: Spring,
    mic: Spring,
    speech: Spring,
    mouth_open: Spring,
    smile: Spring,
}

impl Springs {
    fn new() -> Self {
        Self {
            grow: Spring::critical(1.0, 8.0),
            squash: Spring::new(0.0, 16.0, 0.35),
            tilt: Spring::critical(0.0, 6.0),
            lift: Spring::critical(0.0, 9.0),
            flatten: Spring::critical(0.4, 8.0),
            stretch: Spring::critical(0.0, 14.0),
            eye_open: Spring::critical(1.0, 14.0),
            eye_size: Spring::critical(1.0, 12.0),
            pupil_x: Spring::critical(0.0, 14.0),
            pupil_y: Spring::critical(0.0, 14.0),
            pupil_size: Spring::critical(1.0, 10.0),
            desat: Spring::critical(0.0, 4.0),
            breath_amp: Spring::critical(0.025, 3.0),
            listen_w: Spring::critical(0.0, 6.0),
            think_w: Spring::critical(0.0, 6.0),
            sleep_w: Spring::critical(0.0, 4.0),
            offline_w: Spring::critical(0.0, 5.0),
            mic: Spring::critical(0.0, 20.0),
            speech: Spring::critical(0.0, 25.0),
            mouth_open: Spring::critical(0.0, 22.0),
            smile: Spring::critical(0.0, 10.0),
        }
    }

    fn all_mut(&mut self) -> [&mut Spring; 21] {
        [
            &mut self.grow,
            &mut self.squash,
            &mut self.tilt,
            &mut self.lift,
            &mut self.flatten,
            &mut self.stretch,
            &mut self.eye_open,
            &mut self.eye_size,
            &mut self.pupil_x,
            &mut self.pupil_y,
            &mut self.pupil_size,
            &mut self.desat,
            &mut self.breath_amp,
            &mut self.listen_w,
            &mut self.think_w,
            &mut self.sleep_w,
            &mut self.offline_w,
            &mut self.mic,
            &mut self.speech,
            &mut self.mouth_open,
            &mut self.smile,
        ]
    }

    fn all(&self) -> [&Spring; 21] {
        [
            &self.grow,
            &self.squash,
            &self.tilt,
            &self.lift,
            &self.flatten,
            &self.stretch,
            &self.eye_open,
            &self.eye_size,
            &self.pupil_x,
            &self.pupil_y,
            &self.pupil_size,
            &self.desat,
            &self.breath_amp,
            &self.listen_w,
            &self.think_w,
            &self.sleep_w,
            &self.offline_w,
            &self.mic,
            &self.speech,
            &self.mouth_open,
            &self.smile,
        ]
    }
}

/// One eye of a frame, in `pal`-local coordinates.
#[derive(Debug, Clone)]
pub(crate) struct Eye {
    pub sclera: Ellipse,
    pub pupil: (Point, f32),
    pub glint: (Point, f32),
    /// Upper lid polygon (body colour); empty when fully open.
    pub lid: Vec<Point>,
    /// Lower lid ("smiling" cheek, body colour); empty when not smiling.
    pub cheek: Vec<Point>,
    /// Closed-eye line: (start, control, end) quadratic and its alpha.
    pub lash: Option<([Point; 3], f32)>,
    /// False when the eye is fully shut (only the lash is drawn).
    pub visible: bool,
    /// Openness 0..1 (blinks included), for eyes drawn without lids.
    pub open: f32,
}

/// Everything needed to draw one frame. Shapes are in `pal`-local coordinates (origin =
/// body centre) unless noted; `pal` maps them to canvas logical coordinates.
#[derive(Debug, Clone)]
pub(crate) struct Frame {
    pub pal: Transform,
    pub colors: Colors,
    /// Shadow ellipse in canvas coordinates, plus its alpha.
    pub shadow: (Ellipse, f32),
    pub aura: Vec<Shape>,
    /// Closed body outline (also the hit region).
    pub body: Vec<Cmd>,
    pub style: BodyStyle,
    pub face: Face,
    /// Form layers drawn before the body.
    pub under: Vec<Layer>,
    /// Form layers drawn after the body, before the eyes.
    pub over: Vec<Layer>,
    /// Vertical extent of the body (top y, bottom y) for the shade gradient.
    pub body_y: (f32, f32),
    pub shade_alpha: f32,
    pub highlight: (Ellipse, f32),
    pub eyes: [Eye; 2],
    pub mouth: Option<Shape>,
}

impl Character {
    /// New character in [`CharState::Idle`]. `seed` fixes the outline noise, blink and
    /// glance timing: same seed + same calls = same frames.
    pub fn new(palette: Palette, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let noise_phase = [
            rng.range(0.0, TAU),
            rng.range(0.0, TAU),
            rng.range(0.0, TAU),
        ];
        let blink_timer = rng.range(2.0, 6.0);
        let glance_timer = rng.range(1.5, 4.0);
        let hop_timer = rng.range(8.0, 20.0);
        Self {
            palette,
            form: Form::Classic,
            spin: 0.0,
            state: CharState::Idle,
            inputs: Inputs::default(),
            mouth_enabled: false,
            rng,
            noise_phase,
            time: 0.0,
            wobble_t: 0.0,
            breath_phase: 0.0,
            blink: None,
            blink_timer,
            glance: (0.0, 0.0),
            glance_timer,
            hop_timer,
            stretch_dir: PI / 2.0,
            air_speed: 0.0,
            sp: Springs::new(),
        }
    }

    /// Current state.
    pub fn state(&self) -> CharState {
        self.state
    }

    /// Current palette.
    pub fn palette(&self) -> Palette {
        self.palette
    }

    /// Current inputs.
    pub fn inputs(&self) -> Inputs {
        self.inputs
    }

    /// Whether the mouth is drawn.
    pub fn mouth(&self) -> bool {
        self.mouth_enabled
    }

    /// Current form.
    pub fn form(&self) -> Form {
        self.form
    }

    /// Changes the form (instant).
    pub fn set_form(&mut self, form: Form) {
        self.form = form;
    }

    /// Changes the palette (instant).
    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
    }

    /// Shows or hides the mouth (off by default).
    pub fn set_mouth(&mut self, enabled: bool) {
        self.mouth_enabled = enabled;
    }

    /// Replaces the continuous inputs.
    pub fn set_inputs(&mut self, inputs: Inputs) {
        self.inputs = inputs;
    }

    /// Switches state. Transitions are smoothed by springs; leaving Dragging/Falling
    /// plays a landing squash, entering Surprised plays a jump.
    pub fn set_state(&mut self, state: CharState) {
        if state == self.state {
            return;
        }
        let prev = self.state;
        self.state = state;
        if prev.is_airborne() && !state.is_airborne() {
            // Landing: squash proportional to the speed we arrived with, then bounce.
            let k = 2.0 + (self.air_speed / 700.0).min(2.5);
            self.sp.squash.kick(k);
            self.sp.stretch.target = 0.0;
        }
        if state == CharState::Surprised {
            self.sp.lift.kick(560.0);
            self.sp.squash.kick(-2.0);
        }
        if state == CharState::Offline {
            self.blink = None;
        }
    }

    /// Advances the animation by `dt` seconds (clamped to 0..=0.25).
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(0.25);
        self.time += dt;
        self.update_timers(dt);
        self.update_targets();

        let wobble_rate = match self.state {
            CharState::Offline => 0.0,
            CharState::Sleeping => 0.4,
            CharState::Thinking | CharState::Listening => 1.4,
            CharState::Dragging | CharState::Falling => 1.8,
            _ => 1.0,
        };
        self.wobble_t = (self.wobble_t + dt * wobble_rate) % 10_000.0;
        let breath_hz = if self.state == CharState::Sleeping {
            0.15
        } else {
            0.25
        };
        self.breath_phase = (self.breath_phase + TAU * breath_hz * dt) % TAU;
        let spin_rate = match self.state {
            CharState::Thinking => 3.2,
            CharState::Listening => 1.3,
            CharState::Sleeping => 0.08,
            CharState::Offline => 0.0,
            _ => 0.6,
        };
        self.spin = (self.spin + spin_rate * dt) % TAU;

        for s in self.sp.all_mut() {
            s.step(dt);
        }
    }

    /// True while anything moves. Idle breathing counts (the overlay throttles idle to its
    /// idle fps); only a settled Offline character is static.
    pub fn is_animating(&self) -> bool {
        self.state != CharState::Offline
            || self.blink.is_some()
            || self.sp.all().iter().any(|s| !s.is_settled())
    }

    fn update_timers(&mut self, dt: f32) {
        let can_blink = !matches!(self.state, CharState::Sleeping | CharState::Offline);
        if let Some(p) = self.blink.as_mut() {
            *p += dt / 0.16;
            if *p >= 1.0 {
                self.blink = None;
            }
        } else if can_blink {
            self.blink_timer -= dt;
            if self.blink_timer <= 0.0 {
                self.blink = Some(0.0);
                // Occasional double blink.
                self.blink_timer = if self.rng.next_f32() < 0.15 {
                    0.3
                } else {
                    self.rng.range(2.0, 6.0)
                };
            }
        }

        if matches!(self.state, CharState::Idle | CharState::Perched) {
            self.glance_timer -= dt;
            if self.glance_timer <= 0.0 {
                self.glance_timer = self.rng.range(1.5, 4.0);
                self.glance = if self.rng.next_f32() < 0.35 {
                    (0.0, 0.0)
                } else {
                    (self.rng.range(-0.7, 0.7), self.rng.range(-0.4, 0.5))
                };
            }
        }

        if self.state == CharState::Idle {
            self.hop_timer -= dt;
            if self.hop_timer <= 0.0 {
                self.hop_timer = self.rng.range(8.0, 20.0);
                self.sp.lift.kick(190.0);
                self.sp.squash.kick(-1.2);
            }
        }

        let (vx, vy) = self.inputs.velocity;
        let speed = (vx * vx + vy * vy).sqrt();
        if self.state.is_airborne() {
            self.air_speed = speed;
            if speed > 30.0 {
                self.stretch_dir = vy.atan2(vx);
            }
        }
    }

    fn update_targets(&mut self) {
        let st = self.state;
        let inp = self.inputs;
        let sp = &mut self.sp;
        let (vx, vy) = inp.velocity;
        let speed = (vx * vx + vy * vy).sqrt();

        sp.mic.target = inp.mic_level.clamp(0.0, 1.0);
        sp.speech.target = if st == CharState::Speaking {
            inp.speech_level.clamp(0.0, 1.0)
        } else {
            0.0
        };

        sp.grow.target = match st {
            CharState::Listening => 1.06,
            CharState::Sleeping => 0.97,
            _ => 1.0,
        };
        sp.squash.target = match st {
            CharState::Speaking => sp.speech.value * 0.08,
            CharState::Offline => 0.05,
            CharState::Sleeping => 0.04,
            _ => 0.0,
        };
        sp.tilt.target = match st {
            CharState::Thinking => 0.10 * (self.time * 0.6).sin() + 0.05,
            CharState::Offline => -0.07,
            CharState::Dragging | CharState::Perched => (vx / 3000.0).clamp(-0.22, 0.22),
            _ => 0.0,
        };
        sp.flatten.target = match st {
            CharState::Perched | CharState::Sleeping | CharState::Offline => 1.0,
            CharState::Idle | CharState::Speaking | CharState::Listening => 0.45,
            CharState::Thinking => 0.35,
            CharState::Dragging | CharState::Falling | CharState::Surprised => 0.0,
        };
        sp.stretch.target = if st.is_airborne() {
            (speed / 3500.0).clamp(0.0, 0.22)
        } else {
            0.0
        };

        let blink = self.blink.map_or(1.0, |p| (2.0 * p - 1.0).abs());
        let open = match st {
            CharState::Sleeping => 0.0,
            CharState::Offline => 0.45,
            CharState::Speaking => 1.0,
            CharState::Thinking => 0.9,
            _ => 1.0,
        };
        sp.eye_open.target = open * blink;
        // Blinks must be fast: follow the lid instantly while blinking.
        if self.blink.is_some() {
            sp.eye_open.value = sp.eye_open.target;
            sp.eye_open.velocity = 0.0;
        }
        sp.smile.target = match st {
            CharState::Speaking => 0.55,
            CharState::Idle | CharState::Perched => 0.12,
            _ => 0.0,
        };
        sp.eye_size.target = match st {
            CharState::Listening => 1.12,
            CharState::Dragging | CharState::Falling | CharState::Surprised => 1.22,
            _ => 1.0,
        };
        sp.pupil_size.target = match st {
            CharState::Dragging | CharState::Falling | CharState::Surprised => 0.72,
            CharState::Listening => 1.08,
            _ => 1.0,
        };

        let look = inp.look_at.map(|(x, y)| {
            // Direction from the eyes (approximate canvas position) to the target.
            let ex = FEET.0;
            let ey = FEET.1 - RY + EYE_POS.1;
            let (dx, dy) = (x - ex, y - ey);
            let d = (dx * dx + dy * dy).sqrt().max(1.0);
            let k = (d / 60.0).min(1.0) / d;
            (dx * k, dy * k)
        });
        let (px, py) = match st {
            CharState::Thinking => (0.6, -0.75),
            CharState::Offline => (0.0, 0.6),
            CharState::Listening | CharState::Surprised => (0.0, 0.0),
            CharState::Sleeping => (0.0, 0.3),
            CharState::Dragging | CharState::Falling => {
                if speed > 30.0 {
                    (vx / speed * 0.5, vy / speed * 0.5)
                } else {
                    (0.0, 0.0)
                }
            }
            CharState::Idle | CharState::Perched => look.unwrap_or(self.glance),
            CharState::Speaking => look.unwrap_or((0.0, 0.0)),
        };
        sp.pupil_x.target = px;
        sp.pupil_y.target = py;

        sp.desat.target = if st == CharState::Offline { 0.85 } else { 0.0 };
        sp.breath_amp.target = match st {
            CharState::Idle | CharState::Perched => 0.025,
            CharState::Sleeping => 0.035,
            CharState::Offline => 0.0,
            _ => 0.012,
        };
        sp.listen_w.target = f32::from(st == CharState::Listening);
        sp.think_w.target = f32::from(st == CharState::Thinking);
        sp.sleep_w.target = f32::from(st == CharState::Sleeping);
        sp.offline_w.target = f32::from(st == CharState::Offline);
        sp.mouth_open.target = if st == CharState::Speaking {
            sp.speech.value
        } else {
            0.0
        };
    }

    fn outline_noise(&self, theta: f32) -> f32 {
        let t = self.wobble_t;
        let mut n = 0.0;
        for k in 0..3 {
            n += NOISE_AMP[k]
                * (NOISE_HARM[k] * theta + NOISE_SPEED[k] * t + self.noise_phase[k]).sin();
        }
        // Keep the feet planted: no noise at the bottom.
        let s = theta.sin().max(0.0);
        n * (1.0 - s.powi(4)) * self.form.noise_gain()
    }

    /// Local transform of the `pal` group: maps body-centre coordinates to the canvas.
    fn pal_transform(&self) -> Transform {
        let sp = &self.sp;
        let breath = sp.breath_amp.value * self.breath_phase.sin();
        let squash = sp.squash.value;
        let sx = sp.grow.value * (1.0 + squash) * (1.0 - 0.4 * breath);
        let sy = sp.grow.value * (1.0 - squash) * (1.0 + breath);
        let s = 1.0 + sp.stretch.value;
        let dir = self.stretch_dir.to_degrees();
        let stretch = Transform::from_rotate(dir)
            .pre_scale(s, 1.0 / s.sqrt())
            .pre_concat(Transform::from_rotate(-dir));
        Transform::from_translate(FEET.0, FEET.1 - sp.lift.value.max(-4.0) - self.hover())
            .pre_concat(Transform::from_rotate(sp.tilt.value.to_degrees()))
            .pre_concat(stretch)
            .pre_scale(sx, sy)
            .pre_translate(0.0, -RY)
    }

    /// Height the hovering forms float at (0 for the others).
    fn hover(&self) -> f32 {
        if self.form.hovers() {
            let calm = 1.0 - 0.6 * self.sp.sleep_w.value;
            (7.0 + 4.0 * (self.time * 1.7).sin()) * calm
        } else {
            0.0
        }
    }

    fn body_points(&self) -> [Point; POINTS] {
        let flatten = self.sp.flatten.value.clamp(0.0, 1.2);
        let droop = self.sp.desat.value;
        let mut pts = [Point::zero(); POINTS];
        for (i, p) in pts.iter_mut().enumerate() {
            let theta = i as f32 * TAU / POINTS as f32;
            let r = 1.0 + self.outline_noise(theta);
            let (c, s) = (theta.cos(), theta.sin());
            let mut x = RX * r * c;
            let mut y = RY * r * s;
            match i {
                2 => {
                    x = 0.0;
                    y = RY;
                }
                1 | 3 => {
                    y += (RY * 0.95 - y) * 0.65 * flatten;
                    x *= 1.0 + 0.10 * flatten;
                }
                0 | 4 => {
                    y += 3.0 * flatten + 4.0 * droop;
                    x *= 1.0 + 0.03 * flatten;
                }
                6 => y += 6.0 * droop,
                _ => y += 3.0 * droop,
            }
            *p = Point::from_xy(x, y);
        }
        pts
    }

    /// Computes all geometry and colours of the current frame.
    pub(crate) fn frame(&self) -> Frame {
        let sp = &self.sp;
        let pal = self.pal_transform();
        let mut colors = self.palette.colors();
        let d = sp.desat.value;
        colors.base = colors.base.desaturate(d);
        colors.shade = colors.shade.desaturate(d);
        colors.highlight = colors.highlight.desaturate(d);

        let pts = self.body_points();
        let levels = Levels {
            time: self.time,
            spin: self.spin,
            listen: sp.listen_w.value.clamp(0.0, 1.0),
            think: sp.think_w.value.clamp(0.0, 1.0),
            sleep: sp.sleep_w.value.max(sp.offline_w.value).clamp(0.0, 1.0),
            mic: sp.mic.value.clamp(0.0, 1.0),
            speech: sp.speech.value.clamp(0.0, 1.0),
            eye_open: sp.eye_open.value,
            eye_size: sp.eye_size.value,
            look: (sp.pupil_x.value, sp.pupil_y.value),
        };
        let look = self.look(catmull_rom_closed(&pts), &colors, &levels);
        let top = crate::geom::flatten(&look.body, 4)
            .iter()
            .map(|p| p.y)
            .fold(f32::MAX, f32::min);

        // Shadow: shrinks and fades with lift.
        let lift = sp.lift.value.max(0.0) + self.hover();
        let width = RX * sp.grow.value * (1.0 + sp.squash.value) * 0.85;
        let k = (1.0 - lift / 140.0).max(0.35);
        let shadow = (
            Ellipse::new(FEET.0, FEET.1 - 1.0, width * k, 5.5 * k, 0.0),
            0.22 * (1.0 - lift / 90.0).max(0.06),
        );

        let shimmer = sp.think_w.value * 0.25 * (self.time * 3.1).sin();
        let highlight = (
            Ellipse::new(-RX * 0.42, -RY * 0.52, 15.0, 8.5, -35.0),
            (0.85 + shimmer).clamp(0.0, 1.0) * look.gloss,
        );

        let eyes = [self.eye(-1.0, &colors), self.eye(1.0, &colors)];
        let mouth = self.mouth_enabled.then(|| self.mouth_shape(&colors));

        Frame {
            pal,
            colors,
            shadow,
            aura: self.aura(&colors),
            body: look.body,
            style: look.style,
            face: look.face,
            under: look.under,
            over: look.over,
            body_y: (top, RY),
            shade_alpha: 0.9,
            highlight,
            eyes,
            mouth: mouth.filter(|_| look.face != Face::None),
        }
    }

    fn eye(&self, side: f32, _colors: &Colors) -> Eye {
        let sp = &self.sp;
        let size = sp.eye_size.value;
        let (rx, ry) = (EYE_R.0 * size, EYE_R.1 * size);
        let cx = side * EYE_POS.0 * (1.0 + 0.06 * (size - 1.0));
        let cy = EYE_POS.1;
        let sclera = Ellipse::new(cx, cy, rx, ry, 0.0);
        let pr = (rx * 0.6 * sp.pupil_size.value).min(rx * 0.85);
        let (mut ox, mut oy) = (sp.pupil_x.value, sp.pupil_y.value);
        let len = (ox * ox + oy * oy).sqrt();
        if len > 1.0 {
            ox /= len;
            oy /= len;
        }
        let pc = Point::from_xy(cx + ox * (rx - pr) * 0.9, cy + oy * (ry - pr) * 0.9);
        let glint = (Point::from_xy(pc.x - pr * 0.35, pc.y - pr * 0.4), pr * 0.32);

        let open = sp.eye_open.value.clamp(0.0, 1.0);
        let lid = if open < 0.98 {
            let cut = cy - ry + 2.0 * ry * (1.0 - open);
            // Slightly larger than the sclera so anti-aliasing does not leak a rim.
            ellipse_samples(
                &Ellipse::new(cx, cy, rx * 1.08 + 0.5, ry * 1.08 + 0.5, 0.0),
                28,
            )
            .into_iter()
            .map(|p| Point::from_xy(p.x, p.y.min(cut)))
            .collect()
        } else {
            Vec::new()
        };
        let smile = sp.smile.value.clamp(0.0, 1.0);
        let cheek = if smile > 0.01 && open > 0.03 {
            // Region below an upward-bulging curve: the eye reads as a happy squint.
            let base = cy + ry * (1.0 - 1.1 * smile);
            ellipse_samples(
                &Ellipse::new(cx, cy, rx * 1.08 + 0.5, ry * 1.08 + 0.5, 0.0),
                36,
            )
            .into_iter()
            .map(|p| {
                let u = ((p.x - cx) / rx).clamp(-1.0, 1.0);
                let cut = base + ry * 0.55 * smile * u * u;
                Point::from_xy(p.x, p.y.max(cut))
            })
            .collect()
        } else {
            Vec::new()
        };
        let lash = (open < 0.45).then(|| {
            let a = (1.0 - open / 0.45).clamp(0.0, 1.0);
            let y0 = cy + ry * 0.15;
            (
                [
                    Point::from_xy(cx - rx * 0.95, y0),
                    Point::from_xy(cx, y0 + ry * 0.75),
                    Point::from_xy(cx + rx * 0.95, y0),
                ],
                a,
            )
        });
        Eye {
            sclera,
            pupil: (pc, pr),
            glint,
            lid,
            cheek,
            lash,
            visible: open > 0.03,
            open,
        }
    }

    fn mouth_shape(&self, colors: &Colors) -> Shape {
        let m = self.sp.mouth_open.value.clamp(0.0, 1.0);
        let (y, w) = (15.0, 6.5);
        if m < 0.06 {
            Shape::stroke(
                vec![
                    Cmd::Move(Point::from_xy(-w, y)),
                    Cmd::Quad(Point::from_xy(0.0, y + 5.0), Point::from_xy(w, y)),
                ],
                colors.ink,
                1.0,
                2.2,
            )
        } else {
            Shape::fill(
                vec![
                    Cmd::Move(Point::from_xy(-w, y)),
                    Cmd::Quad(Point::from_xy(0.0, y + 2.5), Point::from_xy(w, y)),
                    Cmd::Quad(
                        Point::from_xy(0.0, y + 4.0 + 14.0 * m),
                        Point::from_xy(-w, y),
                    ),
                    Cmd::Close,
                ],
                colors.ink,
                1.0,
            )
        }
    }

    fn aura(&self, colors: &Colors) -> Vec<Shape> {
        let sp = &self.sp;
        let t = self.time;
        let mut out = Vec::new();

        let lw = sp.listen_w.value;
        if lw > 0.01 {
            let mic = sp.mic.value.clamp(0.0, 1.0);
            for j in 0..3 {
                let p = (t * (0.6 + 0.5 * mic) + j as f32 / 3.0).fract();
                let grow = 6.0 + p * (14.0 + 14.0 * mic);
                let e = Ellipse::new(0.0, -2.0, RX + grow, RY + grow, 0.0);
                // Open at the bottom: an arc over the head, like sound waves.
                let pts: Vec<Point> = (0..=24)
                    .map(|k| {
                        let a = (160.0 + 220.0 * k as f32 / 24.0).to_radians();
                        e.point_at(a)
                    })
                    .collect();
                let alpha = lw * (1.0 - p) * (0.35 + 0.65 * mic);
                out.push(Shape::polyline(
                    &pts,
                    false,
                    colors.shade,
                    alpha,
                    2.0 + 2.5 * mic,
                ));
            }
        }

        let face = self.form.has_face();
        let tw = sp.think_w.value;
        if face && tw > 0.01 {
            for j in 0..3 {
                let a = t * 1.7 + j as f32 * TAU / 3.0;
                let depth = a.sin(); // >0 in front
                let c = Point::from_xy(34.0 * a.cos(), -RY - 12.0 + 7.0 * depth);
                let r = 4.0 + 1.2 * depth;
                let alpha = tw * (0.75 + 0.25 * depth);
                out.push(Shape::fill(
                    Ellipse::circle(c.x, c.y, r).cmds(),
                    colors.shade,
                    alpha,
                ));
            }
        }

        let zw = sp.sleep_w.value;
        if face && zw > 0.01 {
            for j in 0..3 {
                let p = (t / 3.0 + j as f32 / 3.0).fract();
                let s = 6.0 + 7.0 * p;
                let c = Point::from_xy(
                    24.0 + 26.0 * p + 4.0 * (p * TAU).sin(),
                    -RY - 2.0 - 42.0 * p,
                );
                let fade = (p * 5.0).min(1.0) * (1.0 - p);
                let h = s / 2.0;
                let cmds = vec![
                    Cmd::Move(Point::from_xy(c.x - h, c.y - h)),
                    Cmd::Line(Point::from_xy(c.x + h, c.y - h)),
                    Cmd::Line(Point::from_xy(c.x - h, c.y + h)),
                    Cmd::Line(Point::from_xy(c.x + h, c.y + h)),
                ];
                out.push(Shape::stroke(cmds, colors.ink, zw * 0.8 * fade, 2.2));
            }
        }

        let ow = sp.offline_w.value;
        if ow > 0.01 {
            let grey = Rgb::hex(0x9AA0A8);
            let (cx, cy) = (30.0, -RY - 14.0);
            for (dx, dy, r) in [
                (-9.0, 2.0, 7.0),
                (0.0, -3.0, 9.0),
                (10.0, 1.0, 7.5),
                (0.0, 4.0, 7.0),
            ] {
                out.push(Shape::fill(
                    Ellipse::circle(cx + dx, cy + dy, r).cmds(),
                    grey,
                    ow * 0.9,
                ));
            }
        }
        out
    }

    /// Approximates the current body with horizontal bands, in canvas logical coordinates
    /// (for the Wayland input region). Never empty; every rect lies inside the canvas.
    pub fn hit_region(&self) -> Vec<Rect> {
        let frame = self.frame();
        let mut pts = crate::geom::flatten(&frame.body, 8);
        frame.pal.map_points(&mut pts);
        let (mut y0, mut y1) = (f32::MAX, f32::MIN);
        for p in &pts {
            y0 = y0.min(p.y);
            y1 = y1.max(p.y);
        }
        let mut out = Vec::with_capacity(HIT_BANDS);
        let h = (y1 - y0) / HIT_BANDS as f32;
        for b in 0..HIT_BANDS {
            let (by0, by1) = (y0 + h * b as f32, y0 + h * (b + 1) as f32);
            let (mut x0, mut x1) = (f32::MAX, f32::MIN);
            let n = pts.len();
            for i in 0..n {
                let (a, c) = (pts[i], pts[(i + 1) % n]);
                // Clip the segment to the band and take its x extent.
                let (lo, hi) = (a.y.min(c.y), a.y.max(c.y));
                if hi < by0 || lo > by1 {
                    continue;
                }
                for y in [by0.max(lo), by1.min(hi)] {
                    let x = if (c.y - a.y).abs() < 1e-4 {
                        a.x
                    } else {
                        a.x + (c.x - a.x) * (y - a.y) / (c.y - a.y)
                    };
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                }
            }
            let pad = 1.0;
            let rx0 = (x0 - pad).clamp(0.0, CANVAS);
            let rx1 = (x1 + pad).clamp(0.0, CANVAS);
            let ry0 = (by0 - pad).clamp(0.0, CANVAS);
            let ry1 = (by1 + pad).clamp(0.0, CANVAS);
            if let Some(r) = Rect::from_ltrb(rx0, ry0, rx1, ry1) {
                out.push(r);
            }
        }
        if out.is_empty() {
            // Degenerate geometry (should not happen): fall back to a box around the feet.
            out.extend(Rect::from_ltrb(
                FEET.0 - RX,
                FEET.1 - 2.0 * RY,
                FEET.0 + RX,
                FEET.1,
            ));
        }
        out
    }
}
