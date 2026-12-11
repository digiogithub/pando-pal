//! Standalone SVG export of the current frame (proposal §4.1 structure).

use std::fmt::Write;

use crate::CANVAS;
use crate::character::{Character, RY};
use crate::geom::{Cmd, Ellipse, Shape, polygon, to_svg_d};

impl Character {
    /// The current frame as a standalone SVG document (viewBox = canvas logical size).
    ///
    /// Structure: `#shadow`, then `g#pal` (transform = body centre → canvas) holding
    /// `g#aura`, `path#body`, `path#shade`, `ellipse#highlight`, `g#eyes` (`g#eye-l`,
    /// `g#eye-r`, each with `.sclera`, `.pupil`, `.glint`, `.lid`, `.lash`) and `path#mouth`
    /// (present but `visibility="hidden"` when the mouth is off).
    pub fn to_svg(&self) -> String {
        let f = self.frame();
        let c = &f.colors;
        let mut s = String::with_capacity(4096);
        // `write!` into a String cannot fail; results are ignored on purpose.
        let _ = writeln!(
            s,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {CANVAS} {CANVAS}" width="{CANVAS}" height="{CANVAS}">"##
        );
        let (top, bottom) = f.body_y;
        let _ = writeln!(
            s,
            concat!(
                "  <defs>\n",
                r##"    <radialGradient id="pal-shadow"><stop offset="0" stop-color="#000" stop-opacity="{sa:.3}"/><stop offset="0.55" stop-color="#000" stop-opacity="{sa7:.3}"/><stop offset="1" stop-color="#000" stop-opacity="0"/></radialGradient>"##,
                "\n",
                r##"    <radialGradient id="pal-gloss"><stop offset="0" stop-color="{hl}" stop-opacity="{ha:.3}"/><stop offset="0.5" stop-color="{hl}" stop-opacity="{ha75:.3}"/><stop offset="1" stop-color="{hl}" stop-opacity="0"/></radialGradient>"##,
                "\n",
                r##"    <linearGradient id="pal-shade" gradientUnits="userSpaceOnUse" x1="0" y1="{y1:.2}" x2="0" y2="{y2:.2}"><stop offset="0" stop-color="{sh}" stop-opacity="0"/><stop offset="0.6" stop-color="{sh}" stop-opacity="{s6:.3}"/><stop offset="1" stop-color="{sh}" stop-opacity="{s1:.3}"/></linearGradient>"##,
                "\n",
                "  </defs>"
            ),
            sa = f.shadow.1,
            sa7 = f.shadow.1 * 0.7,
            hl = c.highlight.to_hex(),
            ha = f.highlight.1,
            ha75 = f.highlight.1 * 0.75,
            y1 = top + (bottom - top) * 0.4,
            y2 = RY,
            sh = c.shade.to_hex(),
            s6 = f.shade_alpha * 0.55,
            s1 = f.shade_alpha,
        );
        let se = f.shadow.0;
        let _ = writeln!(
            s,
            r##"  <ellipse id="shadow" cx="{:.2}" cy="{:.2}" rx="{:.2}" ry="{:.2}" fill="url(#pal-shadow)"/>"##,
            se.cx, se.cy, se.rx, se.ry
        );
        let t = f.pal;
        let _ = writeln!(
            s,
            r##"  <g id="pal" transform="matrix({:.4} {:.4} {:.4} {:.4} {:.3} {:.3})">"##,
            t.sx, t.ky, t.kx, t.sy, t.tx, t.ty
        );
        s.push_str("    <g id=\"aura\">");
        for shape in &f.aura {
            s.push_str("\n      ");
            shape_el(&mut s, shape, "");
        }
        s.push_str("</g>\n");
        let body = to_svg_d(&f.body);
        let _ = writeln!(
            s,
            r##"    <path id="body" d="{body}" fill="{}" stroke="{}" stroke-opacity="0.45" stroke-width="1.4"/>"##,
            c.base.to_hex(),
            c.shade.to_hex()
        );
        let _ = writeln!(
            s,
            r##"    <path id="shade" d="{body}" fill="url(#pal-shade)"/>"##
        );
        let he = f.highlight.0;
        let _ = writeln!(
            s,
            r##"    <ellipse id="highlight" cx="{:.2}" cy="{:.2}" rx="{:.2}" ry="{:.2}" transform="rotate({:.1} {:.2} {:.2})" fill="url(#pal-gloss)"/>"##,
            he.cx, he.cy, he.rx, he.ry, he.rot, he.cx, he.cy
        );
        s.push_str("    <g id=\"eyes\">\n");
        for (eye, id) in f.eyes.iter().zip(["eye-l", "eye-r"]) {
            let vis = if eye.visible {
                ""
            } else {
                r##" visibility="hidden""##
            };
            let _ = write!(s, r##"      <g id="{id}">"##);
            let e: Ellipse = eye.sclera;
            let _ = write!(
                s,
                r##"<ellipse class="sclera" cx="{:.2}" cy="{:.2}" rx="{:.2}" ry="{:.2}" fill="{}"{vis}/>"##,
                e.cx,
                e.cy,
                e.rx,
                e.ry,
                c.sclera.to_hex()
            );
            let (pc, pr) = eye.pupil;
            let _ = write!(
                s,
                r##"<circle class="pupil" cx="{:.2}" cy="{:.2}" r="{:.2}" fill="{}"{vis}/>"##,
                pc.x,
                pc.y,
                pr,
                c.ink.to_hex()
            );
            let (gc, gr) = eye.glint;
            let _ = write!(
                s,
                r##"<circle class="glint" cx="{:.2}" cy="{:.2}" r="{:.2}" fill="{}" fill-opacity="0.95"{vis}/>"##,
                gc.x,
                gc.y,
                gr,
                c.sclera.to_hex()
            );
            let lid = if eye.lid.is_empty() {
                String::new()
            } else {
                to_svg_d(&polygon(&eye.lid))
            };
            let _ = write!(
                s,
                r##"<path class="lid" d="{lid}" fill="{}"/>"##,
                c.base.to_hex()
            );
            if !eye.cheek.is_empty() {
                let _ = write!(
                    s,
                    r##"<path class="cheek" d="{}" fill="{}"/>"##,
                    to_svg_d(&polygon(&eye.cheek)),
                    c.base.to_hex()
                );
            }
            if let Some(([a, b, e], alpha)) = eye.lash {
                let shape = Shape::stroke(vec![Cmd::Move(a), Cmd::Quad(b, e)], c.ink, alpha, 2.4);
                shape_el(&mut s, &shape, "lash");
            }
            s.push_str("</g>\n");
        }
        s.push_str("    </g>\n");
        match &f.mouth {
            Some(m) => {
                s.push_str("    ");
                shape_el(&mut s, m, "#mouth");
                s.push('\n');
            }
            None => s.push_str("    <path id=\"mouth\" d=\"\" visibility=\"hidden\"/>\n"),
        }
        s.push_str("  </g>\n</svg>\n");
        s
    }
}

/// Writes a `<path>` for `shape`. `name` = `""` (none), `"#id"` (id) or a class name.
fn shape_el(s: &mut String, shape: &Shape, name: &str) {
    let attr = match name {
        "" => String::new(),
        n if n.starts_with('#') => format!(r##" id="{}""##, &n[1..]),
        n => format!(r##" class="{n}""##),
    };
    let d = to_svg_d(&shape.cmds);
    let col = shape.color.to_hex();
    let _ = match shape.stroke {
        None => write!(
            s,
            r##"<path{attr} d="{d}" fill="{col}" fill-opacity="{:.3}"/>"##,
            shape.alpha
        ),
        Some(w) => write!(
            s,
            r##"<path{attr} d="{d}" fill="none" stroke="{col}" stroke-opacity="{:.3}" stroke-width="{w:.2}" stroke-linecap="round" stroke-linejoin="round"/>"##,
            shape.alpha
        ),
    };
}
