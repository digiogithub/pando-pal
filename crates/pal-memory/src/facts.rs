//! Fact relevance: keyword overlap (+ uses and recency), deterministic.

use crate::normalize::normalize;
use crate::store::now;
use crate::{Fact, FactKind, Memory, Result};

/// Spanish and English function words ignored by keyword overlap.
const STOPWORDS: &[&str] = &[
    // es
    "a", "al", "algo", "como", "con", "cual", "cuando", "de", "del", "donde", "el", "ella", "en",
    "es", "esa", "ese", "eso", "esta", "este", "esto", "estoy", "fue", "ha", "hay", "la", "las",
    "le", "les", "lo", "los", "me", "mi", "mis", "muy", "no", "nos", "o", "para", "pero", "por",
    "que", "se", "si", "sin", "son", "su", "sus", "te", "ti", "tu", "tus", "un", "una", "uno",
    "unos", "unas", "y", "ya", "yo", "dime", "sabes", "oye", "pal", "favor", "porfa",
    // en
    "an", "and", "are", "be", "do", "does", "for", "from", "i", "in", "is", "it", "its", "my", "of",
    "on", "or", "the", "to", "was", "what", "whats", "with", "you", "your", "me", "tell", "please",
];

/// Normalised content words of `norm` (stopwords and 1-char tokens removed, deduped).
pub(crate) fn content_tokens(norm: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in norm.split(' ') {
        if w.chars().count() < 2 || STOPWORDS.contains(&w) {
            continue;
        }
        if !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// Equal, or same stem (common prefix of at least 4 chars that covers all but the last
/// two chars of the shorter word): "proyecto" ~ "proyectos", "agentes" ~ "agente".
pub(crate) fn tokens_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (la, lb) = (a.chars().count(), b.chars().count());
    if la.abs_diff(lb) > 3 {
        return false;
    }
    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    common >= 4 && common + 2 >= la.min(lb)
}

impl Memory {
    /// Values of the `k` facts most relevant to `utterance` (only facts sharing at least
    /// one content word; aliases are excluded, they are applied by the normaliser).
    pub fn relevant_facts(&self, utterance: &str, k: usize) -> Vec<String> {
        self.relevant_fact_records_at(utterance, k, now())
            .map(|v| v.into_iter().map(|f| f.value).collect())
            .unwrap_or_default()
    }

    /// [`Memory::relevant_facts`] with the full records, scored at unix time `now`.
    ///
    /// Score = Σ matched content words / √(fact content words) + 0.1·ln(1 + uses) +
    /// recency bonus (0.1 if used in the last 7 days). Ties: higher id (newer) first.
    pub fn relevant_fact_records_at(
        &self,
        utterance: &str,
        k: usize,
        now: i64,
    ) -> Result<Vec<Fact>> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let q = content_tokens(&self.normalize(utterance));
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let lang = self.opts.lang;
        let mut scored: Vec<(f32, Fact)> = self
            .list_facts()?
            .into_iter()
            .filter(|f| f.kind != FactKind::Alias)
            .filter_map(|f| {
                let words = content_tokens(&normalize(&f.value, lang));
                if words.is_empty() {
                    return None;
                }
                let hits = q
                    .iter()
                    .filter(|w| words.iter().any(|fw| tokens_match(w, fw)))
                    .count();
                if hits == 0 {
                    return None;
                }
                let mut score = hits as f32 / (words.len() as f32).sqrt();
                score += 0.1 * (1.0 + f.uses as f32).ln();
                if f.last_used.is_some_and(|t| now - t <= 7 * 86_400) {
                    score += 0.1;
                }
                Some((score, f))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.id.cmp(&a.1.id)));
        Ok(scored.into_iter().take(k).map(|(_, f)| f).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_and_stems() {
        assert_eq!(
            content_tokens("mi proyecto principal es pando"),
            vec!["proyecto", "principal", "pando"]
        );
        assert!(tokens_match("proyectos", "proyecto"));
        assert!(tokens_match("agente", "agentes"));
        assert!(!tokens_match("pan", "pando"));
        assert!(!tokens_match("principal", "princesa"));
    }
}
