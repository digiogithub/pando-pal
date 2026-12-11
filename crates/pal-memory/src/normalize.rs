//! Utterance normaliser: lowercase, fold accents, strip punctuation, spell numbers out
//! (through the `speech` normaliser of pando-assistant), collapse spaces.
//!
//! Every normalised token remembers which raw word it came from, so slot values can be
//! returned with the user's original spelling ("Pando", "Firefox") while matching runs on
//! the folded form.

pub use speech::Lang;

/// One normalised token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    /// Folded text: lowercase ASCII-ish, no accents, no punctuation.
    pub norm: String,
    /// Index into [`Normalized::words`].
    pub origin: usize,
}

/// A normalised utterance.
#[derive(Debug, Clone, Default)]
pub(crate) struct Normalized {
    pub tokens: Vec<Token>,
    /// Raw words (punctuation trimmed at both ends), addressed by [`Token::origin`].
    pub words: Vec<String>,
}

impl Normalized {
    pub fn parse(text: &str, lang: Lang) -> Self {
        let mut out = Normalized::default();
        for raw in text.split_whitespace() {
            let word = trim_punct(raw);
            if word.is_empty() {
                continue;
            }
            let origin = out.words.len();
            let parts = normalize_word(word, lang);
            if parts.is_empty() {
                continue;
            }
            out.words.push(word.to_string());
            out.tokens
                .extend(parts.into_iter().map(|norm| Token { norm, origin }));
        }
        out
    }

    /// Normalised tokens joined by one space.
    pub fn text(&self) -> String {
        join_norm(&self.tokens)
    }

    /// Original spelling of tokens `range` (raw words, deduplicated by origin).
    pub fn display(&self, range: std::ops::Range<usize>) -> String {
        let mut out = String::new();
        let mut last = None;
        for t in &self.tokens[range] {
            if last == Some(t.origin) {
                continue;
            }
            last = Some(t.origin);
            if let Some(w) = self.words.get(t.origin) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(w);
            }
        }
        out
    }

    /// Normalised text of tokens `range`.
    pub fn norm(&self, range: std::ops::Range<usize>) -> String {
        join_norm(&self.tokens[range])
    }

    /// Drop leading and trailing filler ("oye", "pal", "por favor", "please" …), as long
    /// as something is left.
    pub fn strip_filler(mut self) -> Self {
        loop {
            let n = self.tokens.len();
            let mut changed = false;
            for f in LEADING_FILLER {
                let k = f.len();
                if n > k && self.tokens[..k].iter().zip(*f).all(|(t, w)| t.norm == *w) {
                    self.tokens.drain(..k);
                    changed = true;
                    break;
                }
            }
            if !changed {
                let n = self.tokens.len();
                for f in TRAILING_FILLER {
                    let k = f.len();
                    if n > k
                        && self.tokens[n - k..]
                            .iter()
                            .zip(*f)
                            .all(|(t, w)| t.norm == *w)
                    {
                        self.tokens.truncate(n - k);
                        changed = true;
                        break;
                    }
                }
            }
            if !changed {
                return self;
            }
        }
    }

    /// Replace alias keys by their values (longest key first, one pass, no overlap).
    /// `aliases` holds `(key tokens, value text)`. Returns `None` when nothing changed.
    pub fn expand(&self, aliases: &[(Vec<String>, String)], lang: Lang) -> Option<Self> {
        if aliases.is_empty() {
            return None;
        }
        let mut out = Normalized {
            tokens: Vec::with_capacity(self.tokens.len()),
            words: self.words.clone(),
        };
        let mut changed = false;
        let mut i = 0;
        while i < self.tokens.len() {
            let best = aliases
                .iter()
                .filter(|(k, _)| {
                    !k.is_empty()
                        && i + k.len() <= self.tokens.len()
                        && self.tokens[i..i + k.len()]
                            .iter()
                            .zip(k)
                            .all(|(t, w)| t.norm == *w)
                })
                .max_by_key(|(k, _)| k.len());
            match best {
                Some((k, value)) => {
                    let v = Normalized::parse(value, lang);
                    let base = out.words.len();
                    out.words.extend(v.words);
                    out.tokens.extend(v.tokens.into_iter().map(|t| Token {
                        norm: t.norm,
                        origin: base + t.origin,
                    }));
                    i += k.len();
                    changed = true;
                }
                None => {
                    out.tokens.push(self.tokens[i].clone());
                    i += 1;
                }
            }
        }
        changed.then_some(out)
    }
}

