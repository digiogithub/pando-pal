//! Pando Pal fast memory (`docs/proposal.md` §3.6, `docs/m2-design.md`).
//!
//! - SQLite store (`rusqlite`, bundled) with `user_version` migrations: `facts`,
//!   `shortcuts`, `utterances` (rolling log, can be disabled).
//! - Normaliser (lowercase, no accents/punctuation, numbers spelt out by the `speech`
//!   crate, alias expansion from `facts`).
//! - Local intent matcher: exact triggers → fuzzy (token Dice + edit distance, per-trigger
//!   thresholds) → [`Resolution`]. Built-ins in Spanish (primary) and English.
//! - Explicit learning (facts, aliases, shortcuts) and repetition counting.
//! - Desktop-entry lookup for app launches ([`find_desktop_entry`]).
//!
//! Nothing in this crate executes a command or launches a process (Q8).

mod builtins;
mod desktop;
mod facts;
mod fuzzy;
mod intent;
mod matcher;
mod normalize;
mod store;

use std::path::Path;

use rusqlite::Connection;

pub use desktop::{DesktopEntry, find_desktop_entry, find_desktop_entry_in, xdg_application_dirs};
pub use intent::{Intent, PALETTES, Resolution, ShortcutAction, canonical_colour};
pub use matcher::{FLOORS, Thresholds};
pub use normalize::{Lang, normalize};
pub use store::{
    ClearScope, Export, Fact, FactKind, FactSource, ForgetOutcome, ImportReport, NewFact, Shortcut,
    ShortcutSuggestion,
};

use matcher::{Action, Candidate, Trigger};
use normalize::Normalized;

/// Errors of the memory store.
#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("empty {0}")]
    Empty(&'static str),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("database schema version {0} is newer than this build supports ({1})")]
    SchemaTooNew(i64, i64),
}

pub type Result<T> = std::result::Result<T, MemoryError>;

/// Options of a [`Memory`].
#[derive(Debug, Clone)]
pub struct MemoryOptions {
    /// Language of numbers spelt out by the normaliser (default Spanish).
    pub lang: Lang,
    /// Keep the utterance log used for learning (default `true`).
    pub log_utterances: bool,
    /// Days the utterance log is kept (default 30).
    pub retention_days: u32,
    /// Matcher thresholds (sanitised on open).
    pub thresholds: Thresholds,
}

impl Default for MemoryOptions {
    fn default() -> Self {
        Self {
            lang: Lang::Es,
            log_utterances: true,
            retention_days: 30,
            thresholds: Thresholds::default(),
        }
    }
}

/// The fast memory. `Send`, not `Sync`: share it behind a mutex.
#[derive(Debug)]
pub struct Memory {
    conn: Connection,
    opts: MemoryOptions,
    /// Enabled user shortcuts as slot-free triggers (cache, rebuilt on writes).
    user: Vec<Trigger>,
    /// Alias facts: (normalised key tokens, value).
    aliases: Vec<(Vec<String>, String)>,
    /// Optional catalogue of launchable app names (normalised): unknown apps → Unsure.
    known_apps: Option<Vec<String>>,
}

