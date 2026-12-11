//! Exports the application icon: the idle character (default palette) cropped to a square
//! around its body, as PNG at the usual hicolor sizes plus a scalable SVG.
//!
//! Usage: `cargo run -p pal-character --example export_icon -- <out-dir> [palette]`
//!
//! Writes `pando-pal-<size>.png` for 32, 64, 128, 256 and 512 px and `pando-pal.svg`.
//! The committed copies live in `assets/icons/` (regenerate them when the character changes).

use std::path::PathBuf;
use std::process::ExitCode;

use pal_character::{CANVAS, CharState, Character, Palette, pixmap_size};
use tiny_skia::{IntRect, Pixmap};

const SIZES: [u32; 5] = [32, 64, 128, 256, 512];
/// Margin around the body (and its contact shadow) inside the icon, in logical pixels.
const PAD: f32 = 10.0;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(out) = args.next().map(PathBuf::from) else {
        eprintln!("usage: export_icon <out-dir> [palette]");
        return ExitCode::FAILURE;
    };
    let palette = match args.next().map(|p| p.parse::<Palette>()) {
        None => Palette::default(),
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("cannot create {}: {e}", out.display());
        return ExitCode::FAILURE;
    }

    // Deterministic pose: settle in idle (fixed seed, no blink at this instant).
    let mut ch = Character::new(palette, 7);
    ch.set_state(CharState::Idle);
    for _ in 0..90 {
        ch.step(1.0 / 60.0);
    }

    // Square crop (logical canvas coordinates) around the body bands.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for r in ch.hit_region() {
        x0 = x0.min(r.left());
        y0 = y0.min(r.top());
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    let side = ((x1 - x0).max(y1 - y0) + 2.0 * PAD).min(CANVAS);
    let cx = (x0 + x1) / 2.0;
    let cy = (y0 + y1) / 2.0;
    let left = (cx - side / 2.0).clamp(0.0, CANVAS - side);
    let top = (cy - side / 2.0).clamp(0.0, CANVAS - side);

    for size in SIZES {
        let scale = size as f32 / side;
        let full = pixmap_size(scale);
        let Some(mut pm) = Pixmap::new(full, full) else {
            eprintln!("cannot allocate {full}x{full} pixmap");
            return ExitCode::FAILURE;
        };
        ch.render(&mut pm.as_mut(), scale);
        let (px, py) = ((left * scale).round() as i32, (top * scale).round() as i32);
        let Some(rect) = IntRect::from_xywh(px, py, size, size) else {
            eprintln!("bad crop for {size}px");
            return ExitCode::FAILURE;
        };
        let Some(icon) = pm.clone_rect(rect) else {
            eprintln!("crop outside the canvas for {size}px");
            return ExitCode::FAILURE;
        };
        let path = out.join(format!("pando-pal-{size}.png"));
        if let Err(e) = icon.save_png(&path) {
            eprintln!("{}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }

    // Same frame as SVG, with the viewBox narrowed to the crop.
    let full_box = format!(r#"viewBox="0 0 {CANVAS} {CANVAS}" width="{CANVAS}" height="{CANVAS}""#);
    let crop_box =
        format!(r#"viewBox="{left:.2} {top:.2} {side:.2} {side:.2}" width="512" height="512""#);
    let svg = ch.to_svg();
    if !svg.contains(&full_box) {
        eprintln!("unexpected SVG header; update export_icon");
        return ExitCode::FAILURE;
    }
    let svg = svg.replacen(&full_box, &crop_box, 1);
    let path = out.join("pando-pal.svg");
    if let Err(e) = std::fs::write(&path, svg) {
        eprintln!("{}: {e}", path.display());
        return ExitCode::FAILURE;
    }
    println!("wrote {} icons to {}", palette.name(), out.display());
    ExitCode::SUCCESS
}