const LEADING_FILLER: &[&[&str]] = &[
    &["oye", "pal"],
    &["hey", "pal"],
    &["oye"],
    &["pal"],
    &["hey"],
    &["eh"],
    &["venga"],
    &["vale"],
    &["ok"],
    &["okay"],
    &["por", "favor"],
    &["porfa"],
    &["please"],
];

const TRAILING_FILLER: &[&[&str]] = &[
    &["por", "favor"],
    &["porfa"],
    &["please"],
    &["pal"],
    &["gracias"],
    &["thanks"],
    &["ya"],
    &["ahora"],
    &["now"],
];

fn join_norm(tokens: &[Token]) -> String {
    let mut s = String::new();
    for t in tokens {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&t.norm);
    }
    s
}

fn trim_punct(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Normalise one raw word into zero or more folded tokens.
fn normalize_word(word: &str, lang: Lang) -> Vec<String> {
    if word.chars().any(|c| c.is_ascii_digit()) {
        // "3" → "tres", "21" → "veintiuno", "3:30" → …
        let spoken = speech::normalize(word, lang);
        fold_split(&spoken)
    } else {
        fold_split(word)
    }
}

/// Fold and split on every non-alphanumeric run. Apostrophes join ("what's" → "whats").
pub(crate) fn fold_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c == '\'' || c == '’' {
            continue;
        }
        for f in fold(c) {
            if f.is_alphanumeric() {
                cur.push(f);
            } else if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Lowercase and strip the diacritics that matter for Spanish (and common Latin-1 ones).
fn fold(c: char) -> impl Iterator<Item = char> {
    let base = match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' => Some('a'),
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some('e'),
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => Some('i'),
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' => Some('o'),
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => Some('u'),
        'ñ' | 'Ñ' => Some('n'),
        'ç' | 'Ç' => Some('c'),
        _ => None,
    };
    let lower: Vec<char> = match base {
        Some(b) => vec![b],
        None => c.to_lowercase().collect(),
    };
    lower.into_iter()
}

/// Normalise `text`: lowercase, no accents or punctuation, numbers spelt out, single
/// spaces. Aliases are not expanded here (see [`crate::Memory::normalize`]).
pub fn normalize(text: &str, lang: Lang) -> String {
    Normalized::parse(text, lang).text()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_accents_and_punctuation() {
        assert_eq!(normalize("¿Qué hora es?", Lang::Es), "que hora es");
        assert_eq!(
            normalize("  Escóndete,   por favor! ", Lang::Es),
            "escondete por favor"
        );
        assert_eq!(normalize("AÑO-Nuevo", Lang::Es), "ano nuevo");
        assert_eq!(normalize("What's the time?", Lang::En), "whats the time");
        assert_eq!(normalize("¡¡!!", Lang::Es), "");
    }

    #[test]
    fn spells_numbers() {
        assert_eq!(normalize("pon 3 alarmas", Lang::Es), "pon tres alarmas");
        assert_eq!(normalize("set 3 alarms", Lang::En), "set three alarms");
        assert_eq!(normalize("21", Lang::Es), "veintiuno");
    }

    #[test]
    fn keeps_display_words() {
        let n = Normalized::parse("Abre Firefox, ¡ya!", Lang::Es);
        assert_eq!(n.text(), "abre firefox ya");
        assert_eq!(n.display(1..2), "Firefox");
        let n = Normalized::parse("tengo 21 años", Lang::Es);
        assert_eq!(n.display(1..n.tokens.len()), "21 años");
    }

    #[test]
    fn strips_filler() {
        let n = Normalized::parse("Oye Pal, escóndete por favor", Lang::Es).strip_filler();
        assert_eq!(n.text(), "escondete");
        let n = Normalized::parse("por favor", Lang::Es).strip_filler();
        assert_eq!(n.text(), "por favor");
    }

    #[test]
    fn expands_aliases() {
        let n = Normalized::parse("abre el navegador", Lang::Es);
        let aliases = vec![(vec!["el".into(), "navegador".into()], "Firefox".to_string())];
        let e = n.expand(&aliases, Lang::Es);
        let Some(e) = e else {
            panic!("alias not expanded");
        };
        assert_eq!(e.text(), "abre firefox");
        assert_eq!(e.display(1..2), "Firefox");
        assert!(n.expand(&[], Lang::Es).is_none());
    }
}