impl Memory {
    /// Open (or create) the database at `path` with default options.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, MemoryOptions::default())
    }

    /// Open (or create) the database at `path`. Parent directories must exist.
    pub fn open_with(path: impl AsRef<Path>, opts: MemoryOptions) -> Result<Self> {
        Self::init(Connection::open(path)?, opts)
    }

    /// In-memory database (tests, or learning disabled entirely).
    pub fn open_in_memory(opts: MemoryOptions) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, opts)
    }

    fn init(conn: Connection, mut opts: MemoryOptions) -> Result<Self> {
        opts.thresholds = opts.thresholds.sanitized();
        store::migrate(&conn)?;
        let mut m = Self {
            conn,
            opts,
            user: Vec::new(),
            aliases: Vec::new(),
            known_apps: None,
        };
        m.reload()?;
        m.prune_utterances(store::now())?;
        Ok(m)
    }

    pub fn options(&self) -> &MemoryOptions {
        &self.opts
    }

    /// Pause or resume the utterance log (learning). Pausing does not clear it.
    pub fn set_logging(&mut self, enabled: bool) {
        self.opts.log_utterances = enabled;
    }

    /// Names of the apps that can be launched (e.g. desktop entry names). When set, a
    /// `LaunchApp` for an unknown name is only [`Resolution::Unsure`].
    pub fn set_known_apps<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.known_apps = Some(
            names
                .into_iter()
                .map(|s| normalize(s.as_ref(), self.opts.lang))
                .filter(|s| !s.is_empty())
                .collect(),
        );
    }

    /// Normalise as the matcher does, aliases expanded.
    pub fn normalize(&self, text: &str) -> String {
        let n = Normalized::parse(text, self.opts.lang);
        match n.expand(&self.aliases, self.opts.lang) {
            Some(e) => e.text(),
            None => n.text(),
        }
    }

    /// Resolve an utterance to a local intent. Local only, no I/O (caches in memory).
    pub fn resolve(&self, utterance: &str) -> Resolution {
        let lang = self.opts.lang;
        let th = self.opts.thresholds;
        let is_question = is_question(utterance);
        let raw = Normalized::parse(utterance, lang);
        if raw.tokens.is_empty() {
            return Resolution::None;
        }
        let stripped = raw.clone().strip_filler();
        // Filler-stripped first: on a tie it wins ("abre Firefox, porfa").
        let forms: Vec<&Normalized> = if stripped.tokens.len() == raw.tokens.len() {
            vec![&raw]
        } else {
            vec![&stripped, &raw]
        };
        let pick = |cands: &mut dyn Iterator<Item = Candidate>| {
            cands.fold(None::<Candidate>, |best, c| match best {
                Some(b) if !better(&c, &b) => Some(b),
                _ => Some(c),
            })
        };
        // 1. As spoken (learning commands must see the words before alias expansion).
        let mut best = pick(
            &mut forms
                .iter()
                .filter_map(|n| self.best_for(n, th, is_question)),
        );
        let learning = best
            .as_ref()
            .is_some_and(|b| b.intent.is_learning() && b.confidence >= b.high);
        // 2. Aliases expanded ("abre el navegador" → "abre firefox").
        if !learning {
            let expanded = pick(&mut forms.iter().filter_map(|n| {
                let e = n.expand(&self.aliases, lang)?;
                self.best_for(&e, th, is_question)
                    .filter(|c| !c.intent.is_learning())
            }));
            // Ties go to the expanded form: the alias was made on purpose.
            if let Some(c) = expanded
                && best.as_ref().is_none_or(|b| !better(b, &c))
            {
                best = Some(c);
            }
        }
        let Some(mut c) = best else {
            return Resolution::None;
        };
        if let (Intent::LaunchApp(app), Some(apps)) = (&c.intent, &self.known_apps) {
            let a = normalize(app, lang);
            if !apps.iter().any(|k| *k == a || k.split(' ').any(|w| w == a)) {
                c.confidence = c.confidence.min(c.high - 0.01);
            }
        }
        if c.confidence >= c.high {
            Resolution::Intent {
                intent: c.intent,
                confidence: c.confidence,
            }
        } else if c.confidence >= th.low {
            Resolution::Unsure {
                best: c.intent,
                confidence: c.confidence,
            }
        } else {
            Resolution::None
        }
    }

    fn best_for(&self, n: &Normalized, th: Thresholds, is_question: bool) -> Option<Candidate> {
        matcher::best(n, &[builtins::builtins(), &self.user], th, is_question)
    }

    /// Rebuild the in-memory caches from the database.
    fn reload(&mut self) -> Result<()> {
        let lang = self.opts.lang;
        self.user = self
            .list_shortcuts()?
            .into_iter()
            .filter(|s| s.enabled)
            .map(|s| Trigger::literal(&s.trigger, Action::Fixed(s.action.to_intent()), false))
            .collect();
        self.aliases = self
            .list_facts()?
            .into_iter()
            .filter(|f| f.kind == FactKind::Alias)
            .map(|f| {
                let key: Vec<String> = normalize(&f.key, lang)
                    .split(' ')
                    .filter(|w| !w.is_empty())
                    .map(str::to_string)
                    .collect();
                (key, f.value)
            })
            .filter(|(k, _)| !k.is_empty())
            .collect();
        Ok(())
    }
}

fn better(a: &Candidate, b: &Candidate) -> bool {
    let pa = a.confidence >= a.high;
    let pb = b.confidence >= b.high;
    (pa, a.confidence, a.exact, a.builtin) > (pb, b.confidence, b.exact, b.builtin)
}

/// Question marks or a leading interrogative word.
fn is_question(utterance: &str) -> bool {
    if utterance.contains(['?', '¿']) {
        return true;
    }
    let n = normalize::fold_split(utterance);
    matches!(
        n.first().map(String::as_str),
        Some(
            "como"
                | "porque"
                | "cual"
                | "cuales"
                | "donde"
                | "quien"
                | "quienes"
                | "cuanto"
                | "cuanta"
                | "cuantos"
                | "cuantas"
                | "how"
                | "why"
                | "what"
                | "whats"
                | "which"
                | "where"
                | "who"
                | "does"
                | "do"
                | "is"
                | "are"
                | "can"
                | "could"
        )
    ) || n.len() > 1 && n[0] == "por" && n[1] == "que"
}
