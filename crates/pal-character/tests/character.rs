use pal_character::{CANVAS, CharState, Character, FEET, Form, Inputs, Palette, pixmap_size};
use tiny_skia::Pixmap;

fn run(ch: &mut Character, seconds: f32) {
    let steps = (seconds * 60.0) as usize;
    for _ in 0..steps {
        ch.step(1.0 / 60.0);
    }
}

fn scripted(seed: u64) -> Character {
    let mut ch = Character::new(Palette::Coral, seed);
    for st in CharState::ALL {
        ch.set_state(st);
        ch.set_inputs(Inputs {
            mic_level: 0.5,
            speech_level: 0.7,
            look_at: Some((10.0, 20.0)),
            velocity: (300.0, 800.0),
        });
        run(&mut ch, 1.7);
    }
    ch
}

#[test]
fn deterministic_for_same_seed() {
    let a = scripted(42);
    let b = scripted(42);
    assert_eq!(a.to_svg(), b.to_svg());
    assert_eq!(a.hit_region(), b.hit_region());
    let c = scripted(43);
    assert_ne!(a.to_svg(), c.to_svg());
}

#[test]
fn hit_region_inside_canvas_and_near_feet() {
    for st in CharState::ALL {
        let mut ch = Character::new(Palette::Alamo, 1);
        ch.set_inputs(Inputs {
            velocity: (900.0, 900.0),
            ..Inputs::default()
        });
        ch.set_state(st);
        for _ in 0..8 {
            run(&mut ch, 0.25);
            let rects = ch.hit_region();
            assert!(!rects.is_empty(), "{st}");
            for r in &rects {
                assert!(r.left() >= 0.0 && r.top() >= 0.0, "{st}: {r:?}");
                assert!(r.right() <= CANVAS && r.bottom() <= CANVAS, "{st}: {r:?}");
                assert!(r.width() > 0.0 && r.height() > 0.0, "{st}: {r:?}");
            }
            // The body covers the point just above the feet when on the ground.
            if matches!(
                st,
                CharState::Idle | CharState::Perched | CharState::Sleeping
            ) {
                let (x, y) = (FEET.0, FEET.1 - 10.0);
                assert!(
                    rects.iter().any(|r| r.left() <= x
                        && x <= r.right()
                        && r.top() <= y
                        && y <= r.bottom()),
                    "{st}: feet not covered"
                );
            }
        }
    }
}

#[test]
fn svg_has_required_structure() {
    for mouth in [false, true] {
        let mut ch = Character::new(Palette::Menta, 3);
        ch.set_mouth(mouth);
        ch.set_state(CharState::Speaking);
        ch.set_inputs(Inputs {
            speech_level: 0.8,
            ..Inputs::default()
        });
        run(&mut ch, 0.5);
        let svg = ch.to_svg();
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.trim_end().ends_with("</svg>"));
        for id in [
            "shadow",
            "pal",
            "aura",
            "body",
            "shade",
            "highlight",
            "eyes",
            "eye-l",
            "eye-r",
            "mouth",
        ] {
            assert!(svg.contains(&format!("id=\"{id}\"")), "missing #{id}");
        }
        for class in ["sclera", "pupil", "lid"] {
            assert!(
                svg.contains(&format!("class=\"{class}\"")),
                "missing .{class}"
            );
        }
        assert!(svg.contains("#3ddc97"), "base colour of menta");
        assert_eq!(
            svg.contains("id=\"mouth\" d=\"\" visibility=\"hidden\""),
            !mouth
        );
    }
}

