//! Wake phrase matching ("Hola Pando", "Hola Pips").
//!
//! `pando-stt` has its own hands-free detector, but its phrases are fixed, so Pal cuts the
//! microphone into utterances itself, transcribes the start of each one with the phrases as
//! biasing keywords and compares the text here. Measured with Whistle on synthetic speech:
//! about 40 ms per check, and without the keywords "Pips" is written "Pix", "Piz" or "pepes".

/// Letters a phrase needs before one wrong letter is tolerated.
const FUZZY_MIN_LETTERS: usize = 6;
/// Shorter phrases would match almost anything.
const MIN_LETTERS: usize = 3;

/// Spelling-independent form: lower case, no accents, no silent `h`, sounds that the
/// recogniser writes in several ways folded together.
fn fold(word: &str) -> String {
    let mut out = String::new();
    for c in word.chars().flat_map(char::to_lowercase) {
        match c {
            'á' | 'à' | 'ä' | 'â' => out.push('a'),
            'é' | 'è' | 'ë' | 'ê' => out.push('e'),
            'í' | 'ì' | 'ï' | 'î' | 'y' => out.push('i'),
            'ó' | 'ò' | 'ö' | 'ô' => out.push('o'),
            'ú' | 'ù' | 'ü' | 'û' => out.push('u'),
            'z' => out.push('s'),
            'x' => out.push_str("ps"),
            'h' => {}
            c if c.is_alphanumeric() => out.push(c),
            _ => {}
        }
    }
    out
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let best = (prev[j] + usize::from(ca != *cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
            cur.push(best);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The text after the best phrase at the start of `text` (one word may come before it), when
/// it differs by at most `allowed(letters)` letters.
fn after_phrase<'a>(
    text: &'a str,
    phrases: &[String],
    allowed: impl Fn(usize) -> usize,
) -> Option<&'a str> {
    // (end offset in `text`, folded word)
    let mut words: Vec<(usize, String)> = Vec::new();
    let mut at = 0;
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = fold(piece);
        if !word.is_empty() {
            words.push((at + piece.trim_end().len(), word));
        }
        at += piece.len();
    }
    let mut best: Option<(usize, usize, usize)> = None; // errors, words used, end
    for phrase in phrases {
        let target = fold(phrase);
        let letters = target.chars().count();
        if letters < MIN_LETTERS {
            continue;
        }
        let count = phrase.split_whitespace().count();
        for start in 0..words.len().min(2) {
            // The recogniser may join or split the words of the phrase.
            for len in 1..=count + 1 {
                let Some(window) = words.get(start..start + len) else {
                    break;
                };
                let heard: String = window.iter().map(|(_, w)| w.as_str()).collect();
                let errors = distance(&heard, &target);
                let key = (errors, start + len, window[len - 1].0);
                if errors <= allowed(letters) && best.is_none_or(|b| key < b) {
                    best = Some(key);
                }
            }
        }
    }
    let (_, _, end) = best?;
    Some(text[end..].trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '¿' | '¡')))
}

/// When `text` starts with one of `phrases`, what was said after it (maybe nothing).
#[must_use]
pub fn match_wake<'a>(text: &'a str, phrases: &[String]) -> Option<&'a str> {
    after_phrase(text, phrases, |n| usize::from(n >= FUZZY_MIN_LETTERS))
}

/// Removes the wake phrase from the transcript of an utterance already known to start with it
/// (so more errors are tolerated). Unchanged when it is not recognisable.
#[must_use]
pub fn strip_wake<'a>(text: &'a str, phrases: &[String]) -> &'a str {
    after_phrase(text, phrases, |n| n * 2 / 5).unwrap_or(text)
}

/// The command phrase the whole utterance is (presentation mode: "siguiente", "anterior").
/// Words are folded and joined, so "pantalla  en negro." matches "pantalla en negro"; one
/// wrong letter is tolerated from [`FUZZY_MIN_LETTERS`] letters on. Anything said around the
/// command means it was not one.
#[must_use]
pub fn match_command<'a>(text: &str, commands: &'a [String]) -> Option<&'a String> {
    let heard: String = text.split_whitespace().map(fold).collect();
    if heard.is_empty() {
        return None;
    }
    commands
        .iter()
        .filter_map(|c| {
            let target: String = c.split_whitespace().map(fold).collect();
            let letters = target.chars().count();
            if letters < MIN_LETTERS {
                return None;
            }
            let errors = distance(&heard, &target);
            (errors <= usize::from(letters >= FUZZY_MIN_LETTERS)).then_some((errors, c))
        })
        .min_by_key(|(e, _)| *e)
        .map(|(_, c)| c)
}

