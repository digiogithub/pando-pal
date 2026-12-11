//! SQLite persistence: schema migrations, facts, shortcuts, utterance log, learning,
//! export/import.

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::builtins::exact_builtin;
use crate::facts::{content_tokens, tokens_match};
use crate::intent::{Intent, Resolution, ShortcutAction};
use crate::normalize::{Normalized, normalize};
use crate::{Memory, MemoryError, Result};

/// Migrations, applied in order; `PRAGMA user_version` = number applied.
const MIGRATIONS: &[&str] = &[
    // 1: initial schema
    "CREATE TABLE facts (
        id INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        source TEXT NOT NULL DEFAULT 'explicit',
        confidence REAL NOT NULL DEFAULT 1.0,
        uses INTEGER NOT NULL DEFAULT 0,
        last_used INTEGER,
        created INTEGER NOT NULL,
        UNIQUE(kind, key)
    );
    CREATE TABLE shortcuts (
        id INTEGER PRIMARY KEY,
        norm TEXT NOT NULL UNIQUE,
        phrase TEXT NOT NULL,
        action TEXT NOT NULL,
        uses INTEGER NOT NULL DEFAULT 0,
        enabled INTEGER NOT NULL DEFAULT 1,
        created INTEGER NOT NULL,
        last_used INTEGER
    );
    CREATE TABLE utterances (
        id INTEGER PRIMARY KEY,
        ts INTEGER NOT NULL,
        norm TEXT NOT NULL,
        raw TEXT NOT NULL,
        outcome TEXT NOT NULL,
        intent TEXT
    );
    CREATE INDEX utterances_ts ON utterances(ts);
    CREATE INDEX utterances_norm ON utterances(norm);",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    // In-memory databases answer "memory"; either way the mode is not an error.
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let latest = MIGRATIONS.len() as i64;
    if current > latest {
        return Err(MemoryError::SchemaTooNew(current, latest));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Kind of a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    /// `key` (as spoken) means `value`; expanded before matching.
    Alias,
    /// The user's name.
    Name,
    Preference,
    Fact,
}

impl FactKind {
    fn as_str(self) -> &'static str {
        match self {
            FactKind::Alias => "alias",
            FactKind::Name => "name",
            FactKind::Preference => "preference",
            FactKind::Fact => "fact",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "alias" => FactKind::Alias,
            "name" => FactKind::Name,
            "preference" => FactKind::Preference,
            _ => FactKind::Fact,
        }
    }
}

/// Where a fact came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactSource {
    Explicit,
    Learned,
}

impl FactSource {
    fn as_str(self) -> &'static str {
        match self {
            FactSource::Explicit => "explicit",
            FactSource::Learned => "learned",
        }
    }
    fn parse(s: &str) -> Self {
        if s == "learned" {
            FactSource::Learned
        } else {
            FactSource::Explicit
        }
    }
}

/// A stored fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    #[serde(default)]
    pub id: i64,
    pub kind: FactKind,
    /// Normalised key (fact text, alias phrase, `name` …). Unique per kind.
    pub key: String,
    /// Text as spoken / to send to Pando.
    pub value: String,
    pub source: FactSource,
    pub confidence: f32,
    #[serde(default)]
    pub uses: u32,
    #[serde(default)]
    pub last_used: Option<i64>,
    #[serde(default)]
    pub created: i64,
}

/// Input of [`Memory::add_fact`].
#[derive(Debug, Clone, PartialEq)]
pub struct NewFact {
    pub kind: FactKind,
    /// Defaults to the normalised value.
    pub key: Option<String>,
    pub value: String,
    pub source: FactSource,
    pub confidence: f32,
}

impl NewFact {
    pub fn explicit(kind: FactKind, value: impl Into<String>) -> Self {
        Self {
            kind,
            key: None,
            value: value.into(),
            source: FactSource::Explicit,
            confidence: 1.0,
        }
    }
}

/// A stored user shortcut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shortcut {
    #[serde(default)]
    pub id: i64,
    /// Trigger as spoken.
    pub phrase: String,
    /// Normalised trigger (unique).
    pub trigger: String,
    pub action: ShortcutAction,
    #[serde(default)]
    pub uses: u32,
    pub enabled: bool,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub last_used: Option<i64>,
}

/// Result of [`Memory::forget`].
#[derive(Debug, Clone, PartialEq)]
pub enum ForgetOutcome {
    Removed(Vec<Fact>),
    /// Several facts match: nothing removed; ask which one.
    Ambiguous(Vec<Fact>),
    NotFound,
}

