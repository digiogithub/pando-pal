//! Character forms: the classic soft ball and the alternative looks.
//!
//! Every form shares the state machine, the springs and the `pal` transform (breathing,
//! squash, tilt, drag stretch, landing), so they all move and react alike; a form only
//! changes the outline (also the hit region) and what is drawn on and around it.

use std::f32::consts::{PI, TAU};
use std::fmt;
use std::str::FromStr;

use tiny_skia::Point;

use crate::character::{Character, RX, RY};
use crate::geom::{Cmd, Ellipse, Shape, catmull_rom_closed};
use crate::palette::{Colors, Rgb};

/// Dark fill of screens and pills (same in every palette).
const SCREEN: Rgb = Rgb::hex(0x10181A);

/// The character's look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Form {
    /// The soft ball with eyes.
    #[default]
    Classic,
    /// A translucent, shape-shifting cell with a nucleus.
    Cell,
    /// A floating flame (will-o'-the-wisp).
    Wisp,
    /// A screen-faced robot head with an antenna.
    Bot,
    /// Faceless: five audio bars in a pill.
    Waves,
    /// Faceless: three linked nodes around a centre.
    Constellation,
    /// Faceless: a core of light with an orbiting arc.
    Lumen,
}

impl Form {
    /// All forms in display order.
    pub const ALL: [Form; 7] = [
        Form::Classic,
        Form::Cell,
        Form::Wisp,
        Form::Bot,
        Form::Waves,
        Form::Constellation,
        Form::Lumen,
    ];

    /// Config / IPC name.
    pub fn name(self) -> &'static str {
        match self {
            Form::Classic => "classic",
            Form::Cell => "cell",
            Form::Wisp => "wisp",
            Form::Bot => "bot",
            Form::Waves => "waves",
            Form::Constellation => "constellation",
            Form::Lumen => "lumen",
        }
    }

    /// Whether the form has eyes (and shows the thinking dots and sleeping "z").
    pub fn has_face(self) -> bool {
        matches!(self, Form::Classic | Form::Cell | Form::Wisp | Form::Bot)
    }

    /// Floats above its shadow instead of standing on it.
    pub(crate) fn hovers(self) -> bool {
        matches!(self, Form::Wisp | Form::Lumen)
    }

    /// Gain of the outline noise (the cell wobbles a lot more).
    pub(crate) fn noise_gain(self) -> f32 {
        if self == Form::Cell { 3.2 } else { 1.0 }
    }
}

impl fmt::Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Error for an unknown form name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownForm(pub String);

impl fmt::Display for UnknownForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown form {:?} (expected classic|cell|wisp|bot|waves|constellation|lumen)",
            self.0
        )
    }
}

impl std::error::Error for UnknownForm {}

impl FromStr for Form {
    type Err = UnknownForm;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let key = s.trim().to_lowercase();
        Form::ALL
            .into_iter()
            .find(|f| f.name() == key)
            .ok_or_else(|| UnknownForm(s.to_owned()))
    }
}

/// How the outline itself is painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BodyStyle {
    /// Base colour, lower shade gradient and a soft rim (classic, bot).
    Soft,
    /// One colour with an optional outline stroke (colour, alpha, width).
    Flat {
        fill: Rgb,
        alpha: f32,
        stroke: Option<(Rgb, f32, f32)>,
    },
    /// Not painted: the outline is only the hit region.
    Hidden,
}

/// How the eyes are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Face {
    /// Sclera, pupil and body-coloured lids (needs an opaque body around the eyes).
    Lids,
    /// Sclera and pupil that shrink vertically to blink (any background).
    Simple,
    /// No eyes (faceless forms, or eyes drawn in the form's layers).
    None,
}

/// One drawing layer in `pal`-local coordinates.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Layer {
    Shape(Shape),
    /// Radial gradient filling the ellipse: (offset, colour, alpha) stops.
    Radial(Ellipse, Vec<(f32, Rgb, f32)>),
}

/// What a form adds to the frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Look {
    pub body: Vec<Cmd>,
    pub style: BodyStyle,
    pub face: Face,
    /// Drawn before the body.
    pub under: Vec<Layer>,
    /// Drawn after the body, before the eyes.
    pub over: Vec<Layer>,
    /// Alpha of the classic gloss (0 = none).
    pub gloss: f32,
}

/// Levels the form layers react to, read from the character's springs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Levels {
    pub time: f32,
    /// Rotation phase (radians), faster while thinking.
    pub spin: f32,
    pub listen: f32,
    pub think: f32,
    pub sleep: f32,
    pub mic: f32,
    pub speech: f32,
    pub eye_open: f32,
    pub eye_size: f32,
    pub look: (f32, f32),
}

