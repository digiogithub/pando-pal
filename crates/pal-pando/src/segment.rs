//! Incremental sentence segmentation of a streamed reply, on top of `speech`'s segmenter.
//!
//! `speech::split_sentences` works on whole text. Here the pending text is re-split on every
//! delta and every piece except the last is emitted: a piece is only final once text after its
//! boundary has arrived, which is exactly what the batch splitter needs to decide abbreviations,
//! decimals and initials. The last piece waits for more text or for [`SentenceStream::flush`].
//!
//! The first chunk of a reply is emitted as early as possible: when the first sentence is
//! still open but already long, it is cut at a comma with `speech::first_chunk_split` (the same
//! rule `speech::segments` applies to whole text), so speech can start before the full stop.

use speech::segment::{FIRST_CHUNK_MAX_WORDS, first_chunk_split, split_sentences};

/// Turns content deltas into speakable sentences.
#[derive(Debug, Default, Clone)]
pub struct SentenceStream {
    pending: String,
    emitted_any: bool,
}

impl SentenceStream {
    /// An empty stream.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one delta; returns the sentences completed by it, in order.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.pending.push_str(delta);
        let mut out = Vec::new();
        let pieces = split_sentences(&self.pending);
        if pieces.len() >= 2 {
            let complete = &pieces[..pieces.len() - 1];
            // Pieces are trimmed contiguous substrings of `pending`: find where the last
            // complete one ends and keep the rest.
            let mut cursor = 0;
            let mut found = true;
            for p in complete {
                match self.pending[cursor..].find(p.as_str()) {
                    Some(pos) => cursor += pos + p.len(),
                    None => {
                        found = false;
                        break;
                    }
                }
            }
            if found {
                self.pending.drain(..cursor);
            } else {
                // Should not happen; never lose text: keep only the open piece.
                self.pending = pieces[pieces.len() - 1].clone();
            }
            for p in complete {
                self.emit(p, &mut out);
            }
        }
        // `?` and `!` always end a sentence for the splitter: no need to wait for more text
        // (this is what makes a one-sentence answer speakable before `done`).
        if self.pending.trim_end().ends_with(['?', '!']) {
            out.extend(self.flush());
            return out;
        }
        if !self.emitted_any
            && let Some((head, rest_at)) = early_first_chunk(&self.pending)
        {
            self.pending.drain(..rest_at);
            self.emitted_any = true;
            out.push(head);
        }
        out
    }

    /// End of the reply (or of a text block): returns what is left as a last sentence.
    pub fn flush(&mut self) -> Vec<String> {
        let text = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        for p in split_sentences(&text) {
            self.emit(&p, &mut out);
        }
        out
    }

    /// Emits one complete sentence; the reply's first one may be cut at a comma.
    fn emit(&mut self, sentence: &str, out: &mut Vec<String>) {
        if self.emitted_any {
            out.push(sentence.to_owned());
            return;
        }
        self.emitted_any = true;
        let (head, tail) = first_chunk_split(sentence);
        out.push(head);
        out.extend(tail);
    }
}

/// For an open first sentence long enough for the comma rule: the head and the byte offset
/// where the rest starts. Requires one word more than the rule so the 12th word is complete
/// (a trailing comma may still be on its way).
fn early_first_chunk(pending: &str) -> Option<(String, usize)> {
    let words: Vec<(usize, &str)> = word_spans(pending);
    if words.len() <= FIRST_CHUNK_MAX_WORDS + 1 {
        return None;
    }
    let (head, tail) = first_chunk_split(pending);
    tail?;
    let head_words = head.split_whitespace().count();
    let (start, w) = words.get(head_words - 1)?;
    Some((head, start + w.len()))
}

/// Whitespace-separated words with their byte offsets.
fn word_spans(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(st)) => {
                out.push((st, &s[st..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(st) = start {
        out.push((st, &s[st..]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(deltas: &[&str]) -> Vec<String> {
        let mut s = SentenceStream::new();
        let mut out = Vec::new();
        for d in deltas {
            out.extend(s.push(d));
        }
        out.extend(s.flush());
        out
    }

    #[test]
    fn emits_sentence_once_next_text_arrives() {
        let mut s = SentenceStream::new();
        assert!(s.push("Hola").is_empty());
        assert!(s.push(". ").is_empty());
        assert_eq!(s.push("¿Qué"), vec!["Hola."]);
        assert_eq!(s.push(" tal?"), vec!["¿Qué tal?"]);
        assert!(s.push(" Bien").is_empty());
        assert_eq!(s.flush(), vec!["Bien"]);
        assert!(s.flush().is_empty());
    }

    #[test]
    fn token_by_token_equals_batch() {
        let text = "Son las 10:30 y hace 3.5 grados. El Sr. Pérez llega luego, etc. Vale!\nAdiós";
        let deltas: Vec<String> = text.chars().map(String::from).collect();
        let refs: Vec<&str> = deltas.iter().map(String::as_str).collect();
        assert_eq!(run(&refs), speech::segments(text));
    }

    #[test]
    fn abbreviation_not_split_early() {
        assert_eq!(
            run(&["Habla con el Sr", ". ", "Pérez mañana."]),
            vec!["Habla con el Sr. Pérez mañana."]
        );
    }

    #[test]
    fn long_first_sentence_cut_at_comma_before_full_stop() {
        let mut s = SentenceStream::new();
        assert!(
            s.push("Claro que sí José, hoy en Murcia tendremos un día soleado")
                .is_empty()
        );
        // 13 words: the 12th might still get a comma, wait.
        assert!(s.push(" con temperaturas").is_empty());
        assert_eq!(s.push(" suaves"), vec!["Claro que sí José,"]);
        // Only the first chunk is cut early.
        assert!(s.push(" y algo, de viento").is_empty());
        assert_eq!(
            s.flush(),
            vec![
                "hoy en Murcia tendremos un día soleado con temperaturas suaves y algo, de viento"
            ]
        );
    }

    #[test]
    fn short_first_sentence_not_cut() {
        assert_eq!(run(&["Hola, José. Adiós."]), vec!["Hola, José.", "Adiós."]);
    }

    #[test]
    fn markdown_noise_dropped() {
        assert_eq!(run(&["---\n", "Hola.\n"]), vec!["Hola."]);
    }
}
