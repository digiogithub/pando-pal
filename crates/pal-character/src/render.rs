//! tiny-skia rasteriser for a [`Frame`].

use tiny_skia::{
    FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PixmapMut, Point,
    RadialGradient, Shader, SpreadMode, Stroke, Transform,
};

use crate::character::{Character, Frame, RY};
use crate::form::{BodyStyle, Face, Layer};
use crate::geom::{Cmd, Ellipse, Shape, polygon, to_path};
use crate::palette::Rgb;

impl Character {
    /// Draws the current frame into `pixmap`, whose size should be
    /// `ceil(CANVAS * scale)` square (smaller or larger pixmaps are fine, the drawing is
    /// just clipped / leaves space). `scale` is the output's (fractional) scale factor.
    ///
    /// The pixmap is **not** cleared: the caller clears it to transparent first. Drawing is
    /// anti-aliased, source-over, premultiplied RGBA (what tiny-skia and `wl_shm`
    /// ARGB8888 expect, after the usual RGBA→BGRA swizzle).
    pub fn render(&self, pixmap: &mut PixmapMut<'_>, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let f = self.frame();
        draw_frame(pixmap, &f, scale);
    }
}

fn draw_frame(pm: &mut PixmapMut<'_>, f: &Frame, scale: f32) {
    let base = Transform::from_scale(scale, scale);
    let pal = base.pre_concat(f.pal);
    let c = &f.colors;

    // Contact shadow (canvas coordinates).
    let (se, sa) = f.shadow;
    fill_radial(
        pm,
        &se,
        base,
        &[
            (0.0, Rgb::hex(0x000000), sa),
            (0.55, Rgb::hex(0x000000), sa * 0.7),
            (1.0, Rgb::hex(0x000000), 0.0),
        ],
    );

    for s in &f.aura {
        draw_shape(pm, s, pal);
    }
    draw_layers(pm, &f.under, pal);

    // Body: classic soft look (base, lower shade, rim), flat, or not drawn.
    let shade = shade_shader(f);
    if let Some(body) = to_path(&f.body) {
        match f.style {
            BodyStyle::Soft => {
                pm.fill_path(&body, &solid(c.base, 1.0), FillRule::Winding, pal, None);
                if let Some(sh) = shade.clone() {
                    pm.fill_path(&body, &paint(sh), FillRule::Winding, pal, None);
                }
                let stroke = Stroke {
                    width: 1.4,
                    ..Stroke::default()
                };
                pm.stroke_path(&body, &solid(c.shade, 0.45), &stroke, pal, None);
            }
            BodyStyle::Flat {
                fill,
                alpha,
                stroke,
            } => {
                pm.fill_path(&body, &solid(fill, alpha), FillRule::Winding, pal, None);
                if let Some((color, a, width)) = stroke {
                    let stroke = Stroke {
                        width,
                        ..Stroke::default()
                    };
                    pm.stroke_path(&body, &solid(color, a), &stroke, pal, None);
                }
            }
            BodyStyle::Hidden => {}
        }
    }

    // Gloss.
    let (he, ha) = f.highlight;
    fill_radial(
        pm,
        &he,
        pal,
        &[
            (0.0, c.highlight, ha),
            (0.5, c.highlight, ha * 0.75),
            (1.0, c.highlight, 0.0),
        ],
    );

    draw_layers(pm, &f.over, pal);

    // Eyes.
    if f.face == Face::Simple {
        draw_simple_eyes(pm, f, pal);
    }
    for eye in f.eyes.iter().filter(|_| f.face == Face::Lids) {
        if eye.visible {
            draw_shape(pm, &Shape::fill(eye.sclera.cmds(), c.sclera, 1.0), pal);
            let (pc, pr) = eye.pupil;
            draw_shape(
                pm,
                &Shape::fill(Ellipse::circle(pc.x, pc.y, pr).cmds(), c.ink, 1.0),
                pal,
            );
            let (gc, gr) = eye.glint;
            draw_shape(
                pm,
                &Shape::fill(Ellipse::circle(gc.x, gc.y, gr).cmds(), c.sclera, 0.95),
                pal,
            );
        }
        for lid in [&eye.lid, &eye.cheek] {
            if lid.is_empty() {
                continue;
            }
            if let Some(lid) = to_path(&polygon(lid)) {
                pm.fill_path(&lid, &solid(c.base, 1.0), FillRule::Winding, pal, None);
                if let Some(sh) = shade.clone() {
                    pm.fill_path(&lid, &paint(sh), FillRule::Winding, pal, None);
                }
            }
        }
        if let Some(([a, b, e], alpha)) = eye.lash {
            let cmds = vec![Cmd::Move(a), Cmd::Quad(b, e)];
            draw_shape(pm, &Shape::stroke(cmds, c.ink, alpha, 2.4), pal);
        }
    }

    if let Some(m) = &f.mouth {
        draw_shape(pm, m, pal);
    }
}