impl Character {
    /// The current form's outline and layers. `classic_body` is the soft-ball outline.
    pub(crate) fn look(&self, classic_body: Vec<Cmd>, c: &Colors, l: &Levels) -> Look {
        match self.form() {
            Form::Classic => Look {
                body: classic_body,
                style: BodyStyle::Soft,
                face: Face::Lids,
                under: Vec::new(),
                over: Vec::new(),
                gloss: 1.0,
            },
            Form::Cell => cell(classic_body, c, l),
            Form::Wisp => wisp(c, l),
            Form::Bot => bot(c, l),
            Form::Waves => waves(c, l),
            Form::Constellation => constellation(c, l),
            Form::Lumen => lumen(c, l),
        }
    }
}

fn fill(cmds: Vec<Cmd>, color: Rgb, alpha: f32) -> Layer {
    Layer::Shape(Shape::fill(cmds, color, alpha))
}

fn circle(cx: f32, cy: f32, r: f32) -> Vec<Cmd> {
    Ellipse::circle(cx, cy, r).cmds()
}

/// Rounded rectangle (quadratic corners).
pub(crate) fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Vec<Cmd> {
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    let p = Point::from_xy;
    vec![
        Cmd::Move(p(x0 + r, y0)),
        Cmd::Line(p(x1 - r, y0)),
        Cmd::Quad(p(x1, y0), p(x1, y0 + r)),
        Cmd::Line(p(x1, y1 - r)),
        Cmd::Quad(p(x1, y1), p(x1 - r, y1)),
        Cmd::Line(p(x0 + r, y1)),
        Cmd::Quad(p(x0, y1), p(x0, y1 - r)),
        Cmd::Line(p(x0, y0 + r)),
        Cmd::Quad(p(x0, y0), p(x0 + r, y0)),
        Cmd::Close,
    ]
}

fn cell(body: Vec<Cmd>, c: &Colors, l: &Levels) -> Look {
    let t = l.time;
    let drift = |k: f32, a: f32| (a * (t * k).sin(), a * (t * k * 1.3 + 1.0).cos());
    let (nx, ny) = drift(0.7, 3.0);
    let (ox, oy) = drift(1.1, 2.0);
    Look {
        body,
        style: BodyStyle::Flat {
            fill: c.base,
            alpha: 0.5,
            stroke: Some((c.shade, 0.95, 2.6)),
        },
        face: Face::Simple,
        under: Vec::new(),
        over: vec![
            fill(circle(20.0 + nx, 22.0 + ny, 11.0), c.shade, 0.45),
            fill(circle(-26.0 + ox, 24.0 + oy, 4.5), c.shade, 0.4),
            fill(circle(-15.0 - ox, 34.0 - oy, 2.8), c.shade, 0.4),
            fill(circle(30.0 - oy, -24.0 + ox, 3.2), c.shade, 0.3),
        ],
        gloss: 0.55,
    }
}

fn wisp(c: &Colors, l: &Levels) -> Look {
    let t = l.time;
    let calm = 1.0 - 0.7 * l.sleep;
    let speak = 1.0 + 0.5 * l.speech;
    let tip_x = calm * (7.0 * (t * 7.3).sin() + 3.5 * (t * 11.1).sin());
    let wob = |k: f32| calm * 2.5 * (t * 9.0 + k).sin();
    let tip_y = -RY * (1.42 + 0.12 * l.speech * (t * 15.0).sin().abs()) * speak.min(1.2);
    let p = Point::from_xy;
    let pts = [
        p(0.0, RY),
        p(RX * 0.62, RY * 0.86),
        p(RX * 0.88, RY * 0.36),
        p(RX * 0.74 + wob(0.0), -RY * 0.26),
        p(RX * 0.36 + wob(1.0), -RY * 0.78),
        p(tip_x, tip_y),
        p(-RX * 0.34 + wob(2.0), -RY * 0.72),
        p(-RX * 0.78 + wob(3.0), -RY * 0.2),
        p(-RX * 0.88, RY * 0.38),
        p(-RX * 0.62, RY * 0.86),
    ];
    Look {
        body: catmull_rom_closed(&pts),
        style: BodyStyle::Flat {
            fill: c.base,
            alpha: 0.95,
            stroke: None,
        },
        face: Face::Simple,
        under: vec![Layer::Radial(
            Ellipse::new(0.0, RY * 0.05, RX * 1.45, RY * 1.55, 0.0),
            vec![
                (0.0, c.base, 0.42 * calm),
                (0.6, c.base, 0.14 * calm),
                (1.0, c.base, 0.0),
            ],
        )],
        over: vec![Layer::Radial(
            Ellipse::new(0.0, RY * 0.12, RX * 0.72, RY * 0.78, 0.0),
            vec![
                (0.0, c.highlight, 0.95),
                (0.6, c.highlight, 0.6),
                (1.0, c.highlight, 0.0),
            ],
        )],
        gloss: 0.0,
    }
}

