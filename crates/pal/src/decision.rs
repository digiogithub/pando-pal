//! System One fast path for ambiguous utterances (proposal §3.5–3.6, `docs/m2-design.md`).
//!
//! When the local matcher returns [`Resolution::Unsure`](pal_memory::Resolution), the
//! controller asks this module to classify the utterance with Pando's decision model
//! (System One: `GET /api/v1/config/decision-model` → `POST {base}/v1/systemone`). The wire
//! format, validation and typed errors come from pando-assistant's `decide` crate; the HTTP
//! round trip is a small `reqwest` transport here.
//!
//! "The model classifies, the code decides": System One only picks among a short, fixed list
//! of local intents (plus `pando` = "anything else"); slots never come from the model except
//! a palette name chosen among [`PALETTES`]. Every other slot (app name, fact text, shortcut)
//! comes from the matcher's candidate, so System One can only *confirm* such an intent.
//!
//! Fail-closed policy (the caller sends the utterance to Pando unless [`Verdict::Accept`]):
//! - `p` = the **minimum** probability over every question the intent depends on (like
//!   pando-assistant's ADR 0009); a missing or invalid probability counts as 0.
//! - floors: [`ACCEPT_FLOOR`] for reversible built-ins, [`LAUNCH_FLOOR`] for app launches,
//!   [`LEARNING_FLOOR`] for intents that write memory (remember, forget, alias, shortcut).
//! - any error (no model configured, key only in Pando, unreachable, HTTP error, malformed
//!   answer) or the hard deadline ([`DecisionSettings::timeout_ms`], config lookup
//!   included) → [`Verdict::Unavailable`].
//! - nothing here executes anything, and nothing ever reaches a shell (Q8).

use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use decide::DecisionError;
use decide::protocol::{Criterion, Question, Request, Response};
use decide::transport::{
    ClientOptions, DecisionTransport, SystemOneClient, TransportError, TransportRequest,
    TransportResponse,
};
use pal_config::DecisionSettings;
use pal_memory::{Intent, PALETTES};
use pal_pando::DecisionModelConfig;

/// Probability floor for reversible built-ins (show, hide, colour, mute …). Same value as
/// `decide`'s `FLOORS.execute`.
pub const ACCEPT_FLOOR: f64 = 0.75;
/// Floor for launching an app (opens a window; the app name comes from the matcher).
pub const LAUNCH_FLOOR: f64 = 0.85;
/// Floor for intents that write memory. Their slots always come from the matcher's
/// candidate (the exact "recuerda que …" / "cuando diga …" pattern); System One only
/// confirms them, and only at this confidence.
pub const LEARNING_FLOOR: f64 = 0.9;
/// Bounds of [`DecisionSettings::timeout_ms`].
pub const TIMEOUT_RANGE_MS: (u64, u64) = (100, 2000);
/// How long a decision-model config fetched from Pando is reused.
pub const CONFIG_TTL: Duration = Duration::from_secs(60);
/// How long a failed config lookup is remembered (Pando offline, no model).
pub const CONFIG_RETRY: Duration = Duration::from_secs(10);
/// Environment variables searched for the decision-model API key (same as pando-assistant).
pub const KEY_ENV_VARS: [&str; 2] = ["PANDO_DECISION_API_KEY", "PANDO_DECISION_MODEL_API_KEY"];
/// Deadline of the background warm-up call (loads a local model before the first turn).
pub const WARMUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Responses larger than this are refused.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// Criterion key for "not a local command".
pub const PANDO_KEY: &str = "pando";
/// Criterion key of the palette question for "none of these".
const OTHER_COLOUR: &str = "other";

/// What the controller hands to the decision task.
#[derive(Debug, Clone, PartialEq)]
pub struct DecideRequest {
    /// The utterance as transcribed.
    pub text: String,
    /// The matcher's best (unsure) intent; the source of every slot except the palette.
    pub candidate: Intent,
    /// The matcher's confidence for `candidate` (logged only).
    pub local_confidence: f32,
}

/// Why System One's answer was not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// `p` below the floor of the chosen intent.
    BelowFloor,
    /// System One chose `pando` (not a local command).
    Declined,
    /// The chosen intent needs a slot that the candidate does not carry.
    NoSlot,
}

/// The outcome of one decision.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Run `intent` locally.
    Accept {
        intent: Intent,
        /// The chosen criterion key.
        key: String,
        p: f64,
    },
    /// System One answered; the answer is not used (fail closed to Pando).
    Reject { key: String, p: f64, reason: Reject },
    /// No usable answer (fail closed to Pando). `kind`: `off`, `not_configured`, `timeout`,
    /// `unreachable`, `unauthorized`, `model_not_found`, `malformed`, `server`, …
    Unavailable { kind: String, detail: String },
}