/// What [`Memory::clear`] wipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearScope {
    All,
    Facts,
    Shortcuts,
    Utterances,
}

/// A repeated utterance that could become a shortcut (v0.2 asks the user).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShortcutSuggestion {
    /// Latest raw form.
    pub phrase: String,
    pub trigger: String,
    pub count: u32,
    pub action: ShortcutAction,
}

/// JSON export (facts and shortcuts; the utterance log is never exported).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Export {
    pub format: String,
    pub version: u32,
    pub facts: Vec<Fact>,
    pub shortcuts: Vec<Shortcut>,
}

const EXPORT_FORMAT: &str = "pando-pal-memory";
const EXPORT_VERSION: u32 = 1;

/// Counts of an import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportReport {
    pub facts: usize,
    pub shortcuts: usize,
}

fn fact_from_row(r: &Row<'_>) -> rusqlite::Result<Fact> {
    Ok(Fact {
        id: r.get(0)?,
        kind: FactKind::parse(&r.get::<_, String>(1)?),
        key: r.get(2)?,
        value: r.get(3)?,
        source: FactSource::parse(&r.get::<_, String>(4)?),
        confidence: r.get::<_, f64>(5)? as f32,
        uses: r.get(6)?,
        last_used: r.get(7)?,
        created: r.get(8)?,
    })
}

const FACT_COLS: &str = "id, kind, key, value, source, confidence, uses, last_used, created";
const SHORTCUT_COLS: &str = "id, phrase, norm, action, uses, enabled, created, last_used";

fn shortcut_from_row(r: &Row<'_>) -> rusqlite::Result<(Shortcut, String)> {
    let action: String = r.get(3)?;
    Ok((
        Shortcut {
            id: r.get(0)?,
            phrase: r.get(1)?,
            trigger: r.get(2)?,
            action: ShortcutAction::CannedPrompt(String::new()),
            uses: r.get(4)?,
            enabled: r.get(5)?,
            created: r.get(6)?,
            last_used: r.get(7)?,
        },
        action,
    ))
}

fn validate_action(a: &ShortcutAction) -> Result<()> {
    match a {
        ShortcutAction::CannedPrompt(p) if p.trim().is_empty() => Err(MemoryError::Empty("prompt")),
        ShortcutAction::LaunchApp(p) if p.trim().is_empty() => Err(MemoryError::Empty("app")),
        ShortcutAction::Builtin(i) if i.is_learning() || matches!(**i, Intent::CannedPrompt(_)) => {
            Err(MemoryError::Invalid(format!("shortcut cannot run {i:?}")))
        }
        _ => Ok(()),
    }
}

impl Memory {
    // ---------------------------------------------------------------------------- facts

