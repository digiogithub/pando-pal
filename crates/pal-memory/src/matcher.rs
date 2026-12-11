//! Trigger templates and the matching engine: exact → fuzzy → candidate with confidence.

use std::ops::Range;

use crate::fuzzy::{Chars, phrase_score, token_similarity};
use crate::intent::Intent;
use crate::normalize::{Normalized, fold_split};

/// Confidence thresholds of the matcher.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// At or above: [`crate::Resolution::Intent`] (default 0.85). Short triggers need
    /// more (see [`Trigger::high`]).
    pub high: f32,
    /// At or above (and below `high`): [`crate::Resolution::Unsure`] (default 0.6).
    pub low: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            high: 0.85,
            low: 0.6,
        }
    }
}

/// Floors a configuration may not go below (fail closed).
pub const FLOORS: Thresholds = Thresholds {
    high: 0.75,
    low: 0.5,
};

impl Thresholds {
    /// Clamp to the floors and to `[0, 1]`, keeping `low ≤ high`; non-finite → default.
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        let fix = |v: f32, floor: f32, def: f32| {
            if v.is_finite() {
                v.clamp(floor, 1.0)
            } else {
                def
            }
        };
        let low = fix(self.low, FLOORS.low, d.low);
        let high = fix(self.high, FLOORS.high, d.high).max(low);
        Self { high, low }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Elem {
    Lit(String),
    Slot(&'static str),
}

/// Slot values captured by a template match.
#[derive(Debug)]
pub(crate) struct Captures<'a> {
    pub n: &'a Normalized,
    pub slots: Vec<(&'static str, Range<usize>)>,
}

impl Captures<'_> {
    fn range(&self, name: &str) -> Range<usize> {
        self.slots
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, r)| r.clone())
            .unwrap_or(0..0)
    }
    pub fn norm(&self, name: &str) -> String {
        self.n.norm(self.range(name))
    }
    pub fn tokens(&self, name: &str) -> Vec<&str> {
        self.n.tokens[self.range(name)]
            .iter()
            .map(|t| t.norm.as_str())
            .collect()
    }
    pub fn display(&self, name: &str) -> String {
        self.n.display(self.range(name))
    }
    /// Display text of the slot without its first `skip` tokens.
    pub fn display_from(&self, name: &str, skip: usize) -> String {
        let r = self.range(name);
        let start = (r.start + skip).min(r.end);
        self.n.display(start..r.end)
    }
}

pub(crate) type Builder = fn(&Captures<'_>) -> Option<(Intent, f32)>;

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Fixed(Intent),
    Build(Builder),
}

/// One trigger phrase or template.
#[derive(Debug, Clone)]
pub(crate) struct Trigger {
    elems: Vec<Elem>,
    /// Normalised literal text (slot-free triggers).
    text: String,
    chars: Chars,
    has_slots: bool,
    pub action: Action,
    /// The trigger is itself a question ("qué hora es"): the question guard does not apply.
    pub question: bool,
    /// User shortcut (`false`) or built-in (`true`); built-ins win ties.
    pub builtin: bool,
    /// Fuzzy-only threshold override for short triggers (exact matches always pass).
    min_fuzzy_high: f32,
}

impl Trigger {
    /// Parse `pattern` (`"ponte de color {colour}"`); literals are normalised.
    pub fn new(pattern: &str, action: Action, builtin: bool) -> Self {
        let mut elems = Vec::new();
        for raw in pattern.split_whitespace() {
            if let Some(name) = raw.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
                elems.push(Elem::Slot(slot_name(name)));
            } else {
                elems.extend(fold_split(raw).into_iter().map(Elem::Lit));
            }
        }
        Self::from_elems(elems, action, builtin)
    }

    /// Slot-free trigger from an already normalised phrase.
    pub fn literal(norm: &str, action: Action, builtin: bool) -> Self {
        let elems = norm
            .split_whitespace()
            .map(|w| Elem::Lit(w.to_string()))
            .collect();
        Self::from_elems(elems, action, builtin)
    }

    fn from_elems(elems: Vec<Elem>, action: Action, builtin: bool) -> Self {
        let has_slots = elems.iter().any(|e| matches!(e, Elem::Slot(_)));
        let tokens: Vec<String> = elems
            .iter()
            .filter_map(|e| match e {
                Elem::Lit(l) => Some(l.clone()),
                Elem::Slot(_) => None,
            })
            .collect();
        let text = tokens.join(" ");
        let chars = Chars::new(&text);
        // Short phrases must match exactly to execute ("para" vs "pera").
        let n = chars.all.len();
        let min_fuzzy_high = if n >= 8 {
            0.0
        } else if n >= 5 {
            0.9
        } else {
            1.01
        };
        Self {
            elems,
            text,
            chars,
            has_slots,
            action,
            question: false,
            builtin,
            min_fuzzy_high,
        }
    }

    pub fn question(mut self) -> Self {
        self.question = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn has_slots(&self) -> bool {
        self.has_slots
    }

    pub fn fixed_intent(&self) -> Option<&Intent> {
        match &self.action {
            Action::Fixed(i) => Some(i),
            Action::Build(_) => None,
        }
    }

    fn high(&self, th: Thresholds, exact: bool) -> f32 {
        if exact {
            th.high
        } else {
            th.high.max(self.min_fuzzy_high)
        }
    }
}

