//! Prints tracker events for N seconds (default 5) and a final summary.
//!
//! ```sh
//! WAYLAND_DISPLAY=wayland-1 XDG_RUNTIME_DIR=/run/user/$(id -u) \
//!     cargo run -p pal-tracker --example dump -- 10 [--titles]
//! ```
//!
//! Titles are redacted unless `--titles` is given.

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use pal_tracker::TrackerEvent;
use pal_tracker::perch::Perch;

fn main() {
    let mut seconds = 5u64;
    let mut titles = false;
    for a in std::env::args().skip(1) {
        if a == "--titles" {
            titles = true;
        } else if let Ok(n) = a.parse() {
            seconds = n;
        }
    }
    let redact = |t: &str| {
        if titles {
            format!("{t:?}")
        } else {
            format!("<{} chars>", t.chars().count())
        }
    };

    let rx = match pal_tracker::spawn() {
        Ok(rx) => rx,
        Err(e) => {
            eprintln!("cannot start tracker thread: {e}");
            std::process::exit(1);
        }
    };
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut perch = Perch::new();
    let (mut upserts, mut closed) = (0usize, 0usize);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = match rx.recv_timeout(left) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                println!("tracker thread exited");
                break;
            }
        };
        let ms = start.elapsed().as_millis();
        match &ev {
            TrackerEvent::Upsert(t) => {
                upserts += 1;
                let mut flags = Vec::new();
                for (on, name) in [
                    (t.activated, "activated"),
                    (t.minimized, "minimized"),
                    (t.maximized, "maximized"),
                    (t.fullscreen, "fullscreen"),
                    (t.sticky, "sticky"),
                ] {
                    if on {
                        flags.push(name);
                    }
                }
                println!(
                    "[{ms:>6}] upsert id={} app_id={} title={} output={:?} rect={:?} \
                     state={flags:?} on_active_ws={} seq={}",
                    t.id,
                    t.app_id,
                    redact(&t.title),
                    t.output,
                    t.rect,
                    t.on_active_workspace,
                    t.activation_seq
                );
            }
            TrackerEvent::Closed(id) => {
                closed += 1;
                println!("[{ms:>6}] closed id={id}");
            }
            TrackerEvent::Unavailable(r) => println!("[{ms:>6}] UNAVAILABLE: {r}"),
        }
        for pe in perch.on_event(ev) {
            println!("[{ms:>6}]   perch: {pe:?}");
        }
    }

    println!("\n=== after {} ms ===", start.elapsed().as_millis());
    println!(
        "upserts={upserts} closed={closed} windows={}",
        perch.windows().count()
    );
    let with_geometry = perch.windows().filter(|t| t.rect.is_some()).count();
    println!("windows with geometry: {with_geometry}");
    match perch.active_window() {
        Some(a) => println!(
            "active window: id={} app_id={} title={}",
            a.id,
            a.app_id,
            redact(&a.title)
        ),
        None => println!("active window: none"),
    }
}
