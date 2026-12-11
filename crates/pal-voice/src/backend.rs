//! Audio device abstraction, so the voice engine runs without devices in tests.
//!
//! [`CpalBackend`] uses pando-assistant's `audio` crate (cpal; 20 ms device buffers; capture
//! resampled to 16 kHz mono and delivered in 20 ms frames; playback resampled from the voice
//! rate to the device rate). [`FakeAudio`] is a deterministic stand-in: the test pushes
//! microphone frames and playback "plays" in real time without a device.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Receives 16 kHz mono f32 frames (20 ms each with the real backend). Must be quick.
pub type FrameSink = Box<dyn FnMut(&[f32]) + Send + 'static>;
/// Receives device problems (human readable, English).
pub type ErrorSink = Box<dyn FnMut(String) + Send + 'static>;

/// Microphone and speaker as the engine needs them.
pub trait AudioBackend: Send + 'static {
    /// Open the microphone; frames go to `on_frame` until [`AudioBackend::stop_capture`].
    fn start_capture(&mut self, on_frame: FrameSink, on_error: ErrorSink) -> Result<(), String>;
    /// Close the microphone.
    fn stop_capture(&mut self);
    /// Queue mono PCM recorded at `rate` Hz for playback.
    fn play(&mut self, samples: Vec<f32>, rate: u32);
    /// Drop everything queued and go silent now.
    fn stop_playback(&mut self);
    /// True while queued audio has not been played yet.
    fn is_playing(&self) -> bool;
    /// Raw RMS of what is being played right now (0 when silent).
    fn output_rms(&self) -> f32;
}

/// Real devices through the `audio` crate (cpal; PipeWire/PulseAudio/ALSA).
#[derive(Default)]
pub struct CpalBackend {
    /// Device id or name; `None` = system default.
    pub input_device: Option<String>,
    /// Device id or name; `None` = system default.
    pub output_device: Option<String>,
    /// Host name (`PipeWire`, `PulseAudio`, `Alsa`); `None` = platform default.
    pub host: Option<String>,
    capture: Option<audio::Capture>,
    playback: Option<audio::Playback>,
}

impl fmt::Debug for CpalBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpalBackend")
            .field("input_device", &self.input_device)
            .field("output_device", &self.output_device)
            .field("host", &self.host)
            .field("capturing", &self.capture.is_some())
            .finish()
    }
}

impl CpalBackend {
    /// Backend on the default devices.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn playback(&mut self) -> &audio::Playback {
        let (device, host) = (self.output_device.clone(), self.host.clone());
        self.playback.get_or_insert_with(|| {
            audio::Playback::start(
                audio::PlaybackConfig {
                    device,
                    host,
                    ..audio::PlaybackConfig::default()
                },
                |ev| tracing::debug!("playback: {ev:?}"),
            )
        })
    }
}

impl AudioBackend for CpalBackend {
    fn start_capture(
        &mut self,
        on_frame: FrameSink,
        mut on_error: ErrorSink,
    ) -> Result<(), String> {
        self.capture = None;
        let cfg = audio::CaptureConfig {
            device: self.input_device.clone(),
            host: self.host.clone(),
            // The engine streams from the moment the mic opens; no pre-roll is used.
            preroll_secs: 0.1,
            ..audio::CaptureConfig::default()
        };
        let mut on_frame = on_frame;
        self.capture = Some(audio::Capture::start(
            cfg,
            move |f| on_frame(f),
            move |ev| match ev {
                audio::CaptureEvent::Error(e) => on_error(e),
                other => tracing::debug!("capture: {other:?}"),
            },
        ));
        Ok(())
    }

    fn stop_capture(&mut self) {
        self.capture = None;
    }

    fn play(&mut self, samples: Vec<f32>, rate: u32) {
        self.playback().play(samples, rate);
    }

    fn stop_playback(&mut self) {
        if let Some(p) = &self.playback {
            p.stop();
        }
    }

    fn is_playing(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(audio::Playback::is_playing)
    }

    fn output_rms(&self) -> f32 {
        self.playback
            .as_ref()
            .map_or(0.0, audio::Playback::output_rms)
    }
}

#[derive(Default)]
struct FakeState {
    sink: Option<FrameSink>,
    capture_opens: usize,
    /// Chunks queued for "playback": (rms, duration).
    queue: VecDeque<(f32, Duration)>,
    /// When the head of `queue` started playing.
    head_started: Option<Instant>,
    played: Vec<f32>,
    stops: usize,
}