fn slot_name(name: &str) -> &'static str {
    // Slot names are a closed set; unknown names share one bucket.
    match name {
        "colour" => "colour",
        "fact" => "fact",
        "from" => "from",
        "to" => "to",
        "phrase" => "phrase",
        "action" => "action",
        "app" => "app",
        _ => "slot",
    }
}

/// A scored candidate.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub intent: Intent,
    pub confidence: f32,
    /// Threshold for [`crate::Resolution::Intent`] for this candidate.
    pub high: f32,
    pub exact: bool,
    pub builtin: bool,
    pub order: usize,
}

impl Candidate {
    fn better_than(&self, o: &Candidate) -> bool {
        let pass_s = self.confidence >= self.high;
        let pass_o = o.confidence >= o.high;
        (
            pass_s,
            self.confidence,
            self.exact,
            self.builtin,
            std::cmp::Reverse(self.order),
        ) > (
            pass_o,
            o.confidence,
            o.exact,
            o.builtin,
            std::cmp::Reverse(o.order),
        )
    }
}

/// Best candidate over `groups` of triggers (in order; `order` breaks ties).
pub(crate) fn best(
    n: &Normalized,
    groups: &[&[Trigger]],
    th: Thresholds,
    is_question: bool,
) -> Option<Candidate> {
    if n.tokens.is_empty() {
        return None;
    }
    let text = n.text();
    let all = || groups.iter().flat_map(|g| g.iter()).enumerate();
    // An exact slot-free match cannot be beaten (built-ins come first).
    for (order, t) in all() {
        if !t.has_slots
            && t.text == text
            && let Some(i) = t.fixed_intent()
        {
            return Some(Candidate {
                intent: i.clone(),
                confidence: 1.0,
                high: t.high(th, true),
                exact: true,
                builtin: t.builtin,
                order,
            });
        }
    }
    let utt = Chars::new(&text);
    let mut best: Option<Candidate> = None;
    for (order, t) in all() {
        let cand = if t.has_slots {
            match_slotted(n, t, th)
        } else {
            match_literal(&utt, t, th)
        };
        let Some(mut c) = cand else { continue };
        c.order = order;
        if is_question && !c.exact && !t.question {
            // A question that resembles a command is not a command.
            c.confidence = c.confidence.min(c.high - 0.01);
        }
        if best.as_ref().is_none_or(|b| c.better_than(b)) {
            best = Some(c);
        }
    }
    best
}

/// Fuzzy match of a slot-free trigger (exact matches are handled by [`best`]).
fn match_literal(utt: &Chars, t: &Trigger, th: Thresholds) -> Option<Candidate> {
    let score = phrase_score(utt, &t.chars, th.low)?;
    Some(Candidate {
        intent: t.fixed_intent()?.clone(),
        // Never 1.0 for a fuzzy match.
        confidence: score.min(0.99),
        high: t.high(th, false),
        exact: false,
        builtin: t.builtin,
        order: 0,
    })
}