impl Verdict {
    /// `accepted`, `below_floor`, `declined`, `no_slot`, `timeout`, `unavailable`, `error`.
    pub fn outcome(&self) -> &'static str {
        match self {
            Verdict::Accept { .. } => "accepted",
            Verdict::Reject { reason, .. } => match reason {
                Reject::BelowFloor => "below_floor",
                Reject::Declined => "declined",
                Reject::NoSlot => "no_slot",
            },
            Verdict::Unavailable { kind, .. } => match kind.as_str() {
                "timeout" => "timeout",
                "off" | "not_configured" | "unreachable" | "offline" => "unavailable",
                _ => "error",
            },
        }
    }
}

/// A decision and how long it took.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionResult {
    pub verdict: Verdict,
    /// Wall clock of the whole decision (config lookup included).
    pub ms: u64,
    /// Model that answered (or would have).
    pub model: Option<String>,
}

impl DecisionResult {
    /// One-line summary for logs and `pal status`.
    pub fn summary(&self) -> String {
        match &self.verdict {
            Verdict::Accept { key, p, .. } | Verdict::Reject { key, p, .. } => {
                format!("{} {key} p={p:.2} {} ms", self.verdict.outcome(), self.ms)
            }
            Verdict::Unavailable { kind, .. } => format!("{kind} {} ms", self.ms),
        }
    }
}

/// A secret that never prints.
#[derive(Clone)]
struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Where and how to call System One.
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// Full URL of `/v1/systemone`.
    pub url: String,
    pub model: String,
    key: Option<Secret>,
    /// Send Ollama's `keep_alive` (local providers only).
    pub local: bool,
}

/// Builds the endpoint from Pal's settings and Pando's config. `Err` explains why System One
/// cannot be used (shown in `pal status`).
///
/// - `base_url` set in Pal's settings: that URL (treated as a local Ollama), model from the
///   settings or Pando; no Pando config needed when both are set.
/// - otherwise Pando's `effectiveBaseURL` and model. Pando never returns the API key: a
///   remote provider whose key is set in Pando works only when the key is also in
///   `PANDO_DECISION_API_KEY` (or `PANDO_DECISION_MODEL_API_KEY`); otherwise `Err`.
pub fn resolve_endpoint(
    settings: &DecisionSettings,
    pando: Option<&DecisionModelConfig>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Endpoint, String> {
    let nonempty = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    let key = KEY_ENV_VARS
        .iter()
        .find_map(|n| env(n))
        .and_then(|k| nonempty(&k))
        .map(Secret);
    let pando_model = pando.and_then(|c| nonempty(&c.router.model));
    if let Some(base) = settings.base_url.as_deref().and_then(nonempty) {
        let model = settings
            .model
            .as_deref()
            .and_then(nonempty)
            .or(pando_model)
            .ok_or("no decision model: set [decision] model or configure one in Pando")?;
        return Ok(Endpoint {
            url: format!("{}/v1/systemone", base.trim_end_matches('/')),
            model,
            key,
            local: true,
        });
    }
    let cfg = pando.ok_or("Pando's decision-model config is not available")?;
    let r = &cfg.router;
    let model = settings
        .model
        .as_deref()
        .and_then(nonempty)
        .or(pando_model)
        .ok_or("Pando has no decision model configured")?;
    let base = nonempty(&r.effective_base_url)
        .or_else(|| nonempty(&r.base_url))
        .ok_or("Pando's decision model has no base URL")?;
    let provider = r.provider.trim().to_ascii_lowercase();
    let local = provider.is_empty() || provider == "ollama";
    if !local && r.api_key_set && key.is_none() {
        return Err(format!(
            "the {provider} decision model's API key is only stored in Pando ({}); set \
             PANDO_DECISION_API_KEY, or [decision] base_url for a local Ollama",
            r.api_key_masked
        ));
    }
    Ok(Endpoint {
        url: format!("{}/v1/systemone", base.trim_end_matches('/')),
        model,
        key,
        local,
    })
}

/// `reqwest` transport for `POST {base}/v1/systemone` (no retries, no redirects).
#[derive(Debug, Clone)]
struct HttpTransport {
    http: reqwest::Client,
    url: String,
    key: Option<Secret>,
}

fn describe(err: reqwest::Error) -> String {
    let kind = if err.is_connect() {
        "connection refused or unreachable"
    } else if err.is_body() || err.is_decode() {
        "bad response body"
    } else {
        "request failed"
    };
    // `without_url` keeps credentials embedded in a URL out of the text.
    format!("{kind}: {}", err.without_url())
}

impl DecisionTransport for HttpTransport {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        let mut req = self
            .http
            .post(&self.url)
            .timeout(request.timeout)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(request.body);
        if let Some(Secret(key)) = &self.key {
            req = req.bearer_auth(key);
        }
        let mut resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                TransportError::Timeout
            } else {
                TransportError::Unreachable(describe(e))
            }
        })?;
        let status = resp.status().as_u16();
        let mut body = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                        return Err(TransportError::Unreachable(
                            "response larger than 1 MiB".to_owned(),
                        ));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) if e.is_timeout() => return Err(TransportError::Timeout),
                Err(e) => return Err(TransportError::Unreachable(describe(e))),
            }
        }
        Ok(TransportResponse { status, body })
    }
}