impl FakeState {
    /// Retire chunks whose time is over; returns the rms of the chunk playing now.
    fn advance(&mut self) -> Option<f32> {
        let now = Instant::now();
        while let Some(&(rms, d)) = self.queue.front() {
            let start = *self.head_started.get_or_insert(now);
            if now.duration_since(start) < d {
                return Some(rms);
            }
            self.queue.pop_front();
            self.head_started = Some(start + d);
        }
        self.head_started = None;
        None
    }
}

/// Device-free backend for tests. Clone it to keep a controller handle after handing one
/// copy to the engine.
#[derive(Clone, Default)]
pub struct FakeAudio {
    state: Arc<Mutex<FakeState>>,
}

impl fmt::Debug for FakeAudio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FakeAudio")
    }
}

impl FakeAudio {
    /// A silent backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliver a microphone frame (16 kHz mono) as if captured; ignored while the mic is closed.
    /// Returns true when it was delivered.
    pub fn push_frame(&self, frame: &[f32]) -> bool {
        // Take the sink out so the callback runs without the lock held.
        let sink = self.state.lock().ok().and_then(|mut g| g.sink.take());
        let Some(mut sink) = sink else { return false };
        sink(frame);
        if let Ok(mut g) = self.state.lock()
            && g.sink.is_none()
        {
            g.sink = Some(sink);
        }
        true
    }

    /// True while the microphone is open.
    #[must_use]
    pub fn is_capturing(&self) -> bool {
        self.state.lock().is_ok_and(|g| g.sink.is_some())
    }

    /// How many times the microphone was opened.
    #[must_use]
    pub fn capture_opens(&self) -> usize {
        self.state.lock().map_or(0, |g| g.capture_opens)
    }

    /// Every sample handed to playback so far (rate as given).
    #[must_use]
    pub fn played_samples(&self) -> usize {
        self.state.lock().map_or(0, |g| g.played.len())
    }

    /// How many times playback was stopped (barge-in).
    #[must_use]
    pub fn playback_stops(&self) -> usize {
        self.state.lock().map_or(0, |g| g.stops)
    }
}

impl AudioBackend for FakeAudio {
    fn start_capture(&mut self, on_frame: FrameSink, _on_error: ErrorSink) -> Result<(), String> {
        let mut g = self.state.lock().map_err(|_| "poisoned".to_owned())?;
        g.sink = Some(on_frame);
        g.capture_opens += 1;
        Ok(())
    }

    fn stop_capture(&mut self) {
        if let Ok(mut g) = self.state.lock() {
            g.sink = None;
        }
    }

    fn play(&mut self, samples: Vec<f32>, rate: u32) {
        if let Ok(mut g) = self.state.lock() {
            if g.advance().is_none() {
                g.head_started = Some(Instant::now());
            }
            let d = Duration::from_secs_f64(samples.len() as f64 / f64::from(rate.max(1)));
            g.queue.push_back((audio::rms(&samples), d));
            g.played.extend_from_slice(&samples);
        }
    }

    fn stop_playback(&mut self) {
        if let Ok(mut g) = self.state.lock() {
            g.queue.clear();
            g.head_started = None;
            g.stops += 1;
        }
    }

    fn is_playing(&self) -> bool {
        self.state.lock().is_ok_and(|mut g| g.advance().is_some())
    }

    fn output_rms(&self) -> f32 {
        self.state
            .lock()
            .ok()
            .and_then(|mut g| g.advance())
            .unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_playback_runs_in_real_time_and_stops() {
        let mut a = FakeAudio::new();
        a.play(vec![0.5; 1600], 16_000); // 100 ms
        assert!(a.is_playing());
        assert!(a.output_rms() > 0.4);
        a.stop_playback();
        assert!(!a.is_playing());
        assert_eq!(a.output_rms(), 0.0);
        a.play(vec![0.5; 160], 16_000); // 10 ms
        std::thread::sleep(Duration::from_millis(30));
        assert!(!a.is_playing());
    }

    #[test]
    fn fake_capture_delivers_only_while_open() {
        let mut a = FakeAudio::new();
        assert!(!a.push_frame(&[0.0; 320]));
        let got = Arc::new(Mutex::new(0usize));
        let g2 = got.clone();
        a.start_capture(
            Box::new(move |f| {
                if let Ok(mut n) = g2.lock() {
                    *n += f.len();
                }
            }),
            Box::new(|_| {}),
        )
        .ok();
        assert!(a.push_frame(&[0.0; 320]));
        a.stop_capture();
        assert!(!a.push_frame(&[0.0; 320]));
        assert_eq!(*got.lock().map(|g| *g).as_ref().unwrap_or(&0), 320);
    }
}
