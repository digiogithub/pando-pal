//! Presentation mode (ADR 0003, `docs/m3-design.md` §6): fixed voice commands said as a whole
//! utterance become presentation keys for the focused window, when that window belongs to
//! an app in `[presentation] apps`. Pure: the daemon owns the state and sends the keys.

use crate::keys::Key;

/// Spoken command → key. The phrases are matched as whole utterances by `pal-voice`
/// ([`pal_voice::wake::match_command`]); keep them distinct and at least 3 letters long.
pub const COMMANDS: &[(&str, Key)] = &[
    ("siguiente", Key::Right),
    ("adelante", Key::Right),
    ("avanza", Key::Right),
    ("anterior", Key::Left),
    ("atrás", Key::Left),
    ("retrocede", Key::Left),
    ("página siguiente", Key::PageDown),
    ("página anterior", Key::PageUp),
    ("empieza la presentación", Key::F5),
    ("pantalla completa", Key::F5),
    ("sal de la presentación", Key::Escape),
    ("termina la presentación", Key::Escape),
    ("pantalla en negro", Key::B),
];

/// The command phrases, for the voice tuning.
pub fn phrases() -> Vec<String> {
    COMMANDS.iter().map(|(p, _)| (*p).to_owned()).collect()
}

/// The key of a command phrase as `pal-voice` reports it.
pub fn key_for(phrase: &str) -> Option<Key> {
    COMMANDS
        .iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(phrase))
        .map(|(_, k)| *k)
}

/// Whether a key may go to the window of `app_id`: its id contains one of `apps` (case
/// insensitive), so `libreoffice` covers `libreoffice-impress`.
pub fn app_allowed(app_id: &str, apps: &[String]) -> bool {
    let id = app_id.to_lowercase();
    !id.is_empty()
        && apps
            .iter()
            .map(|a| a.trim().to_lowercase())
            .any(|a| !a.is_empty() && id.contains(&a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_phrase_has_a_key_and_is_unique() {
        let p = phrases();
        for (i, a) in p.iter().enumerate() {
            assert!(key_for(a).is_some());
            assert!(!p[i + 1..].contains(a), "{a}");
        }
        assert_eq!(key_for("siguiente"), Some(Key::Right));
        assert_eq!(key_for("pantalla en negro"), Some(Key::B));
        assert_eq!(key_for("borra todo"), None);
    }

    #[test]
    fn only_listed_apps_get_keys() {
        let apps = vec!["libreoffice".to_owned(), "firefox".to_owned()];
        assert!(app_allowed("libreoffice-impress", &apps));
        assert!(app_allowed("org.mozilla.Firefox", &apps));
        assert!(!app_allowed("com.system76.CosmicTerm", &apps));
        assert!(!app_allowed("", &apps));
        assert!(!app_allowed("firefox", &[String::new()]));
    }
}