// --- schema -------------------------------------------------------------------------------

/// Built-in intents System One may pick, in the order shown to the model. None needs a slot.
const BUILTINS: &[(&str, &str)] = &[
    ("show", "show yourself, come back (sal, aparece, muéstrate)"),
    ("hide", "hide, go away for now (escóndete, vete)"),
    ("sleep", "go to sleep, rest (duérmete, a dormir)"),
    (
        "colour",
        "change your colour (ponte de color …, cambia de color)",
    ),
    ("stop", "stop talking right now (para, calla, basta)"),
    (
        "repeat",
        "repeat what you just said (repite, ¿qué has dicho?)",
    ),
    ("mute", "stop speaking answers aloud (silencio, no hables)"),
    ("unmute", "speak answers aloud again (vuelve a hablar)"),
    ("time", "tell the current time (¿qué hora es?)"),
    (
        "new_conversation",
        "start a new conversation with Pando (olvida esta conversación)",
    ),
];

const INSTRUCTIONS: &str = "The utterance was spoken to Pal, a small desktop companion, and \
transcribed by speech recognition (it may contain typos or split words). Pick the command it \
asks for. Pick `pando` when it is not clearly one of these commands: questions, requests for \
the assistant, chit-chat.";

const COLOUR_INSTRUCTIONS: &str = "Which colour does the utterance ask for? Pick `other` when \
it names none of these.";

/// Criterion key of an intent.
pub fn intent_key(i: &Intent) -> &'static str {
    match i {
        Intent::Show => "show",
        Intent::Hide => "hide",
        Intent::Sleep => "sleep",
        Intent::SetColour(_) => "colour",
        Intent::StopTalking => "stop",
        Intent::Repeat => "repeat",
        Intent::Mute(true) => "mute",
        Intent::Mute(false) => "unmute",
        Intent::Time => "time",
        Intent::NewConversation => "new_conversation",
        Intent::LaunchApp(_) => "launch",
        Intent::RememberFact(_) => "remember",
        Intent::ForgetFact(_) => "forget",
        Intent::Alias { .. } => "alias",
        Intent::Shortcut { .. } => "shortcut",
        Intent::CannedPrompt(_) => "canned_prompt",
    }
}

/// Description of a slot-carrying candidate (its slot is shown, never invented).
fn candidate_description(i: &Intent) -> String {
    match i {
        Intent::LaunchApp(app) => format!("open the application \"{app}\" (abre …)"),
        Intent::RememberFact(f) => format!("remember this fact: \"{f}\" (recuerda que …)"),
        Intent::ForgetFact(f) => format!("forget what Pal remembers about \"{f}\" (olvida …)"),
        Intent::Alias { from, to } => {
            format!("learn that \"{from}\" means \"{to}\" (cuando diga … me refiero a …)")
        }
        Intent::Shortcut { phrase, .. } => {
            format!("save a shortcut for the phrase \"{phrase}\" (cuando diga … haz …)")
        }
        Intent::CannedPrompt(_) => "run the user's saved shortcut for this phrase".to_owned(),
        other => intent_key(other).to_owned(),
    }
}

/// The System One questions for `req`: `intent` (built-ins, the candidate when it carries a
/// slot, `pando` last) and, when the candidate is a colour change, `colour` (palettes +
/// `other`).
pub fn build_questions(req: &DecideRequest) -> Vec<(String, Question)> {
    let mut criteria: Vec<Criterion> = BUILTINS
        .iter()
        .map(|(k, d)| Criterion::new(*k, *d))
        .collect();
    let key = intent_key(&req.candidate);
    if !criteria.iter().any(|c| c.key == key) {
        criteria.push(Criterion::new(key, candidate_description(&req.candidate)));
    }
    criteria.push(Criterion::new(
        PANDO_KEY,
        "anything else: a question or a request for the assistant Pando",
    ));
    let mut qs = vec![(
        "intent".to_owned(),
        Question::choice(INSTRUCTIONS, criteria),
    )];
    if matches!(req.candidate, Intent::SetColour(_)) {
        let mut c: Vec<Criterion> = PALETTES.iter().map(|p| Criterion::new(*p, "")).collect();
        c.push(Criterion::new(OTHER_COLOUR, "none of these colours"));
        qs.push((
            "colour".to_owned(),
            Question::choice(COLOUR_INSTRUCTIONS, c),
        ));
    }
    qs
}

/// The `state` string: a small JSON object with the utterance.
pub fn build_state(req: &DecideRequest) -> String {
    serde_json::json!({ "utterance": req.text, "language": "es" }).to_string()
}

/// Floor of an intent (see the module docs).
pub fn floor_for(i: &Intent) -> f64 {
    if i.is_learning() {
        LEARNING_FLOOR
    } else if matches!(i, Intent::LaunchApp(_)) {
        LAUNCH_FLOOR
    } else {
        ACCEPT_FLOOR
    }
}