fn bot(c: &Colors, l: &Levels) -> Look {
    let t = l.time;
    let (x0, x1, y0, y1) = (-RX * 0.92, RX * 0.92, -RY * 0.95, RY);
    let glow = c.base.mix(Rgb::hex(0xFFFFFF), 0.3);
    let mut over = vec![
        Layer::Shape(Shape::stroke(
            vec![
                Cmd::Move(Point::from_xy(0.0, y0)),
                Cmd::Line(Point::from_xy(0.0, y0 - 16.0)),
            ],
            c.shade,
            1.0,
            3.2,
        )),
        fill(circle(x0 - 1.0, -RY * 0.05, 6.0), c.shade, 1.0),
        fill(circle(x1 + 1.0, -RY * 0.05, 6.0), c.shade, 1.0),
        fill(
            rounded_rect(x0 + 11.0, -RY * 0.72, x1 - 11.0, RY * 0.5, 13.0),
            SCREEN,
            1.0,
        ),
    ];
    // Antenna LED: slow blink, fast while speaking, dim while sleeping.
    let rate = 4.0 + 20.0 * l.speech + 6.0 * l.think;
    let led = if (t * rate).sin() > 0.0 { 1.0 } else { 0.35 };
    over.push(fill(
        circle(0.0, y0 - 21.0, 5.5),
        glow,
        led * (1.0 - 0.7 * l.sleep),
    ));
    // Pixel eyes on the screen: they blink, grow and look around.
    let open = l.eye_open.clamp(0.0, 1.0);
    let (w, h) = (11.0 * l.eye_size, (17.0 * l.eye_size * open).max(2.5));
    let (lx, ly) = (l.look.0 * 6.0, l.look.1 * 5.0 - 3.0 * l.think);
    for side in [-1.0, 1.0] {
        let cx = side * 16.0 + lx;
        let cy = -RY * 0.2 + ly;
        over.push(fill(
            rounded_rect(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0, 4.0),
            glow,
            1.0,
        ));
    }
    let mh = 3.0 + 11.0 * l.speech;
    let my = RY * 0.24;
    over.push(fill(
        rounded_rect(-8.0, my - mh / 2.0, 8.0, my + mh / 2.0, 1.5),
        glow,
        0.95,
    ));
    Look {
        body: rounded_rect(x0, y0, x1, y1, 20.0),
        style: BodyStyle::Soft,
        face: Face::None,
        under: Vec::new(),
        over,
        gloss: 0.6,
    }
}

fn waves(c: &Colors, l: &Levels) -> Look {
    let t = l.time;
    let (y0, y1) = (-RY * 0.45, RY);
    let cy = (y0 + y1) / 2.0;
    let half = 26.0;
    let mut over = Vec::new();
    for i in 0..5 {
        let k = i as f32;
        let idle = 0.38 + 0.22 * (t * 2.2 + k * 0.7).sin();
        let listen = 0.3 + (0.25 + 0.45 * l.mic) * (0.6 + 0.4 * (t * 9.0 + k * 1.3).sin());
        let wave = (t * 4.0 - k * 0.9).cos().max(0.0);
        let think = 0.3 + 0.65 * wave * wave;
        let mut h = idle + (listen - idle) * l.listen;
        h += (think - h) * l.think;
        h += l.speech * 0.6 * (0.55 + 0.45 * (t * 14.0 + k * 2.1).sin());
        h += (0.16 - h) * l.sleep;
        let hh = (half * h.clamp(0.12, 1.0)).max(4.5);
        let x = (k - 2.0) * 17.0;
        let color = if i == 2 { c.highlight } else { c.base };
        over.push(fill(
            rounded_rect(x - 4.5, cy - hh, x + 4.5, cy + hh, 4.5),
            color,
            1.0,
        ));
    }
    Look {
        body: rounded_rect(-RX, y0, RX, y1, (y1 - y0) / 2.0),
        style: BodyStyle::Flat {
            fill: SCREEN,
            alpha: 1.0,
            stroke: Some((c.shade, 0.6, 1.5)),
        },
        face: Face::None,
        under: Vec::new(),
        over,
        gloss: 0.0,
    }
}

