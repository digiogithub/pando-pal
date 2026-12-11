//! Overlay demo: a pulsing circle you can click and drag.
//!
//! ```sh
//! cargo run -p pal-overlay --example demo -- --seconds 10
//! RUST_LOG=pal_overlay=debug cargo run -p pal-overlay --example demo
//! ```
//!
//! On `Outputs` it puts the feet at the centre of the first output and shows the surface.
//! On `Drop` it moves the feet to the drop point. `--cycle` also exercises Hide/Show and an
//! unknown output name.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use pal_overlay::tiny_skia::{Color, FillRule, Paint, PathBuilder, PixmapMut, Rect, Transform};
use pal_overlay::{OverlayCommand, OverlayConfig, OverlayEvent, Scene};

const CX: f32 = 96.0;
const CY: f32 = 112.0;
const R: f32 = 56.0;

#[derive(Debug, Default)]
struct Pulse {
    t: f32,
    steps: u64,
    /// Frames rendered, shared with `main` for the exit summary.
    rendered: Arc<AtomicU64>,
}

impl Pulse {
    fn radius(&self) -> f32 {
        R * (1.0 + 0.08 * (self.t * std::f32::consts::TAU / 1.5).sin())
    }
}

impl Scene for Pulse {
    fn step(&mut self, dt: f32) -> bool {
        self.t += dt;
        self.steps += 1;
        true
    }

    fn render(&self, pixmap: &mut PixmapMut, scale: f32) {
        self.rendered.fetch_add(1, Ordering::Relaxed);
        let r = self.radius();
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(Color::from_rgba8(90, 190, 140, 220));
        if let Some(path) = PathBuilder::from_circle(CX, CY, r) {
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::from_scale(scale, scale),
                None,
            );
        }
    }

    fn hit_region(&self) -> Vec<Rect> {
        let r = self.radius();
        Rect::from_ltrb(CX - r, CY - r, CX + r, CY + r)
            .into_iter()
            .collect()
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut seconds: Option<u64> = None;
    let mut cycle = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--seconds" => seconds = args.next().and_then(|v| v.parse().ok()),
            "--cycle" => cycle = true,
            "-h" | "--help" => {
                println!("usage: demo [--seconds N] [--cycle]");
                println!("  --cycle  Hide at 1 s, Show at 1.5 s, move to an unknown output at 2 s");
                return;
            }
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }

    let rendered = Arc::new(AtomicU64::new(0));
    let pulse = Pulse {
        rendered: rendered.clone(),
        ..Pulse::default()
    };
    let started = Instant::now();
    let (overlay, events) = match pal_overlay::spawn(OverlayConfig::default(), Box::new(pulse)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("overlay: {e}");
            std::process::exit(1);
        }
    };

    if cycle {
        let h = overlay.clone();
        std::thread::spawn(move || {
            let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
            pause(1000);
            h.send(OverlayCommand::Hide);
            pause(500);
            h.send(OverlayCommand::Show);
            pause(500);
            h.send(OverlayCommand::MoveFeetTo {
                output: "NOPE-1".into(),
                x: 800.0,
                y: 600.0,
            });
            h.send(OverlayCommand::Redraw);
        });
    }

    let deadline = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    let mut shown = false;
    loop {
        let wait = deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(3600));
        match events.recv_timeout(wait) {
            Ok(ev) => {
                println!("event: {ev:?}");
                match ev {
                    OverlayEvent::Outputs(list) if !shown => {
                        let (output, x, y) = list
                            .first()
                            .map(|o| (o.name.clone(), o.width as f32 / 2.0, o.height as f32 / 2.0))
                            .unwrap_or_else(|| (String::new(), 300.0, 400.0));
                        overlay.send(OverlayCommand::MoveFeetTo { output, x, y });
                        overlay.send(OverlayCommand::Show);
                        shown = true;
                    }
                    OverlayEvent::Drop { output, x, y } => {
                        overlay.send(OverlayCommand::MoveFeetTo { output, x, y });
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                println!("overlay thread ended");
                return;
            }
        }
    }

    // Exercise WithScene, then quit and wait for the thread to finish.
    overlay.send(OverlayCommand::WithScene(Box::new(|s: &mut dyn Scene| {
        tracing::info!("WithScene ran; hit region {:?}", s.hit_region());
    })));
    overlay.send(OverlayCommand::Quit);
    while events.recv().is_ok() {}
    let n = rendered.load(Ordering::Relaxed);
    let secs = started.elapsed().as_secs_f64();
    println!(
        "demo: clean exit; {n} frames rendered in {secs:.1} s ({:.1} fps)",
        n as f64 / secs
    );
}
