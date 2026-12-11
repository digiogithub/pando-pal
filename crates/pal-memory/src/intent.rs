//! Local intents and their resolution.

use serde::{Deserialize, Serialize};

/// Something Pal can do locally without asking Pando.
///
/// Nothing here executes anything: the daemon (`pal`) acts on the value. `LaunchApp` only
/// carries a name; the caller resolves it with [`crate::find_desktop_entry`] and launches
/// the desktop entry (never through a shell, Q8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "args", rename_all = "snake_case")]
pub enum Intent {
    Show,
    Hide,
    Sleep,
    /// Palette name when known (`alamo|coral|menta|cielo|lila|grafito`), otherwise the
    /// normalised colour words as spoken.
    SetColour(String),
    StopTalking,
    Repeat,
    /// `true` = mute speech output, `false` = unmute.
    Mute(bool),
    Time,
    /// Fact text as spoken (original spelling).
    RememberFact(String),
    /// Fact text (or keywords) to forget, as spoken.
    ForgetFact(String),
    /// "when I say `from` I mean `to`".
    Alias {
        from: String,
        to: String,
    },
    /// "when I say `phrase` do `action`".
    Shortcut {
        phrase: String,
        action: ShortcutAction,
    },
    /// App name as spoken ("firefox", "el navegador" after alias expansion …).
    LaunchApp(String),
    NewConversation,
    /// A fixed prompt to send to Pando (from a user shortcut).
    CannedPrompt(String),
}

impl Intent {
    /// Intents that change the memory itself (they are matched before alias expansion).
    pub fn is_learning(&self) -> bool {
        matches!(
            self,
            Intent::RememberFact(_)
                | Intent::ForgetFact(_)
                | Intent::Alias { .. }
                | Intent::Shortcut { .. }
        )
    }
}

/// What a user shortcut does. No shell commands (Q8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "args", rename_all = "snake_case")]
pub enum ShortcutAction {
    /// Send this text to Pando.
    CannedPrompt(String),
    /// Launch the app with this name (resolved later through desktop entries).
    LaunchApp(String),
    /// Run a built-in intent (never a learning intent or another shortcut).
    Builtin(Box<Intent>),
}

impl ShortcutAction {
    /// The intent the shortcut resolves to.
    pub fn to_intent(&self) -> Intent {
        match self {
            ShortcutAction::CannedPrompt(p) => Intent::CannedPrompt(p.clone()),
            ShortcutAction::LaunchApp(a) => Intent::LaunchApp(a.clone()),
            ShortcutAction::Builtin(i) => (**i).clone(),
        }
    }
}

/// Result of [`crate::Memory::resolve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Resolution {
    /// Confident local match: execute.
    Intent { intent: Intent, confidence: f32 },
    /// Plausible but not confident: refine with System One (`decide`) or fail closed to
    /// Pando.
    Unsure { best: Intent, confidence: f32 },
    /// Not a local command: send to Pando.
    None,
}

impl Resolution {
    /// The confident intent, if any.
    pub fn intent(&self) -> Option<&Intent> {
        match self {
            Resolution::Intent { intent, .. } => Some(intent),
            _ => None,
        }
    }

    pub fn confidence(&self) -> f32 {
        match self {
            Resolution::Intent { confidence, .. } | Resolution::Unsure { confidence, .. } => {
                *confidence
            }
            Resolution::None => 0.0,
        }
    }
}

/// Palette names known to the character (`pal-character::Palette`, `pal-config::Colour`).
/// Kept here as data so the library crates stay independent.
pub const PALETTES: &[&str] = &["alamo", "coral", "menta", "cielo", "lila", "grafito"];

/// Map a normalised colour phrase to a palette name (Spanish and English synonyms).
pub fn canonical_colour(norm: &str) -> Option<&'static str> {
    let words: Vec<&str> = norm
        .split(' ')
        .filter(|w| !matches!(*w, "el" | "la" | "de" | "color" | "colour" | "the" | "a"))
        .collect();
    let w = words.join(" ");
    let c = match w.as_str() {
        "alamo" | "poplar" => "alamo",
        "coral" | "rojo" | "roja" | "naranja" | "red" | "orange" | "salmon" => "coral",
        "menta" | "mint" | "verde" | "green" | "verde menta" | "mint green" => "menta",
        "cielo" | "sky" | "azul" | "blue" | "celeste" | "azul cielo" | "sky blue" => "cielo",
        "lila" | "lilac" | "morado" | "morada" | "violeta" | "purple" | "violet" | "lavanda"
        | "lavender" => "lila",
        "grafito" | "graphite" | "gris" | "grey" | "gray" | "negro" | "black" | "oscuro" => {
            "grafito"
        }
        _ => return None,
    };
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!(canonical_colour("menta"), Some("menta"));
        assert_eq!(canonical_colour("el azul"), Some("cielo"));
        assert_eq!(canonical_colour("color coral"), Some("coral"));
        assert_eq!(canonical_colour("la pestana anterior"), None);
    }

    #[test]
    fn intent_json_roundtrip() -> Result<(), serde_json::Error> {
        let i = Intent::Shortcut {
            phrase: "estado".into(),
            action: ShortcutAction::Builtin(Box::new(Intent::Mute(true))),
        };
        let s = serde_json::to_string(&i)?;
        assert_eq!(serde_json::from_str::<Intent>(&s)?, i);
        Ok(())
    }
}