#[test]
fn render_all_states_at_common_scales() {
    for scale in [1.0_f32, 1.25, 2.0] {
        let size = pixmap_size(scale);
        for st in CharState::ALL {
            let mut ch = Character::new(Palette::Grafito, 9);
            ch.set_mouth(true);
            ch.set_state(st);
            run(&mut ch, 0.6);
            let Some(mut pm) = Pixmap::new(size, size) else {
                panic!("pixmap {size}");
            };
            ch.render(&mut pm.as_mut(), scale);
            // Something opaque at the body centre, nothing in the top-left corner.
            let cx = (FEET.0 * scale) as u32;
            let cy = ((FEET.1 - 40.0) * scale) as u32;
            let px = pm.pixel(cx, cy).map(|p| p.alpha()).unwrap_or(0);
            assert_eq!(px, 255, "{st} at {scale}");
            assert_eq!(pm.pixel(0, 0).map(|p| p.alpha()), Some(0));
        }
    }
    // Degenerate scales do not panic.
    let ch = Character::new(Palette::Alamo, 0);
    let Some(mut pm) = Pixmap::new(8, 8) else {
        panic!("pixmap")
    };
    ch.render(&mut pm.as_mut(), 0.0);
    ch.render(&mut pm.as_mut(), f32::NAN);
    ch.render(&mut pm.as_mut(), 0.01);
}

#[test]
fn animation_flags() {
    let mut ch = Character::new(Palette::Alamo, 5);
    run(&mut ch, 1.0);
    assert!(ch.is_animating(), "idle breathing animates");
    ch.set_state(CharState::Offline);
    run(&mut ch, 8.0);
    assert!(!ch.is_animating(), "offline settles");
    ch.set_state(CharState::Idle);
    assert!(ch.is_animating());
}

#[test]
fn state_names_round_trip() {
    for st in CharState::ALL {
        assert_eq!(st.name().parse::<CharState>(), Ok(st));
    }
    assert_eq!("loading".parse::<CharState>(), Ok(CharState::Sleeping));
    assert!("dancing".parse::<CharState>().is_err());
}

/// Render cost at scale 1.25. Run with
/// `cargo test -p pal-character --release -- --ignored --nocapture render_perf`.
#[test]
#[ignore]
fn render_perf() {
    let scale = 1.25;
    let size = pixmap_size(scale);
    let Some(mut pm) = Pixmap::new(size, size) else {
        panic!("pixmap")
    };
    for st in [CharState::Idle, CharState::Listening, CharState::Thinking] {
        let mut ch = Character::new(Palette::Alamo, 1);
        ch.set_state(st);
        ch.set_inputs(Inputs {
            mic_level: 0.6,
            ..Inputs::default()
        });
        let n = 2000;
        let start = std::time::Instant::now();
        for _ in 0..n {
            ch.step(1.0 / 60.0);
            pm.fill(tiny_skia::Color::TRANSPARENT);
            ch.render(&mut pm.as_mut(), scale);
        }
        let per = start.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("{st}: {per:.1} us/frame (step + clear + render, {size}x{size})");
    }
}

#[test]
fn every_form_draws_and_stays_inside_the_canvas() {
    for form in Form::ALL {
        for st in CharState::ALL {
            let mut ch = Character::new(Palette::Lila, 3);
            ch.set_form(form);
            ch.set_state(st);
            ch.set_inputs(Inputs {
                mic_level: 0.8,
                speech_level: 0.8,
                velocity: (600.0, -200.0),
                ..Inputs::default()
            });
            for _ in 0..90 {
                ch.step(1.0 / 60.0);
            }
            let region = ch.hit_region();
            assert!(!region.is_empty(), "{form} {st}");
            for r in &region {
                assert!(r.left() >= 0.0 && r.top() >= 0.0, "{form} {st}: {r:?}");
                assert!(
                    r.right() <= CANVAS && r.bottom() <= CANVAS,
                    "{form} {st}: {r:?}"
                );
            }
            let size = pixmap_size(1.0);
            let Some(mut pm) = tiny_skia::Pixmap::new(size, size) else {
                panic!("pixmap");
            };
            ch.render(&mut pm.as_mut(), 1.0);
            let drawn = pm.pixels().iter().filter(|p| p.alpha() > 60).count();
            assert!(drawn > 400, "{form} {st}: {drawn} visible pixels");
        }
    }
}
