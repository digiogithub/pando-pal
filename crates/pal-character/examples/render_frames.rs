//! Renders every state at a few points in time to PNG + SVG, for eyeballing without Wayland.
//!
//! Usage: `cargo run -p pal-character --example render_frames -- <out-dir> [scale] [palette]`

use std::path::PathBuf;
use std::process::ExitCode;

use pal_character::{CharState, Character, Inputs, Palette, pixmap_size};
use tiny_skia::Pixmap;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(out) = args.next().map(PathBuf::from) else {
        eprintln!("usage: render_frames <out-dir> [scale] [palette]");
        return ExitCode::FAILURE;
    };
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(2.0);
    let palettes: Vec<Palette> = match args.next() {
        Some(p) => match p.parse() {
            Ok(p) => vec![p],
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        },
        None => Palette::ALL.to_vec(),
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("cannot create {}: {e}", out.display());
        return ExitCode::FAILURE;
    }

    let size = pixmap_size(scale);
    let times = [0.4_f32, 1.3, 2.6];
    for palette in palettes {
        for state in CharState::ALL {
            let mut ch = Character::new(palette, 7);
            ch.set_mouth(state == CharState::Speaking);
            // Settle in idle first, then enter the state.
            for _ in 0..60 {
                ch.step(1.0 / 60.0);
            }
            ch.set_state(state);
            let mut t = 0.0;
            for (i, &target) in times.iter().enumerate() {
                while t < target {
                    let dt = 1.0 / 60.0;
                    t += dt;
                    ch.set_inputs(inputs_for(state, t));
                    ch.step(dt);
                }
                let Some(mut pm) = Pixmap::new(size, size) else {
                    eprintln!("cannot allocate {size}x{size} pixmap");
                    return ExitCode::FAILURE;
                };
                ch.render(&mut pm.as_mut(), scale);
                let stem = format!("{}-{}-{i}", palette.name(), state.name());
                let png = out.join(format!("{stem}.png"));
                if let Err(e) = pm.save_png(&png) {
                    eprintln!("{}: {e}", png.display());
                    return ExitCode::FAILURE;
                }
                if let Err(e) = std::fs::write(out.join(format!("{stem}.svg")), ch.to_svg()) {
                    eprintln!("{stem}.svg: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    println!("wrote frames to {}", out.display());
    ExitCode::SUCCESS
}

/// Plausible synthetic inputs per state.
fn inputs_for(state: CharState, t: f32) -> Inputs {
    let wave = (t * 9.0).sin().abs() * (t * 2.3).sin().abs();
    match state {
        CharState::Listening => Inputs {
            mic_level: wave,
            ..Inputs::default()
        },
        CharState::Speaking => Inputs {
            speech_level: wave,
            ..Inputs::default()
        },
        CharState::Dragging => Inputs {
            velocity: (700.0, -150.0),
            ..Inputs::default()
        },
        CharState::Falling => Inputs {
            velocity: (0.0, 900.0),
            ..Inputs::default()
        },
        CharState::Idle => Inputs {
            look_at: Some((180.0, 60.0)),
            ..Inputs::default()
        },
        _ => Inputs::default(),
    }
}