/// Biasing keywords for the check: the phrases and their last words (the names).
#[must_use]
pub fn keywords(phrases: &[String]) -> Vec<String> {
    let mut out: Vec<String> = phrases.to_vec();
    for p in phrases {
        if let Some(name) = p.split_whitespace().last()
            && !out.iter().any(|k| k == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_whole_utterances() {
        let cmds: Vec<String> = ["siguiente", "anterior", "pantalla en negro"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            match_command("Siguiente.", &cmds).map(String::as_str),
            Some("siguiente")
        );
        assert_eq!(
            match_command("siguente", &cmds).map(String::as_str),
            Some("siguiente")
        );
        assert_eq!(
            match_command("Pantalla en negro", &cmds).map(String::as_str),
            Some("pantalla en negro")
        );
        assert_eq!(
            match_command("anterior", &cmds).map(String::as_str),
            Some("anterior")
        );
        assert!(match_command("la siguiente diapositiva habla de costes", &cmds).is_none());
        assert!(match_command("", &cmds).is_none());
        // One wrong letter is tolerated ("interior"), two are not.
        assert!(match_command("exterior", &cmds).is_none());
    }

    fn phrases() -> Vec<String> {
        vec!["Hola Pando".to_owned(), "Hola Pips".to_owned()]
    }

    fn m(t: &str) -> Option<&str> {
        // Lives as long as the literal, not the phrases.
        let p = phrases();
        match_wake(t, &p)
    }

    #[test]
    fn phrase_alone_and_with_a_command() {
        assert_eq!(m("Hola Pips."), Some(""));
        assert_eq!(m("¡Hola, Pando!"), Some(""));
        assert_eq!(m("Hola Pips, ¿qué hora es?"), Some("¿qué hora es?"));
        assert_eq!(m("Hola Pando. Abre Firefox."), Some("Abre Firefox."));
        assert_eq!(m("Eh, hola Pips, abre Firefox"), Some("abre Firefox"));
    }

    /// Spellings seen in real transcripts of the phrase.
    #[test]
    fn recogniser_spellings() {
        for t in ["Hola Pix.", "Hola, Pix", "Ola pips", "Hola Piz", "HolaPips"] {
            assert_eq!(m(t), Some(""), "{t}");
        }
        assert_eq!(m("Hola, ¿a Pix?"), Some(""));
    }

    #[test]
    fn other_speech_is_ignored() {
        for t in [
            "",
            "Hola.",
            "Hola a todos, empezamos la reunión.",
            "Hola Pablo, ¿me oyes?",
            "Hola Peppe, ¿cómo estás?",
            "Hola PP, ¿cómo estás?",
            "Hola, ¿puedes venir?",
            "Hola guapa.",
            "Estoy probando Pando.",
            "Pips me ha dicho que sí.",
            "Ayer le dije hola Pips y funcionó",
        ] {
            assert_eq!(m(t), None, "{t}");
        }
    }

    #[test]
    fn custom_phrases() {
        let one = |p: &str, t: &'static str| match_wake(t, &[p.to_owned()]).is_some();
        assert!(one("Pips", "Pips, abre Firefox"));
        assert!(!one("Pips", "Pipas de girasol"), "short phrases are exact");
        assert!(one("Oye mi asistente", "oye mi asistente qué tal"));
        assert!(!one("", "hola"));
        assert!(!one("a", "a ver"));
    }

    #[test]
    fn strip_is_more_tolerant_and_never_loses_text() {
        let p = phrases();
        assert_eq!(strip_wake("Hola Peps, qué hora es", &p), "qué hora es");
        assert_eq!(strip_wake("¿Qué hora es?", &p), "¿Qué hora es?");
    }

    #[test]
    fn keywords_include_the_names() {
        assert_eq!(
            keywords(&phrases()),
            ["Hola Pando", "Hola Pips", "Pando", "Pips"]
        );
    }
}