/// Applies the fail-closed policy to a checked answer.
pub fn interpret(req: &DecideRequest, resp: &Response) -> Verdict {
    let p_of = |name: &str| {
        resp.answers
            .get(name)
            .and_then(decide::protocol::Answer::p_top)
            .unwrap_or(0.0)
    };
    let Some(key) = resp.answers.get("intent").and_then(|a| a.choice.clone()) else {
        return Verdict::Unavailable {
            kind: "malformed".to_owned(),
            detail: "no intent answer".to_owned(),
        };
    };
    let mut p = p_of("intent");
    let intent = match key.as_str() {
        PANDO_KEY => {
            return Verdict::Reject {
                key,
                p,
                reason: Reject::Declined,
            };
        }
        "show" => Some(Intent::Show),
        "hide" => Some(Intent::Hide),
        "sleep" => Some(Intent::Sleep),
        "stop" => Some(Intent::StopTalking),
        "repeat" => Some(Intent::Repeat),
        "mute" => Some(Intent::Mute(true)),
        "unmute" => Some(Intent::Mute(false)),
        "time" => Some(Intent::Time),
        "new_conversation" => Some(Intent::NewConversation),
        "colour" => {
            let colour = resp.answers.get("colour").and_then(|a| a.choice.as_deref());
            p = p.min(p_of("colour"));
            colour
                .filter(|c| PALETTES.contains(c))
                .map(|c| Intent::SetColour(c.to_owned()))
        }
        k if k == intent_key(&req.candidate) => Some(req.candidate.clone()),
        _ => None,
    };
    let Some(intent) = intent else {
        return Verdict::Reject {
            key,
            p,
            reason: Reject::NoSlot,
        };
    };
    if p < floor_for(&intent) {
        return Verdict::Reject {
            key,
            p,
            reason: Reject::BelowFloor,
        };
    }
    Verdict::Accept { intent, key, p }
}

fn unavailable(kind: &str, detail: impl Into<String>) -> Verdict {
    Verdict::Unavailable {
        kind: kind.to_owned(),
        detail: detail.into(),
    }
}

fn from_error(e: &DecisionError) -> Verdict {
    unavailable(e.kind(), e.to_string())
}

// --- decider ------------------------------------------------------------------------------

#[derive(Debug)]
struct Cached {
    at: Instant,
    endpoint: Result<Endpoint, String>,
}