fn constellation(c: &Colors, l: &Levels) -> Look {
    let t = l.time;
    let (cx, cy, r) = (0.0, RY * 0.06, 44.0);
    let dim = 1.0 - 0.55 * l.sleep;
    let nodes: Vec<Point> = (0..3)
        .map(|k| {
            let a = l.spin - PI / 2.0 + k as f32 * TAU / 3.0;
            Point::from_xy(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    let flicker = 1.0 - l.think * 0.55 * (1.0 - (t * 9.0).sin().abs());
    let mut tri = nodes.clone();
    tri.push(nodes[0]);
    let mut over = vec![
        fill(crate::geom::polygon(&nodes), c.base, 0.16 * dim),
        Layer::Shape(Shape::polyline(
            &tri,
            false,
            c.shade,
            0.85 * dim * flicker,
            2.6,
        )),
    ];
    for n in &nodes {
        over.push(Layer::Shape(Shape::polyline(
            &[*n, Point::from_xy(cx, cy)],
            false,
            c.shade,
            0.6 * dim * flicker,
            2.0,
        )));
    }
    for (k, n) in nodes.iter().enumerate() {
        let k = k as f32;
        let pulse = 1.0
            + 0.22 * (t * 2.6 + k * 2.1).sin()
            + 0.5 * l.speech * (t * 12.0 + k).sin().abs()
            + 0.2 * l.mic * l.listen;
        over.push(fill(circle(n.x, n.y, 8.5 * pulse), c.base, dim));
        over.push(fill(circle(n.x, n.y, 8.5 * pulse), c.shade, 0.35 * dim));
    }
    over.push(fill(circle(cx, cy, 6.0), c.ink, dim));
    Look {
        body: circle(cx, cy, RY * 0.9),
        style: BodyStyle::Hidden,
        face: Face::None,
        under: vec![Layer::Radial(
            Ellipse::circle(cx, cy, RY * 1.05),
            vec![(0.0, c.base, 0.22 * dim), (1.0, c.base, 0.0)],
        )],
        over,
        gloss: 0.0,
    }
}

fn lumen(c: &Colors, l: &Levels) -> Look {
    let dim = 1.0 - 0.55 * l.sleep;
    let ring = RY * 0.96;
    let core = 31.0 + 3.0 * l.speech + 2.0 * l.listen;
    let arc: Vec<Point> = (0..=24)
        .map(|k| {
            let a = l.spin + 1.4 * k as f32 / 24.0;
            Point::from_xy(ring * a.cos(), ring * a.sin())
        })
        .collect();
    let full: Vec<Point> = (0..=48)
        .map(|k| {
            let a = TAU * k as f32 / 48.0;
            Point::from_xy(ring * a.cos(), ring * a.sin())
        })
        .collect();
    let flow = l.spin * 1.6;
    let (fx, fy) = (10.0 * flow.cos(), 10.0 * flow.sin());
    Look {
        body: circle(0.0, 0.0, RY),
        style: BodyStyle::Hidden,
        face: Face::None,
        under: vec![Layer::Radial(
            Ellipse::circle(0.0, 0.0, core * 1.6),
            vec![
                (0.0, c.base, 0.45 * dim),
                (0.6, c.base, 0.15 * dim),
                (1.0, c.base, 0.0),
            ],
        )],
        over: vec![
            Layer::Shape(Shape::polyline(&full, false, c.shade, 0.2 * dim, 1.2)),
            Layer::Shape(Shape::polyline(
                &arc,
                false,
                c.shade,
                (0.95 - 0.75 * l.sleep).max(0.15),
                3.2,
            )),
            fill(circle(0.0, 0.0, core), c.base, dim),
            Layer::Radial(
                Ellipse::circle(7.0, 9.0, core * 0.62),
                vec![(0.0, c.shade, 0.6 * dim), (1.0, c.shade, 0.0)],
            ),
            Layer::Radial(
                Ellipse::new(fx, fy, core * 0.5, core * 0.28, flow.to_degrees()),
                vec![(0.0, c.highlight, 0.55 * dim), (1.0, c.highlight, 0.0)],
            ),
            Layer::Radial(
                Ellipse::circle(-8.0, -10.0, core * 0.7),
                vec![(0.0, c.highlight, 0.95 * dim), (1.0, c.highlight, 0.0)],
            ),
        ],
        gloss: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for f in Form::ALL {
            assert_eq!(f.name().parse::<Form>(), Ok(f));
        }
        assert_eq!(" Lumen ".parse::<Form>(), Ok(Form::Lumen));
        assert!("blob".parse::<Form>().is_err());
    }

    #[test]
    fn rounded_rect_is_closed() {
        let r = rounded_rect(0.0, 0.0, 10.0, 6.0, 20.0);
        assert_eq!(r.first(), Some(&Cmd::Move(Point::from_xy(3.0, 0.0))));
        assert_eq!(r.last(), Some(&Cmd::Close));
    }
}
