//! Small geometry helpers shared by the tiny-skia renderer and the SVG writer.

use std::f32::consts::TAU;

use tiny_skia::{Path, PathBuilder, Point};

use crate::palette::Rgb;

/// Path command (absolute coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Cmd {
    Move(Point),
    Line(Point),
    /// Quadratic: control, end.
    Quad(Point, Point),
    /// Cubic: control 1, control 2, end.
    Cubic(Point, Point, Point),
    Close,
}

/// Axis-aligned ellipse rotated by `rot` degrees around its centre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ellipse {
    pub cx: f32,
    pub cy: f32,
    pub rx: f32,
    pub ry: f32,
    pub rot: f32,
}

/// Bézier handle length for a quarter ellipse.
const KAPPA: f32 = 0.552_284_8;

impl Ellipse {
    pub(crate) fn new(cx: f32, cy: f32, rx: f32, ry: f32, rot: f32) -> Self {
        Self {
            cx,
            cy,
            rx,
            ry,
            rot,
        }
    }

    pub(crate) fn circle(cx: f32, cy: f32, r: f32) -> Self {
        Self::new(cx, cy, r, r, 0.0)
    }

    /// Point at parametric angle `a` (radians).
    pub(crate) fn point_at(&self, a: f32) -> Point {
        let (x, y) = (self.rx * a.cos(), self.ry * a.sin());
        let (s, c) = self.rot.to_radians().sin_cos();
        Point::from_xy(self.cx + x * c - y * s, self.cy + x * s + y * c)
    }

    /// Closed path of four cubic arcs.
    pub(crate) fn cmds(&self) -> Vec<Cmd> {
        let (s, c) = self.rot.to_radians().sin_cos();
        let m = |x: f32, y: f32| Point::from_xy(self.cx + x * c - y * s, self.cy + x * s + y * c);
        let (rx, ry) = (self.rx, self.ry);
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        vec![
            Cmd::Move(m(rx, 0.0)),
            Cmd::Cubic(m(rx, ky), m(kx, ry), m(0.0, ry)),
            Cmd::Cubic(m(-kx, ry), m(-rx, ky), m(-rx, 0.0)),
            Cmd::Cubic(m(-rx, -ky), m(-kx, -ry), m(0.0, -ry)),
            Cmd::Cubic(m(kx, -ry), m(rx, -ky), m(rx, 0.0)),
            Cmd::Close,
        ]
    }
}

/// `n` points evenly spaced (by angle) on the ellipse.
pub(crate) fn ellipse_samples(e: &Ellipse, n: usize) -> Vec<Point> {
    (0..n)
        .map(|i| e.point_at(i as f32 * TAU / n as f32))
        .collect()
}

/// Closed smooth curve through `pts` (uniform Catmull-Rom converted to cubic Béziers).
/// Handles are scaled so that points on a circle give a near-perfect circle.
pub(crate) fn catmull_rom_closed(pts: &[Point]) -> Vec<Cmd> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    // For 8 points, ideal handle (4/3·tan(π/16)) vs Catmull-Rom (sin(π/4)/3) ≈ 1.125.
    let k = if n == 8 { 1.125 / 6.0 } else { 1.0 / 6.0 };
    let tangent = |i: usize| {
        let a = pts[(i + n - 1) % n];
        let b = pts[(i + 1) % n];
        Point::from_xy((b.x - a.x) * k, (b.y - a.y) * k)
    };
    let mut out = Vec::with_capacity(n + 2);
    out.push(Cmd::Move(pts[0]));
    for i in 0..n {
        let j = (i + 1) % n;
        let (ti, tj) = (tangent(i), tangent(j));
        out.push(Cmd::Cubic(
            Point::from_xy(pts[i].x + ti.x, pts[i].y + ti.y),
            Point::from_xy(pts[j].x - tj.x, pts[j].y - tj.y),
            pts[j],
        ));
    }
    out.push(Cmd::Close);
    out
}