    /// All facts, oldest first.
    pub fn list_facts(&self) -> Result<Vec<Fact>> {
        let mut st = self
            .conn
            .prepare_cached(&format!("SELECT {FACT_COLS} FROM facts ORDER BY id"))?;
        let rows = st.query_map([], fact_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_fact(&self, id: i64) -> Result<Option<Fact>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {FACT_COLS} FROM facts WHERE id = ?1"),
                [id],
                fact_from_row,
            )
            .optional()?)
    }

    /// Insert or replace (same kind and key) a fact.
    pub fn add_fact(&mut self, f: NewFact) -> Result<Fact> {
        let value = f.value.trim().to_string();
        if value.is_empty() {
            return Err(MemoryError::Empty("fact"));
        }
        let key = normalize(f.key.as_deref().unwrap_or(&value), self.opts.lang);
        if key.is_empty() {
            return Err(MemoryError::Empty("fact key"));
        }
        let id: i64 = self.conn.query_row(
            "INSERT INTO facts (kind, key, value, source, confidence, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(kind, key) DO UPDATE SET value = excluded.value,
                 source = excluded.source, confidence = excluded.confidence
             RETURNING id",
            params![
                f.kind.as_str(),
                key,
                value,
                f.source.as_str(),
                f64::from(f.confidence.clamp(0.0, 1.0)),
                crate::store::now()
            ],
            |r| r.get(0),
        )?;
        self.reload()?;
        self.get_fact(id)?
            .ok_or_else(|| MemoryError::Invalid("fact vanished".into()))
    }

    /// "recuerda que …": store an explicit fact. "me llamo X" / "my name is X" is stored
    /// as the single [`FactKind::Name`] fact.
    pub fn remember_fact(&mut self, text: &str) -> Result<Fact> {
        let norm = normalize(text, self.opts.lang);
        let is_name = ["me llamo ", "mi nombre es ", "my name is ", "i am called "]
            .iter()
            .any(|p| norm.starts_with(p));
        let mut f = NewFact::explicit(
            if is_name {
                FactKind::Name
            } else {
                FactKind::Fact
            },
            text,
        );
        if is_name {
            f.key = Some("name".into());
        }
        self.add_fact(f)
    }

    /// "llama X a Y" / "cuando diga X me refiero a Y".
    pub fn add_alias(&mut self, from: &str, to: &str) -> Result<Fact> {
        if normalize(from, self.opts.lang) == normalize(to, self.opts.lang) {
            return Err(MemoryError::Invalid("alias maps a phrase to itself".into()));
        }
        let mut f = NewFact::explicit(FactKind::Alias, to);
        f.key = Some(from.to_string());
        self.add_fact(f)
    }

    pub fn update_fact(&mut self, id: i64, value: &str) -> Result<bool> {
        let value = value.trim();
        if value.is_empty() {
            return Err(MemoryError::Empty("fact"));
        }
        let n = self.conn.execute(
            "UPDATE facts SET value = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        self.reload()?;
        Ok(n > 0)
    }

    pub fn delete_fact(&mut self, id: i64) -> Result<bool> {
        let n = self.conn.execute("DELETE FROM facts WHERE id = ?1", [id])?;
        self.reload()?;
        Ok(n > 0)
    }

    /// Count a use of a fact (e.g. after sending it to Pando).
    pub fn touch_fact(&mut self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE facts SET uses = uses + 1, last_used = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// "olvida que …": remove the fact with that exact text, or the single fact whose
    /// words contain every content word of `text`. Several candidates → nothing removed.
    pub fn forget(&mut self, text: &str) -> Result<ForgetOutcome> {
        let norm = normalize(text, self.opts.lang);
        if norm.is_empty() {
            return Ok(ForgetOutcome::NotFound);
        }
        let facts = self.list_facts()?;
        let mut hits: Vec<Fact> = facts
            .iter()
            .filter(|f| f.key == norm || normalize(&f.value, self.opts.lang) == norm)
            .cloned()
            .collect();
        if hits.is_empty() {
            let q = content_tokens(&norm);
            if q.is_empty() {
                return Ok(ForgetOutcome::NotFound);
            }
            hits = facts
                .into_iter()
                .filter(|f| {
                    let words: Vec<String> =
                        format!("{} {}", f.key, normalize(&f.value, self.opts.lang))
                            .split(' ')
                            .map(str::to_string)
                            .collect();
                    q.iter().all(|w| words.iter().any(|fw| tokens_match(w, fw)))
                })
                .collect();
            if hits.len() > 1 {
                return Ok(ForgetOutcome::Ambiguous(hits));
            }
        }
        if hits.is_empty() {
            return Ok(ForgetOutcome::NotFound);
        }
        let tx = self.conn.unchecked_transaction()?;
        for f in &hits {
            tx.execute("DELETE FROM facts WHERE id = ?1", [f.id])?;
        }
        tx.commit()?;
        self.reload()?;
        Ok(ForgetOutcome::Removed(hits))
    }

    // ------------------------------------------------------------------------ shortcuts

    pub fn list_shortcuts(&self) -> Result<Vec<Shortcut>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {SHORTCUT_COLS} FROM shortcuts ORDER BY id"
        ))?;
        let rows = st.query_map([], shortcut_from_row)?;
        let mut out = Vec::new();
        for r in rows {
            let (mut s, action) = r?;
            s.action = serde_json::from_str(&action)?;
            out.push(s);
        }
        Ok(out)
    }

    pub fn get_shortcut(&self, id: i64) -> Result<Option<Shortcut>> {
        Ok(self.list_shortcuts()?.into_iter().find(|s| s.id == id))
    }

    /// Add or replace (same normalised phrase) a shortcut. A phrase that is exactly a
    /// built-in trigger is refused: built-ins ("calla", "para") must stay reliable.
    pub fn add_shortcut(&mut self, phrase: &str, action: ShortcutAction) -> Result<Shortcut> {
        validate_action(&action)?;
        let trigger = Normalized::parse(phrase, self.opts.lang).text();
        if trigger.is_empty() {
            return Err(MemoryError::Empty("shortcut phrase"));
        }
        if exact_builtin(&trigger).is_some() {
            return Err(MemoryError::Conflict(format!(
                "\"{phrase}\" is a built-in command"
            )));
        }
        let id: i64 = self.conn.query_row(
            "INSERT INTO shortcuts (norm, phrase, action, created) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(norm) DO UPDATE SET phrase = excluded.phrase,
                 action = excluded.action, enabled = 1
             RETURNING id",
            params![
                trigger,
                phrase.trim(),
                serde_json::to_string(&action)?,
                now()
            ],
            |r| r.get(0),
        )?;
        self.reload()?;
        self.get_shortcut(id)?
            .ok_or_else(|| MemoryError::Invalid("shortcut vanished".into()))
    }

    pub fn set_shortcut_enabled(&mut self, id: i64, enabled: bool) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE shortcuts SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        self.reload()?;
        Ok(n > 0)
    }

    pub fn update_shortcut_action(&mut self, id: i64, action: ShortcutAction) -> Result<bool> {
        validate_action(&action)?;
        let n = self.conn.execute(
            "UPDATE shortcuts SET action = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&action)?],
        )?;
        self.reload()?;
        Ok(n > 0)
    }

    pub fn delete_shortcut(&mut self, id: i64) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM shortcuts WHERE id = ?1", [id])?;
        self.reload()?;
        Ok(n > 0)
    }

    /// Apply a learning intent ([`Intent::is_learning`]); other intents are ignored
    /// (`Ok(false)`). `ForgetFact` uses [`Memory::forget`] and returns whether anything
    /// was removed.
    pub fn apply_learning(&mut self, intent: &Intent) -> Result<bool> {
        match intent {
            Intent::RememberFact(t) => self.remember_fact(t).map(|_| true),
            Intent::ForgetFact(t) => Ok(matches!(self.forget(t)?, ForgetOutcome::Removed(_))),
            Intent::Alias { from, to } => self.add_alias(from, to).map(|_| true),
            Intent::Shortcut { phrase, action } => {
                self.add_shortcut(phrase, action.clone()).map(|_| true)
            }
            _ => Ok(false),
        }
    }

    // ----------------------------------------------------------------------- utterances

    /// Log an utterance and its resolution (no-op when logging is paused) and count a use
    /// of the user shortcut it triggered exactly.
    pub fn log_utterance(&mut self, utterance: &str, resolution: &Resolution) -> Result<()> {
        self.log_utterance_at(utterance, resolution, now())
    }

    /// [`Memory::log_utterance`] at a given unix time (seconds).
    pub fn log_utterance_at(
        &mut self,
        utterance: &str,
        resolution: &Resolution,
        ts: i64,
    ) -> Result<()> {
        let norm = Normalized::parse(utterance, self.opts.lang)
            .strip_filler()
            .text();
        if norm.is_empty() {
            return Ok(());
        }
        if let Resolution::Intent { .. } = resolution {
            self.conn.execute(
                "UPDATE shortcuts SET uses = uses + 1, last_used = ?2 WHERE norm = ?1 AND enabled = 1",
                params![norm, ts],
            )?;
        }
        if !self.opts.log_utterances {
            return Ok(());
        }
        let (outcome, intent) = match resolution {
            Resolution::Intent { intent, .. } => ("intent", Some(serde_json::to_string(intent)?)),
            Resolution::Unsure { best, .. } => ("unsure", Some(serde_json::to_string(best)?)),
            Resolution::None => ("none", None),
        };
        self.conn.execute(
            "INSERT INTO utterances (ts, norm, raw, outcome, intent) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, norm, utterance.trim(), outcome, intent],
        )?;
        self.prune_utterances(ts)?;
        Ok(())
    }

    /// Drop log entries older than the retention window, relative to `now`.
    pub fn prune_utterances(&mut self, now: i64) -> Result<usize> {
        let cutoff = now - i64::from(self.opts.retention_days) * 86_400;
        Ok(self
            .conn
            .execute("DELETE FROM utterances WHERE ts < ?1", [cutoff])?)
    }

    /// Number of logged utterances.
    pub fn utterance_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM utterances", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Utterances repeated at least `min_count` times with the same resolution that did
    /// not resolve confidently (sent to Pando or unsure) and are not shortcuts yet.
    /// v0.1 only reports them; v0.2 asks "¿lo guardo como atajo?".
    pub fn suggest_shortcuts(&self, min_count: u32) -> Result<Vec<ShortcutSuggestion>> {
        let mut st = self.conn.prepare_cached(
            "SELECT u.norm, u.outcome, u.intent, COUNT(*) AS n,
                    (SELECT raw FROM utterances l WHERE l.norm = u.norm ORDER BY l.id DESC LIMIT 1)
             FROM utterances u
             WHERE u.outcome IN ('none', 'unsure')
               AND u.norm NOT IN (SELECT norm FROM shortcuts)
             GROUP BY u.norm, u.outcome, u.intent
             HAVING n >= ?1
             ORDER BY n DESC, u.norm",
        )?;
        let rows = st.query_map([i64::from(min_count.max(1))], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (trigger, outcome, intent, count, raw) = row?;
            if exact_builtin(&trigger).is_some() {
                continue;
            }
            let action = match (outcome.as_str(), intent) {
                ("unsure", Some(j)) => match serde_json::from_str::<Intent>(&j)? {
                    Intent::LaunchApp(a) => ShortcutAction::LaunchApp(a),
                    Intent::CannedPrompt(p) => ShortcutAction::CannedPrompt(p),
                    i if i.is_learning() => continue,
                    i => ShortcutAction::Builtin(Box::new(i)),
                },
                _ => ShortcutAction::CannedPrompt(raw.clone()),
            };
            out.push(ShortcutSuggestion {
                phrase: raw,
                trigger,
                count: count as u32,
                action,
            });
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ export / clear

    pub fn export(&self) -> Result<Export> {
        Ok(Export {
            format: EXPORT_FORMAT.into(),
            version: EXPORT_VERSION,
            facts: self.list_facts()?,
            shortcuts: self.list_shortcuts()?,
        })
    }

    /// Facts and shortcuts as pretty JSON (the utterance log is not exported).
    pub fn export_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.export()?)?)
    }

    /// Merge an export: facts upserted by (kind, key), shortcuts by normalised phrase.
    /// All or nothing.
    pub fn import_json(&mut self, json: &str) -> Result<ImportReport> {
        let e: Export = serde_json::from_str(json)?;
        if e.format != EXPORT_FORMAT || e.version != EXPORT_VERSION {
            return Err(MemoryError::Invalid(format!(
                "unsupported export {} v{}",
                e.format, e.version
            )));
        }
        for s in &e.shortcuts {
            validate_action(&s.action)?;
        }
        let lang = self.opts.lang;
        let tx = self.conn.unchecked_transaction()?;
        let mut report = ImportReport::default();
        for f in &e.facts {
            let key = normalize(&f.key, lang);
            if key.is_empty() || f.value.trim().is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO facts (kind, key, value, source, confidence, uses, last_used, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(kind, key) DO UPDATE SET value = excluded.value,
                     source = excluded.source, confidence = excluded.confidence",
                params![
                    f.kind.as_str(),
                    key,
                    f.value.trim(),
                    f.source.as_str(),
                    f64::from(f.confidence.clamp(0.0, 1.0)),
                    f.uses,
                    f.last_used,
                    if f.created > 0 { f.created } else { now() }
                ],
            )?;
            report.facts += 1;
        }
        for s in &e.shortcuts {
            let trigger = Normalized::parse(&s.phrase, lang).text();
            if trigger.is_empty() || exact_builtin(&trigger).is_some() {
                continue;
            }
            tx.execute(
                "INSERT INTO shortcuts (norm, phrase, action, uses, enabled, created, last_used)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(norm) DO UPDATE SET phrase = excluded.phrase,
                     action = excluded.action, enabled = excluded.enabled",
                params![
                    trigger,
                    s.phrase.trim(),
                    serde_json::to_string(&s.action)?,
                    s.uses,
                    s.enabled,
                    if s.created > 0 { s.created } else { now() },
                    s.last_used
                ],
            )?;
            report.shortcuts += 1;
        }
        tx.commit()?;
        self.reload()?;
        Ok(report)
    }

    pub fn clear(&mut self, scope: ClearScope) -> Result<()> {
        let sql = match scope {
            ClearScope::All => "DELETE FROM facts; DELETE FROM shortcuts; DELETE FROM utterances;",
            ClearScope::Facts => "DELETE FROM facts;",
            ClearScope::Shortcuts => "DELETE FROM shortcuts;",
            ClearScope::Utterances => "DELETE FROM utterances;",
        };
        self.conn.execute_batch(sql)?;
        self.reload()
    }
}