/// Eyes without lids: the sclera shrinks vertically to blink, a lash when shut.
fn draw_simple_eyes(pm: &mut PixmapMut<'_>, f: &Frame, ts: Transform) {
    let c = &f.colors;
    for eye in &f.eyes {
        let s = eye.sclera;
        let open = eye.open.clamp(0.0, 1.0);
        if open > 0.2 {
            let ry = s.ry * open;
            draw_shape(
                pm,
                &Shape::fill(
                    Ellipse::new(s.cx, s.cy, s.rx, ry, 0.0).cmds(),
                    c.sclera,
                    1.0,
                ),
                ts,
            );
            let (pc, pr) = eye.pupil;
            let pr = pr.min(ry * 0.8);
            let py = pc.y.clamp(s.cy - ry + pr, s.cy + ry - pr);
            draw_shape(
                pm,
                &Shape::fill(Ellipse::circle(pc.x, py, pr).cmds(), c.ink, 1.0),
                ts,
            );
            let (gc, gr) = eye.glint;
            if open > 0.6 {
                draw_shape(
                    pm,
                    &Shape::fill(Ellipse::circle(gc.x, gc.y, gr).cmds(), c.sclera, 0.95),
                    ts,
                );
            }
        } else {
            let y = s.cy + s.ry * 0.15;
            let cmds = vec![
                Cmd::Move(Point::from_xy(s.cx - s.rx * 0.95, y)),
                Cmd::Quad(
                    Point::from_xy(s.cx, y + s.ry * 0.75),
                    Point::from_xy(s.cx + s.rx * 0.95, y),
                ),
            ];
            draw_shape(pm, &Shape::stroke(cmds, c.ink, 1.0, 2.4), ts);
        }
    }
}

fn draw_layers(pm: &mut PixmapMut<'_>, layers: &[Layer], ts: Transform) {
    for l in layers {
        match l {
            Layer::Shape(s) => draw_shape(pm, s, ts),
            Layer::Radial(e, stops) => fill_radial(pm, e, ts, stops),
        }
    }
}

fn shade_shader(f: &Frame) -> Option<Shader<'static>> {
    let (top, bottom) = f.body_y;
    let c = f.colors.shade;
    LinearGradient::new(
        Point::from_xy(0.0, top + (bottom - top) * 0.4),
        Point::from_xy(0.0, RY),
        vec![
            GradientStop::new(0.0, c.with_alpha(0.0)),
            GradientStop::new(0.6, c.with_alpha(f.shade_alpha * 0.55)),
            GradientStop::new(1.0, c.with_alpha(f.shade_alpha)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
}

fn paint(shader: Shader<'static>) -> Paint<'static> {
    Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    }
}

fn solid(c: Rgb, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c.with_alpha(a));
    p.anti_alias = true;
    p
}

fn draw_shape(pm: &mut PixmapMut<'_>, s: &Shape, ts: Transform) {
    if s.alpha <= 0.002 {
        return;
    }
    let Some(path) = to_path(&s.cmds) else {
        return;
    };
    let p = solid(s.color, s.alpha);
    match s.stroke {
        None => pm.fill_path(&path, &p, FillRule::Winding, ts, None),
        Some(width) => {
            let stroke = Stroke {
                width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pm.stroke_path(&path, &p, &stroke, ts, None);
        }
    }
}

/// Fills `e` with a radial gradient (stops: offset, colour, alpha) centred on it.
fn fill_radial(pm: &mut PixmapMut<'_>, e: &Ellipse, ts: Transform, stops: &[(f32, Rgb, f32)]) {
    if e.rx <= 0.0 || e.ry <= 0.0 {
        return;
    }
    let local = Transform::from_translate(e.cx, e.cy)
        .pre_concat(Transform::from_rotate(e.rot))
        .pre_scale(e.rx, e.ry);
    let stops = stops
        .iter()
        .map(|&(o, c, a)| GradientStop::new(o, c.with_alpha(a)))
        .collect();
    let Some(shader) = RadialGradient::new(
        Point::zero(),
        Point::zero(),
        1.0,
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let Some(path) = to_path(&Ellipse::circle(0.0, 0.0, 1.0).cmds()) else {
        return;
    };
    pm.fill_path(
        &path,
        &paint(shader),
        FillRule::Winding,
        ts.pre_concat(local),
        None,
    );
}