/// Runs decisions; shared by the Pando task (cheap to call concurrently).
#[derive(Debug)]
pub struct Decider {
    settings: DecisionSettings,
    timeout: Duration,
    http: Result<reqwest::Client, String>,
    cache: Mutex<Option<Cached>>,
    env: fn(&str) -> Option<String>,
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl Decider {
    /// A decider for `settings` (the API key is read from the process environment).
    pub fn new(settings: DecisionSettings) -> Self {
        Self::with_env(settings, process_env)
    }

    fn with_env(settings: DecisionSettings, env: fn(&str) -> Option<String>) -> Self {
        let (lo, hi) = TIMEOUT_RANGE_MS;
        let timeout = Duration::from_millis(settings.timeout_ms.clamp(lo, hi));
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(timeout)
            .build()
            .map_err(|e| format!("http client: {}", e.without_url()));
        Self {
            settings,
            timeout,
            http,
            cache: Mutex::new(None),
            env,
        }
    }

    /// The hard deadline of one decision.
    #[cfg(test)]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    /// Both overrides are set: Pando's config is not needed.
    fn standalone(&self) -> bool {
        let set = |o: &Option<String>| o.as_deref().is_some_and(|s| !s.trim().is_empty());
        set(&self.settings.base_url) && set(&self.settings.model)
    }

    fn cached(&self) -> Option<Result<Endpoint, String>> {
        let g = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let c = g.as_ref()?;
        let ttl = if c.endpoint.is_ok() {
            CONFIG_TTL
        } else {
            CONFIG_RETRY
        };
        (c.at.elapsed() < ttl).then(|| c.endpoint.clone())
    }

    fn store(&self, endpoint: Result<Endpoint, String>) {
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(Cached {
            at: Instant::now(),
            endpoint,
        });
    }

    /// Forgets the cached endpoint (the next decision fetches Pando's config again).
    pub fn invalidate(&self) {
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The endpoint, from the cache or by calling `fetch` (Pando's config).
    async fn endpoint<F, Fut>(&self, fetch: F) -> Result<Endpoint, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<DecisionModelConfig, String>>,
    {
        if let Some(e) = self.cached() {
            return e;
        }
        let cfg = if self.standalone() {
            None
        } else {
            match fetch().await {
                Ok(c) => Some(c),
                Err(e) => {
                    let e = format!("Pando's decision-model config: {e}");
                    self.store(Err(e.clone()));
                    return Err(e);
                }
            }
        };
        let ep = resolve_endpoint(&self.settings, cfg.as_ref(), self.env);
        self.store(ep.clone());
        ep
    }

    /// Fetches the endpoint now (daemon start) and returns the status label.
    pub async fn refresh<F, Fut>(&self, fetch: F) -> String
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<DecisionModelConfig, String>>,
    {
        if !self.settings.enabled {
            return "off (disabled in config)".to_owned();
        }
        self.invalidate();
        match tokio::time::timeout(Duration::from_secs(3), self.endpoint(fetch)).await {
            Ok(Ok(ep)) => format!("ready ({})", ep.model),
            Ok(Err(e)) => format!("unavailable: {e}"),
            Err(_) => "unavailable: Pando did not answer".to_owned(),
        }
    }

    /// One throw-away call so a local model is loaded before the first real turn. Returns
    /// the latency, or why it failed.
    pub async fn warm_up(&self) -> Result<Duration, String> {
        let Some(Ok(ep)) = self.cached() else {
            return Err("no endpoint".to_owned());
        };
        let client = self.client(&ep, WARMUP_TIMEOUT)?;
        let req = DecideRequest {
            text: "hola".to_owned(),
            candidate: Intent::Show,
            local_confidence: 0.0,
        };
        let request = client.request(build_state(&req), build_questions(&req));
        client
            .decide(&request)
            .await
            .map(|t| t.latency)
            .map_err(|e| e.to_string())
    }

    fn client(
        &self,
        ep: &Endpoint,
        timeout: Duration,
    ) -> Result<SystemOneClient<HttpTransport>, String> {
        let http = self.http.clone()?;
        let mut opts = ClientOptions::new(ep.model.clone());
        opts.timeout = timeout;
        if !ep.local {
            opts.keep_alive = None;
        }
        Ok(SystemOneClient::new(
            HttpTransport {
                http,
                url: ep.url.clone(),
                key: ep.key.clone(),
            },
            opts,
        ))
    }

    /// Classifies `req` within the hard deadline. Never fails: every problem is a
    /// [`Verdict::Unavailable`]. `fetch` returns Pando's decision-model config (called only
    /// when the cached one expired).
    pub async fn decide<F, Fut>(&self, req: &DecideRequest, fetch: F) -> DecisionResult
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<DecisionModelConfig, String>>,
    {
        let started = Instant::now();
        let done = |verdict: Verdict, model: Option<String>| DecisionResult {
            verdict,
            ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            model,
        };
        if !self.settings.enabled {
            return done(unavailable("off", "disabled in config"), None);
        }
        let deadline = self.timeout;
        let work = async {
            let ep = match self.endpoint(fetch).await {
                Ok(ep) => ep,
                Err(e) => return (unavailable("not_configured", e), None),
            };
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return (
                    unavailable("timeout", "deadline spent fetching the config"),
                    None,
                );
            }
            let model = Some(ep.model.clone());
            let client = match self.client(&ep, remaining) {
                Ok(c) => c,
                Err(e) => return (unavailable("unreachable", e), model),
            };
            let request: Request = client.request(build_state(req), build_questions(req));
            match client.decide(&request).await {
                Ok(t) => (interpret(req, &t.value), model),
                Err(e) => (from_error(&e), model),
            }
        };
        match tokio::time::timeout(deadline, work).await {
            Ok((verdict, model)) => done(verdict, model),
            Err(_) => done(
                unavailable("timeout", format!("no answer within {deadline:?}")),
                None,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pal_memory::ShortcutAction;
    use pal_pando::DecisionRouter;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// What the mock System One server answers.
    #[derive(Clone)]
    enum Reply {
        /// 200 with an Ollama-shaped body picking `(question, choice, p)`.
        Pick(Vec<(&'static str, &'static str, f64)>),
        /// Raw status and body.
        Raw(u16, String),
    }

    /// Builds the Ollama answer for `req`: the chosen key gets `p`, the rest share `1 - p`
    /// (the shape of a real Ollama 1.x `/v1/systemone` answer).
    fn ollama_body(req: &serde_json::Value, picks: &[(&str, &str, f64)]) -> String {
        let mut answers = serde_json::Map::new();
        for (name, choice, p) in picks {
            let keys: Vec<String> = req["questions"][*name]["criteria"]
                .as_object()
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            let rest = (1.0 - p) / (keys.len().saturating_sub(1).max(1)) as f64;
            let probs: serde_json::Map<_, _> = keys
                .iter()
                .map(|k| {
                    let v = if k == choice { *p } else { rest };
                    (k.clone(), serde_json::json!(v))
                })
                .collect();
            answers.insert(
                (*name).to_owned(),
                serde_json::json!({"type":"choice","choice":choice,"probabilities":probs,"confidence":p}),
            );
        }
        serde_json::json!({"model":"tev1:0.8b","answers":answers,"usage":{"input_tokens":155,"output_tokens":1}})
            .to_string()
    }

    /// One-connection HTTP server; returns its base URL and a handle yielding the request
    /// body it received.
    async fn serve(
        reply: Reply,
        delay: Duration,
    ) -> R<(String, tokio::task::JoinHandle<Option<serde_json::Value>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let h = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.ok()?;
            let mut got = Vec::new();
            let mut buf = vec![0u8; 16 * 1024];
            let body = loop {
                let n = s.read(&mut buf).await.ok()?;
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if got.len() >= i + 4 + len {
                        break got[i + 4..i + 4 + len].to_vec();
                    }
                }
                if n == 0 {
                    return None;
                }
            };
            let req: serde_json::Value = serde_json::from_slice(&body).ok()?;
            tokio::time::sleep(delay).await;
            let (status, out) = match &reply {
                Reply::Pick(p) => (200, ollama_body(&req, p)),
                Reply::Raw(s, b) => (*s, b.clone()),
            };
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                out.len()
            );
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
            Some(req)
        });
        Ok((format!("http://{addr}"), h))
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn pando_cfg(base: &str, provider: &str, key_set: bool) -> DecisionModelConfig {
        DecisionModelConfig {
            router: DecisionRouter {
                provider: provider.to_owned(),
                base_url: base.to_owned(),
                effective_base_url: base.to_owned(),
                model: "tev1:0.8b".to_owned(),
                api_key_set: key_set,
                api_key_masked: if key_set {
                    "••••abcd".into()
                } else {
                    String::new()
                },
            },
            ..DecisionModelConfig::default()
        }
    }

    fn decider(timeout_ms: u64) -> Decider {
        Decider::with_env(
            DecisionSettings {
                timeout_ms,
                ..DecisionSettings::default()
            },
            no_env,
        )
    }

    fn colour_req() -> DecideRequest {
        DecideRequest {
            text: "ponte de colro menta".to_owned(),
            candidate: Intent::SetColour("menta".to_owned()),
            local_confidence: 0.7,
        }
    }

    async fn run(d: &Decider, base: &str, req: &DecideRequest) -> DecisionResult {
        let cfg = pando_cfg(base, "ollama", false);
        d.decide(req, || async move { Ok(cfg) }).await
    }

    #[tokio::test]
    async fn accept_sends_the_real_wire_format() -> R {
        let (base, server) = serve(
            Reply::Pick(vec![("intent", "colour", 0.93), ("colour", "menta", 0.97)]),
            Duration::ZERO,
        )
        .await?;
        let d = decider(600);
        let r = run(&d, &base, &colour_req()).await;
        assert_eq!(
            r.verdict,
            Verdict::Accept {
                intent: Intent::SetColour("menta".into()),
                key: "colour".into(),
                p: 0.93,
            },
            "{r:?}"
        );
        assert_eq!(r.verdict.outcome(), "accepted");
        assert_eq!(r.model.as_deref(), Some("tev1:0.8b"));
        let body = server.await?.ok_or("no request")?;
        assert_eq!(body["model"], "tev1:0.8b");
        assert_eq!(body["keep_alive"], "30m");
        let state: serde_json::Value =
            serde_json::from_str(body["state"].as_str().ok_or("state")?)?;
        assert_eq!(state["utterance"], "ponte de colro menta");
        let intent = &body["questions"]["intent"];
        assert_eq!(intent["type"], "choice");
        let keys: Vec<&String> = intent["criteria"]
            .as_object()
            .ok_or("criteria")?
            .keys()
            .collect();
        // Ordered criteria, `pando` last; no slot-carrying extra for a colour candidate.
        assert_eq!(keys.first().map(|k| k.as_str()), Some("show"));
        assert_eq!(keys.last().map(|k| k.as_str()), Some(PANDO_KEY));
        assert_eq!(keys.len(), BUILTINS.len() + 1);
        let colours = body["questions"]["colour"]["criteria"]
            .as_object()
            .ok_or("colour criteria")?;
        assert_eq!(colours.len(), PALETTES.len() + 1);
        Ok(())
    }

    #[tokio::test]
    async fn below_floor_and_min_over_questions() -> R {
        // p(intent) is high but p(colour) is not: the minimum decides (ADR 0009).
        let (base, _s) = serve(
            Reply::Pick(vec![("intent", "colour", 0.95), ("colour", "menta", 0.55)]),
            Duration::ZERO,
        )
        .await?;
        let r = run(&decider(600), &base, &colour_req()).await;
        assert!(
            matches!(r.verdict, Verdict::Reject { reason: Reject::BelowFloor, p, .. } if (p - 0.55).abs() < 1e-9),
            "{r:?}"
        );
        assert_eq!(r.verdict.outcome(), "below_floor");

        let (base, _s) = serve(Reply::Pick(vec![("intent", "hide", 0.6)]), Duration::ZERO).await?;
        let req = DecideRequest {
            text: "esconde te".into(),
            candidate: Intent::Hide,
            local_confidence: 0.7,
        };
        let r = run(&decider(600), &base, &req).await;
        assert_eq!(r.verdict.outcome(), "below_floor", "{r:?}");
        Ok(())
    }

    #[tokio::test]
    async fn declined_goes_to_pando() -> R {
        let (base, _s) =
            serve(Reply::Pick(vec![("intent", "pando", 0.99)]), Duration::ZERO).await?;
        let req = DecideRequest {
            text: "esconde te el sol detrás de las nubes".into(),
            candidate: Intent::Hide,
            local_confidence: 0.62,
        };
        let r = run(&decider(600), &base, &req).await;
        assert_eq!(r.verdict.outcome(), "declined", "{r:?}");
        Ok(())
    }

    #[tokio::test]
    async fn timeout_is_a_hard_deadline() -> R {
        let (base, _s) = serve(
            Reply::Pick(vec![("intent", "hide", 0.99)]),
            Duration::from_millis(1500),
        )
        .await?;
        let d = decider(150);
        let r = run(&d, &base, &colour_req()).await;
        assert_eq!(r.verdict.outcome(), "timeout", "{r:?}");
        assert!(r.ms < 1000, "{} ms", r.ms);
        Ok(())
    }

    #[tokio::test]
    async fn malformed_answers_fail_closed() -> R {
        for (status, body) in [
            (200, "not json".to_owned()),
            // A choice that is not among the criteria.
            (
                200,
                r#"{"model":"tev1:0.8b","answers":{"intent":{"type":"choice","choice":"rm_rf","probabilities":{"rm_rf":1.0}}}}"#.to_owned(),
            ),
            // The colour question is missing.
            (
                200,
                r#"{"model":"tev1:0.8b","answers":{"intent":{"type":"choice","choice":"colour","probabilities":{"colour":0.99}}}}"#.to_owned(),
            ),
            (500, r#"{"error":"boom"}"#.to_owned()),
            (404, r#"{"error":"model \"tev1:0.8b\" not found"}"#.to_owned()),
        ] {
            let (base, _s) = serve(Reply::Raw(status, body.clone()), Duration::ZERO).await?;
            let r = run(&decider(600), &base, &colour_req()).await;
            assert!(
                matches!(r.verdict, Verdict::Unavailable { .. }),
                "{status} {body}: {r:?}"
            );
            assert_eq!(r.verdict.outcome(), "error", "{status} {body}: {r:?}");
        }
        // Probabilities outside [0, 1] count as 0.
        let (base, _s) = serve(
            Reply::Raw(
                200,
                r#"{"answers":{"intent":{"choice":"hide","probabilities":{"hide":7.0}}}}"#.into(),
            ),
            Duration::ZERO,
        )
        .await?;
        let req = DecideRequest {
            text: "esconde te".into(),
            candidate: Intent::Hide,
            local_confidence: 0.7,
        };
        let r = run(&decider(600), &base, &req).await;
        assert_eq!(r.verdict.outcome(), "below_floor", "{r:?}");
        Ok(())
    }

    #[tokio::test]
    async fn unreachable_and_unconfigured_fail_closed() -> R {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        drop(listener);
        let r = run(&decider(600), &base, &colour_req()).await;
        assert_eq!(r.verdict.outcome(), "unavailable", "{r:?}");

        let d = decider(600);
        let r = d
            .decide(&colour_req(), || async {
                Err::<DecisionModelConfig, _>("pando is offline".to_owned())
            })
            .await;
        assert!(
            matches!(&r.verdict, Verdict::Unavailable { kind, .. } if kind == "not_configured"),
            "{r:?}"
        );
        // The failure is cached: no second fetch within CONFIG_RETRY.
        let fetched = Arc::new(Mutex::new(0));
        let f = fetched.clone();
        let _ = d
            .decide(&colour_req(), || async move {
                *f.lock().unwrap_or_else(PoisonError::into_inner) += 1;
                Ok(DecisionModelConfig::default())
            })
            .await;
        assert_eq!(*fetched.lock().unwrap_or_else(PoisonError::into_inner), 0);

        let off = Decider::with_env(
            DecisionSettings {
                enabled: false,
                ..DecisionSettings::default()
            },
            no_env,
        );
        let r = run(&off, "http://127.0.0.1:9", &colour_req()).await;
        assert_eq!(r.verdict.outcome(), "unavailable");
        Ok(())
    }

    #[tokio::test]
    async fn learning_needs_the_learning_floor() -> R {
        let req = DecideRequest {
            text: "recuerda que mi proyecto es pando".into(),
            candidate: Intent::RememberFact("mi proyecto es pando".into()),
            local_confidence: 0.8,
        };
        let (base, _s) = serve(
            Reply::Pick(vec![("intent", "remember", 0.85)]),
            Duration::ZERO,
        )
        .await?;
        let r = run(&decider(600), &base, &req).await;
        assert_eq!(r.verdict.outcome(), "below_floor", "{r:?}");
        let (base, server) = serve(
            Reply::Pick(vec![("intent", "remember", 0.95)]),
            Duration::ZERO,
        )
        .await?;
        let r = run(&decider(600), &base, &req).await;
        assert_eq!(
            r.verdict,
            Verdict::Accept {
                intent: req.candidate.clone(),
                key: "remember".into(),
                p: 0.95
            }
        );
        let body = server.await?.ok_or("no request")?;
        let crit = &body["questions"]["intent"]["criteria"]["remember"];
        assert!(
            crit.as_str()
                .is_some_and(|d| d.contains("mi proyecto es pando")),
            "{crit}"
        );
        Ok(())
    }

    #[test]
    fn slots_never_come_from_the_model() {
        let req = DecideRequest {
            text: "abre fairfox".into(),
            candidate: Intent::LaunchApp("fairfox".into()),
            local_confidence: 0.7,
        };
        let qs = build_questions(&req);
        assert_eq!(qs.len(), 1);
        // Choosing `colour` without a colour question has no slot.
        let resp: Response = serde_json::from_str(
            r#"{"answers":{"intent":{"choice":"colour","probabilities":{"colour":0.99}}}}"#,
        )
        .unwrap_or_default();
        assert_eq!(
            interpret(&req, &resp),
            Verdict::Reject {
                key: "colour".into(),
                p: 0.0,
                reason: Reject::NoSlot
            }
        );
        // A launch is accepted only with the candidate's own name, at the launch floor.
        let resp: Response = serde_json::from_str(
            r#"{"answers":{"intent":{"choice":"launch","probabilities":{"launch":0.8}}}}"#,
        )
        .unwrap_or_default();
        assert_eq!(interpret(&req, &resp).outcome(), "below_floor");
        let resp: Response = serde_json::from_str(
            r#"{"answers":{"intent":{"choice":"launch","probabilities":{"launch":0.9}}}}"#,
        )
        .unwrap_or_default();
        assert!(matches!(
            interpret(&req, &resp),
            Verdict::Accept { intent: Intent::LaunchApp(a), .. } if a == "fairfox"
        ));
        // A shortcut candidate is shown with its phrase only.
        let sc = DecideRequest {
            text: "cuando diga estado pregunta a pando".into(),
            candidate: Intent::Shortcut {
                phrase: "estado".into(),
                action: ShortcutAction::CannedPrompt("estado de los agentes".into()),
            },
            local_confidence: 0.7,
        };
        let qs = build_questions(&sc);
        let keys: Vec<&str> = qs[0].1.keys().collect();
        assert!(keys.contains(&"shortcut"));
        assert_eq!(floor_for(&sc.candidate), LEARNING_FLOOR);
    }

    #[test]
    fn endpoint_resolution() {
        let s = DecisionSettings::default();
        // Local Ollama from Pando: keep_alive, no key needed.
        let e = resolve_endpoint(
            &s,
            Some(&pando_cfg("http://h:11434/", "ollama", false)),
            no_env,
        );
        assert!(matches!(&e, Ok(e) if e.url == "http://h:11434/v1/systemone" && e.local));
        // Remote provider whose key is only in Pando (masked): unavailable, with the hint.
        let cfg = pando_cfg("https://gw:11435", "custom", true);
        let err = resolve_endpoint(&s, Some(&cfg), no_env)
            .err()
            .unwrap_or_default();
        assert!(
            err.contains("PANDO_DECISION_API_KEY") && err.contains("••••abcd"),
            "{err}"
        );
        // … works when the key is in the environment, and never prints it.
        let e = resolve_endpoint(&s, Some(&cfg), |n| {
            (n == "PANDO_DECISION_API_KEY").then(|| "sk-secret".to_owned())
        });
        assert!(matches!(&e, Ok(e) if !e.local && !format!("{e:?}").contains("sk-secret")));
        // No model configured in Pando.
        assert!(resolve_endpoint(&s, Some(&DecisionModelConfig::default()), no_env).is_err());
        assert!(resolve_endpoint(&s, None, no_env).is_err());
        // Pal override: a local Ollama, Pando not needed when the model is set too.
        let o = DecisionSettings {
            base_url: Some("http://127.0.0.1:11434".into()),
            model: Some("tev1:0.8b".into()),
            ..DecisionSettings::default()
        };
        let e = resolve_endpoint(&o, None, no_env);
        assert!(
            matches!(&e, Ok(e) if e.url == "http://127.0.0.1:11434/v1/systemone" && e.model == "tev1:0.8b")
        );
        let o = DecisionSettings { model: None, ..o };
        assert!(resolve_endpoint(&o, None, no_env).is_err());
        let e = resolve_endpoint(&o, Some(&cfg), no_env);
        assert!(matches!(&e, Ok(e) if e.model == "tev1:0.8b" && e.local));
    }

    #[test]
    fn timeout_is_clamped() {
        assert_eq!(decider(5).timeout(), Duration::from_millis(100));
        assert_eq!(decider(60_000).timeout(), Duration::from_millis(2000));
        assert_eq!(decider(600).timeout(), Duration::from_millis(600));
    }
}
