//! Character states and per-frame inputs.

use std::fmt;
use std::str::FromStr;

/// Behavioural state (proposal §4.2). Transitions are smoothed by springs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CharState {
    /// Resting on the ground: breathing, blinking, glancing, occasional hop.
    #[default]
    Idle,
    /// Sitting on a window's top edge: flattened bottom, sways with window motion.
    Perched,
    /// Held by the pointer: stretch along `Inputs::velocity`, wide eyes.
    Dragging,
    /// Falling: stretch along velocity; landing squash when the state changes away.
    Falling,
    /// Listening: grows 6 %, big centred eyes, aura rings pulse with `mic_level`.
    Listening,
    /// Thinking: slow tilt, eyes up and to the side, three orbiting dots.
    Thinking,
    /// Speaking: squash from `speech_level`, half-smile eyes, mouth if enabled.
    Speaking,
    /// Sleeping / loading: slow breathing, eyes closed, floating "z".
    Sleeping,
    /// Offline / error: desaturated, droopy, half-closed eyes, small grey cloud. Static.
    Offline,
    /// Surprised (perched window closed): jump with wide eyes.
    Surprised,
}

impl CharState {
    /// Every state.
    pub const ALL: [CharState; 10] = [
        CharState::Idle,
        CharState::Perched,
        CharState::Dragging,
        CharState::Falling,
        CharState::Listening,
        CharState::Thinking,
        CharState::Speaking,
        CharState::Sleeping,
        CharState::Offline,
        CharState::Surprised,
    ];

    /// Lower-case name (used by `pal state <name>`).
    pub fn name(self) -> &'static str {
        match self {
            CharState::Idle => "idle",
            CharState::Perched => "perched",
            CharState::Dragging => "dragging",
            CharState::Falling => "falling",
            CharState::Listening => "listening",
            CharState::Thinking => "thinking",
            CharState::Speaking => "speaking",
            CharState::Sleeping => "sleeping",
            CharState::Offline => "offline",
            CharState::Surprised => "surprised",
        }
    }

    /// True for the "in the air" states that end with a landing squash.
    pub fn is_airborne(self) -> bool {
        matches!(self, CharState::Dragging | CharState::Falling)
    }
}

impl fmt::Display for CharState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Error for an unknown state name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownState(pub String);

impl fmt::Display for UnknownState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown character state {:?}", self.0)
    }
}

impl std::error::Error for UnknownState {}

impl FromStr for CharState {
    type Err = UnknownState;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let key = s.trim().to_lowercase();
        let key = match key.as_str() {
            "loading" => "sleeping",
            "error" => "offline",
            other => other,
        };
        CharState::ALL
            .into_iter()
            .find(|st| st.name() == key)
            .ok_or_else(|| UnknownState(s.to_string()))
    }
}

/// Continuous inputs, set by the daemon each frame (or whenever they change).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Inputs {
    /// Microphone level, 0..1 (drives the listening rings).
    pub mic_level: f32,
    /// TTS amplitude envelope, 0..1 (drives speaking squash and mouth).
    pub speech_level: f32,
    /// Point to look at, in canvas logical coordinates (e.g. the cursor).
    pub look_at: Option<(f32, f32)>,
    /// Velocity in logical px/s (drag, fall, or perched window motion).
    pub velocity: (f32, f32),
}