fn match_slotted(n: &Normalized, t: &Trigger, th: Thresholds) -> Option<Candidate> {
    // Cheap reject: the first literal must resemble the first token.
    if let Some(Elem::Lit(first)) = t.elems.first() {
        let tok = n.tokens.first()?;
        if token_similarity(first, &tok.norm) < 0.75 {
            return None;
        }
    }
    let Action::Build(builder) = t.action else {
        return None;
    };
    let mut best: Option<Candidate> = None;
    let mut slots = Vec::new();
    let mut budget = 256usize;
    walk(
        n,
        &t.elems,
        0,
        0,
        &mut slots,
        0.0,
        0,
        &mut budget,
        &mut |slots, lit_sum, lits| {
            let lit_score = if lits == 0 {
                1.0
            } else {
                lit_sum / lits as f32
            };
            let caps = Captures {
                n,
                slots: slots.to_vec(),
            };
            let Some((intent, conf)) = builder(&caps) else {
                return;
            };
            let exact = lit_score >= 1.0;
            let high = t.high(th, exact);
            let confidence = if exact {
                conf
            } else {
                // A fuzzy template match never executes on its own: slots may be wrong.
                (conf * lit_score).min(high - 0.01)
            };
            if confidence < th.low {
                return;
            }
            let c = Candidate {
                intent,
                confidence,
                high,
                exact,
                builtin: t.builtin,
                order: 0,
            };
            if best.as_ref().is_none_or(|b| c.better_than(b)) {
                best = Some(c);
            }
        },
    );
    best
}

type Slots = Vec<(&'static str, Range<usize>)>;

#[allow(clippy::too_many_arguments)]
fn walk(
    n: &Normalized,
    elems: &[Elem],
    ei: usize,
    ti: usize,
    slots: &mut Slots,
    lit_sum: f32,
    lits: usize,
    budget: &mut usize,
    done: &mut dyn FnMut(&Slots, f32, usize),
) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let toks = &n.tokens;
    match elems.get(ei) {
        None => {
            if ti == toks.len() {
                done(slots, lit_sum, lits);
            }
        }
        Some(Elem::Lit(l)) => {
            let Some(tok) = toks.get(ti) else { return };
            let s = token_similarity(l, &tok.norm);
            if s >= 0.75 {
                walk(
                    n,
                    elems,
                    ei + 1,
                    ti + 1,
                    slots,
                    lit_sum + s,
                    lits + 1,
                    budget,
                    done,
                );
            }
        }
        Some(Elem::Slot(name)) => {
            let last = ei + 1 == elems.len();
            let min_end = ti + 1;
            if min_end > toks.len() {
                return;
            }
            let ends: Vec<usize> = if last {
                vec![toks.len()]
            } else {
                (min_end..toks.len()).collect()
            };
            for end in ends {
                slots.push((name, ti..end));
                walk(n, elems, ei + 1, end, slots, lit_sum, lits, budget, done);
                slots.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::Lang;

    fn build_app(c: &Captures<'_>) -> Option<(Intent, f32)> {
        Some((Intent::LaunchApp(c.display("app")), 0.9))
    }

    #[test]
    fn slotted_exact_and_fuzzy() {
        let t = Trigger::new("abre {app}", Action::Build(build_app), true);
        let th = Thresholds::default();
        let n = Normalized::parse("Abre Firefox", Lang::Es);
        let c = best(&n, &[std::slice::from_ref(&t)], th, false);
        let Some(c) = c else { panic!("no match") };
        assert_eq!(c.intent, Intent::LaunchApp("Firefox".into()));
        assert!(c.exact && c.confidence >= c.high);

        let n = Normalized::parse("abra firefox", Lang::Es);
        let c = best(&n, &[std::slice::from_ref(&t)], th, false);
        let Some(c) = c else { panic!("no fuzzy match") };
        assert!(!c.exact && c.confidence < c.high);
    }

    #[test]
    fn short_literal_needs_exact() {
        let t = Trigger::new("para", Action::Fixed(Intent::StopTalking), true);
        let th = Thresholds::default();
        let n = Normalized::parse("pera", Lang::Es);
        let c = best(&n, &[std::slice::from_ref(&t)], th, false);
        assert!(c.is_none_or(|c| c.confidence < c.high));
    }

    #[test]
    fn thresholds_are_clamped() {
        let t = Thresholds {
            high: 0.1,
            low: f32::NAN,
        }
        .sanitized();
        assert!((t.high - FLOORS.high).abs() < f32::EPSILON);
        assert!((t.low - 0.6).abs() < f32::EPSILON);
    }
}
