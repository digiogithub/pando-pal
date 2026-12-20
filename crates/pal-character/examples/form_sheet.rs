//! Contact sheet of every form (rows) in the main states (columns), one PNG, for
//! eyeballing the forms without Wayland.
//!
//! Usage: `cargo run -p pal-character --example form_sheet -- <out.png> [palette] [time]`

use std::process::ExitCode;

use pal_character::{CharState, Character, Form, Inputs, Palette, pixmap_size};
use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};

const STATES: [CharState; 6] = [
    CharState::Idle,
    CharState::Listening,
    CharState::Thinking,
    CharState::Speaking,
    CharState::Sleeping,
    CharState::Dragging,
];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(out) = args.next() else {
        eprintln!("usage: form_sheet <out.png> [palette] [time]");
        return ExitCode::FAILURE;
    };
    let palette: Palette = match args.next().map(|p| p.parse()) {
        None => Palette::Alamo,
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let time: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.3);
    let scale = 1.0;
    let cell = pixmap_size(scale);
    let (w, h) = (cell * STATES.len() as u32, cell * Form::ALL.len() as u32);
    let Some(mut sheet) = Pixmap::new(w, h) else {
        eprintln!("cannot allocate {w}x{h}");
        return ExitCode::FAILURE;
    };
    sheet.fill(Color::from_rgba8(0xF4, 0xF1, 0xE8, 0xFF));
    for (row, form) in Form::ALL.into_iter().enumerate() {
        for (col, state) in STATES.into_iter().enumerate() {
            let mut ch = Character::new(palette, 7);
            ch.set_form(form);
            for _ in 0..60 {
                ch.step(1.0 / 60.0);
            }
            ch.set_state(state);
            let mut t = 0.0;
            while t < time {
                let dt = 1.0 / 60.0;
                t += dt;
                ch.set_inputs(inputs_for(state, t));
                ch.step(dt);
            }
            let Some(mut pm) = Pixmap::new(cell, cell) else {
                return ExitCode::FAILURE;
            };
            ch.render(&mut pm.as_mut(), scale);
            sheet.draw_pixmap(
                (col as u32 * cell) as i32,
                (row as u32 * cell) as i32,
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }
    if let Err(e) = sheet.save_png(&out) {
        eprintln!("{out}: {e}");
        return ExitCode::FAILURE;
    }
    println!("wrote {out}");
    ExitCode::SUCCESS
}

fn inputs_for(state: CharState, t: f32) -> Inputs {
    let wave = (t * 9.0).sin().abs() * (t * 2.3).sin().abs();
    match state {
        CharState::Listening => Inputs {
            mic_level: 0.4 + 0.6 * wave,
            ..Inputs::default()
        },
        CharState::Speaking => Inputs {
            speech_level: 0.5 + 0.5 * wave,
            ..Inputs::default()
        },
        CharState::Dragging => Inputs {
            velocity: (900.0, -300.0),
            ..Inputs::default()
        },
        _ => Inputs::default(),
    }
}