/// Polyline approximation of a path (each curve split into `steps` segments).
pub(crate) fn flatten(cmds: &[Cmd], steps: usize) -> Vec<Point> {
    let mut out = Vec::new();
    let mut cur = Point::zero();
    for c in cmds {
        match *c {
            Cmd::Move(p) | Cmd::Line(p) => {
                out.push(p);
                cur = p;
            }
            Cmd::Quad(c1, p) => {
                for s in 1..=steps {
                    let t = s as f32 / steps as f32;
                    let u = 1.0 - t;
                    out.push(Point::from_xy(
                        u * u * cur.x + 2.0 * u * t * c1.x + t * t * p.x,
                        u * u * cur.y + 2.0 * u * t * c1.y + t * t * p.y,
                    ));
                }
                cur = p;
            }
            Cmd::Cubic(c1, c2, p) => {
                for s in 1..=steps {
                    let t = s as f32 / steps as f32;
                    let u = 1.0 - t;
                    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    out.push(Point::from_xy(
                        a * cur.x + b * c1.x + c * c2.x + d * p.x,
                        a * cur.y + b * c1.y + c * c2.y + d * p.y,
                    ));
                }
                cur = p;
            }
            Cmd::Close => {}
        }
    }
    out
}

/// tiny-skia path from commands.
pub(crate) fn to_path(cmds: &[Cmd]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for c in cmds {
        match *c {
            Cmd::Move(p) => pb.move_to(p.x, p.y),
            Cmd::Line(p) => pb.line_to(p.x, p.y),
            Cmd::Quad(c1, p) => pb.quad_to(c1.x, c1.y, p.x, p.y),
            Cmd::Cubic(c1, c2, p) => pb.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y),
            Cmd::Close => pb.close(),
        }
    }
    pb.finish()
}

/// SVG path data from commands.
pub(crate) fn to_svg_d(cmds: &[Cmd]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for c in cmds {
        // Writing to a String cannot fail.
        let _ = match *c {
            Cmd::Move(p) => write!(s, "M{:.2} {:.2}", p.x, p.y),
            Cmd::Line(p) => write!(s, "L{:.2} {:.2}", p.x, p.y),
            Cmd::Quad(c1, p) => write!(s, "Q{:.2} {:.2} {:.2} {:.2}", c1.x, c1.y, p.x, p.y),
            Cmd::Cubic(c1, c2, p) => write!(
                s,
                "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                c1.x, c1.y, c2.x, c2.y, p.x, p.y
            ),
            Cmd::Close => write!(s, "Z"),
        };
    }
    s
}

/// A filled or stroked shape with a flat colour.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Shape {
    pub cmds: Vec<Cmd>,
    pub color: Rgb,
    pub alpha: f32,
    /// `Some(width)` = stroked with round caps/joins, `None` = filled.
    pub stroke: Option<f32>,
}

impl Shape {
    pub(crate) fn fill(cmds: Vec<Cmd>, color: Rgb, alpha: f32) -> Self {
        Self {
            cmds,
            color,
            alpha,
            stroke: None,
        }
    }

    pub(crate) fn stroke(cmds: Vec<Cmd>, color: Rgb, alpha: f32, width: f32) -> Self {
        Self {
            cmds,
            color,
            alpha,
            stroke: Some(width),
        }
    }

    pub(crate) fn polyline(
        pts: &[Point],
        closed: bool,
        color: Rgb,
        alpha: f32,
        width: f32,
    ) -> Self {
        let mut cmds = Vec::with_capacity(pts.len() + 1);
        for (i, p) in pts.iter().enumerate() {
            cmds.push(if i == 0 { Cmd::Move(*p) } else { Cmd::Line(*p) });
        }
        if closed {
            cmds.push(Cmd::Close);
        }
        Self::stroke(cmds, color, alpha, width)
    }
}

/// Closed polygon commands.
pub(crate) fn polygon(pts: &[Point]) -> Vec<Cmd> {
    let mut cmds: Vec<Cmd> = pts
        .iter()
        .enumerate()
        .map(|(i, p)| if i == 0 { Cmd::Move(*p) } else { Cmd::Line(*p) })
        .collect();
    cmds.push(Cmd::Close);
    cmds
}
