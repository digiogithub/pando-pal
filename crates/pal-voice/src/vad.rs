//! End-of-speech detection on our side.
//!
//! `pando-stt` only reports VAD (`SpeechStart` / `SpeechEnd`) in hands-free mode; the
//! push-to-talk stream (`StreamChunk` / `StreamStop`) has no VAD signal. So the engine runs a
//! small adaptive energy VAD (pando-assistant's `app/src/voice/vad.rs`, lower absolute floor)
//! on the 20 ms capture frames and reports the end of an utterance after a run of silence.

use std::time::Duration;

/// Speech needs this much energy over the learned floor.
const RATIO: f32 = 3.0;
/// Never below this absolute RMS (about -54 dBFS; a quiet USB mic hears speech at 0.002-0.007).
const MIN_RMS: f32 = 0.002;
/// Speech must last this long before silence can end it (ignores clicks).
const MIN_SPEECH: Duration = Duration::from_millis(120);

/// Adaptive energy VAD with an end-of-utterance timer.
#[derive(Debug, Clone)]
pub struct Endpointer {
    floor: f32,
    silence_after_speech: Duration,
    speech: Duration,
    silence: Duration,
    fired: bool,
}

impl Endpointer {
    /// Fires after `silence_after_speech` of silence that follows speech.
    #[must_use]
    pub fn new(silence_after_speech: Duration) -> Self {
        Self {
            floor: 0.002,
            silence_after_speech,
            speech: Duration::ZERO,
            silence: Duration::ZERO,
            fired: false,
        }
    }

    /// Forget the utterance (keeps the learned noise floor).
    pub fn reset(&mut self) {
        self.speech = Duration::ZERO;
        self.silence = Duration::ZERO;
        self.fired = false;
    }

    /// Same learned noise floor, new utterance, other silence length.
    #[must_use]
    pub fn rearmed(&self, silence_after_speech: Duration) -> Self {
        Self {
            floor: self.floor,
            ..Self::new(silence_after_speech)
        }
    }

    /// Speech (not just a click) was heard since the last [`reset`](Self::reset).
    #[must_use]
    pub fn heard(&self) -> bool {
        self.speech >= MIN_SPEECH
    }

    /// The utterance has ended; only a [`reset`](Self::reset) starts another one.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.fired
    }

    /// Classify one frame of 16 kHz audio; true exactly once per utterance, when it ended.
    pub fn frame(&mut self, frame: &[f32]) -> bool {
        if frame.is_empty() {
            return false;
        }
        let dur = Duration::from_secs_f64(frame.len() as f64 / 16_000.0);
        let rms = audio::rms(frame);
        let is_speech = rms > (self.floor * RATIO).max(MIN_RMS);
        if is_speech {
            // Sustained noise that looks like speech slowly becomes the new floor.
            self.floor += (rms - self.floor) * 0.002;
            self.speech += dur;
            self.silence = Duration::ZERO;
            return false;
        }
        let k = if rms > self.floor { 0.01 } else { 0.1 };
        self.floor += (rms - self.floor) * k;
        if self.speech < MIN_SPEECH || self.fired {
            return false;
        }
        self.silence += dur;
        if self.silence >= self.silence_after_speech {
            self.fired = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amp: f32) -> Vec<f32> {
        (0..320).map(|i| amp * (i as f32 * 0.3).sin()).collect()
    }

    #[test]
    fn fires_once_after_silence_following_speech() {
        let mut e = Endpointer::new(Duration::from_millis(600));
        for _ in 0..50 {
            assert!(!e.frame(&tone(0.0005)), "silence alone never fires");
        }
        for _ in 0..20 {
            assert!(!e.frame(&tone(0.2)));
        }
        let fired: Vec<bool> = (0..60).map(|_| e.frame(&tone(0.0005))).collect();
        let at = fired.iter().position(|f| *f);
        assert_eq!(at, Some(29), "30 frames of 20 ms = 600 ms");
        assert_eq!(fired.iter().filter(|f| **f).count(), 1);
    }

    #[test]
    fn a_short_click_is_not_speech() {
        let mut e = Endpointer::new(Duration::from_millis(600));
        e.frame(&tone(0.3));
        assert!(!(0..60).any(|_| e.frame(&tone(0.0005))));
    }

    #[test]
    fn talking_again_restarts_the_timer() {
        let mut e = Endpointer::new(Duration::from_millis(600));
        for _ in 0..20 {
            e.frame(&tone(0.2));
        }
        for _ in 0..20 {
            assert!(!e.frame(&tone(0.0005)));
        }
        e.frame(&tone(0.2));
        for _ in 0..29 {
            assert!(!e.frame(&tone(0.0005)));
        }
        assert!(e.frame(&tone(0.0005)));
    }
}
