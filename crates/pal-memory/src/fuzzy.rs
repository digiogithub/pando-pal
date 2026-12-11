//! String similarity used by the matcher: normalised edit distance and a fuzzy token-set
//! Dice coefficient that penalises extra words (so a question that merely *contains* a
//! trigger word scores low).

/// Levenshtein distance over char slices.
pub(crate) fn lev(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Levenshtein distance over chars.
#[cfg(test)]
pub(crate) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    lev(&a, &b)
}

/// `1 - distance / max_len`, in `[0, 1]`.
pub(crate) fn char_sim(a: &[char], b: &[char]) -> f32 {
    let max = a.len().max(b.len());
    if max == 0 {
        return 1.0;
    }
    1.0 - lev(a, b) as f32 / max as f32
}

/// Token similarity on char slices: 1 when equal; for tokens of 4+ chars the char
/// similarity when it is at least 0.75 (about one typo per four chars); 0 otherwise.
pub(crate) fn token_sim(a: &[char], b: &[char]) -> f32 {
    if a == b {
        return 1.0;
    }
    let (la, lb) = (a.len(), b.len());
    if la < 4 || lb < 4 {
        return 0.0;
    }
    // Cheap reject: the length difference alone already costs more than 25 %.
    if la.abs_diff(lb) * 4 > la.max(lb) {
        return 0.0;
    }
    let s = char_sim(a, b);
    if s >= 0.75 { s } else { 0.0 }
}

/// [`token_sim`] on strings.
pub(crate) fn token_similarity(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    token_sim(&a, &b)
}

/// Fuzzy Dice coefficient over token sets: `2·Σ best-match / (|a| + |b|)`, each token of
/// `b` paired greedily with the most similar unused token of `a`.
pub(crate) fn token_dice(a: &[Vec<char>], b: &[Vec<char>]) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut used = vec![false; a.len()];
    let mut sum = 0.0;
    for tb in b {
        let mut best = (0.0f32, None);
        for (i, ta) in a.iter().enumerate() {
            if used[i] {
                continue;
            }
            let s = token_sim(ta, tb);
            if s > best.0 {
                best = (s, Some(i));
            }
            if s >= 1.0 {
                break;
            }
        }
        if let (s, Some(i)) = best {
            used[i] = true;
            sum += s;
        }
    }
    2.0 * sum / (a.len() + b.len()) as f32
}

/// Pre-split text for scoring.
#[derive(Debug, Clone, Default)]
pub(crate) struct Chars {
    pub all: Vec<char>,
    pub tokens: Vec<Vec<char>>,
}

impl Chars {
    pub fn new(text: &str) -> Self {
        Self {
            all: text.chars().collect(),
            tokens: text
                .split(' ')
                .filter(|t| !t.is_empty())
                .map(|t| t.chars().collect())
                .collect(),
        }
    }
}

/// Combined score for a slot-free trigger: mean of token Dice and char similarity.
/// Returns `None` early when the score cannot reach `min`.
pub(crate) fn phrase_score(utt: &Chars, trig: &Chars, min: f32) -> Option<f32> {
    if phrase_score_bound(
        utt.all.len(),
        utt.tokens.len(),
        trig.all.len(),
        trig.tokens.len(),
    ) < min
    {
        return None;
    }
    let dice = token_dice(&utt.tokens, &trig.tokens);
    // char similarity is at most 1
    if 0.5 * dice + 0.5 < min {
        return None;
    }
    let s = 0.5 * dice + 0.5 * char_sim(&utt.all, &trig.all);
    (s >= min).then_some(s)
}

/// Upper bound of [`phrase_score`] from lengths alone (cheap pre-filter).
pub(crate) fn phrase_score_bound(
    utt_chars: usize,
    utt_tokens: usize,
    trig_chars: usize,
    trig_tokens: usize,
) -> f32 {
    let max_c = utt_chars.max(trig_chars).max(1) as f32;
    let char_ub = 1.0 - utt_chars.abs_diff(trig_chars) as f32 / max_c;
    let dice_ub =
        2.0 * utt_tokens.min(trig_tokens) as f32 / (utt_tokens + trig_tokens).max(1) as f32;
    0.5 * dice_ub + 0.5 * char_ub
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_distance() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("escóndete", "escondete"), 1);
    }

    #[test]
    fn dice_penalises_extra_words() {
        let t = |s: &str| Chars::new(s).tokens;
        let q = t("como se dice calla en ingles");
        assert!(token_dice(&q, &t("calla")) < 0.3);
        assert!((token_dice(&t("calla"), &t("calla")) - 1.0).abs() < f32::EPSILON);
        assert!(token_dice(&t("escondate"), &t("escondete")) > 0.85);
    }

    #[test]
    fn bound_is_an_upper_bound() {
        let pairs = [
            ("que hora es", "que hora son"),
            ("para", "para que sirve esto"),
            ("abc", "abc"),
        ];
        for (u, t) in pairs {
            let (uc, tc) = (Chars::new(u), Chars::new(t));
            let s = phrase_score(&uc, &tc, 0.0).unwrap_or(0.0);
            let b =
                phrase_score_bound(uc.all.len(), uc.tokens.len(), tc.all.len(), tc.tokens.len());
            assert!(b + 1e-6 >= s, "{u} / {t}: {b} < {s}");
        }
    }
}
