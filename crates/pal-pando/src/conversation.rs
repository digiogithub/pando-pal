//! [`Conversation`]: Pal's one persistent Pando chat session.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pando_client::api::ModelList;
use pando_client::chat::{PermissionAction, PermissionRequest, QuestionRequest};
use pando_client::connection::Snapshot;
use pando_client::events::DecisionModelConfig;
use pando_client::{
    ChatEvent, ConnectionOptions, ConnectionService, ConnectionState, Discovery, PandoClient,
    SseStream,
};
use serde::Deserialize;
use tokio::sync::{mpsc, watch};

use crate::prompt::{Ask, build_prompt};
use crate::segment::SentenceStream;
use crate::session::SessionStore;

/// Capacity of the reply channel (deltas are small; the consumer is the conversation loop).
const REPLY_CHANNEL: usize = 256;
/// Longest wait for the server-side cancel call.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for an auto-approve or permission answer call.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest wait, before the next ask, for a cancelled run to stop on the server.
const IDLE_WAIT: Duration = Duration::from_secs(3);
/// Poll period of that wait.
const IDLE_POLL: Duration = Duration::from_millis(100);

/// How Pal reaches Pando.
#[derive(Debug, Clone)]
pub struct PandoConfig {
    /// Fixed endpoint (settings override), e.g. `https://localhost:42555`. `None` = discovery
    /// through Pando's instance registry.
    pub endpoint: Option<String>,
    /// Model id passed to Pando per request. `None` (default) = Pando decides.
    pub model: Option<String>,
    /// Chat profile sent per request (`"voice"`). `None` = Pando's full pipeline. Pando
    /// v1.10.0 and older ignore it, so keep `model` set as the fallback for them.
    pub profile: Option<String>,
    /// File holding the persistent session id (in Pal's data dir).
    pub session_file: PathBuf,
    /// Pando's local CA. `None` = `~/.config/pando/tls/ca.crt`.
    pub ca_path: Option<PathBuf>,
    /// Instance registry. `None` = `/tmp/pando-instances`.
    pub registry_dir: Option<PathBuf>,
    /// How long [`Conversation::connect`] and [`Conversation::ask`] wait for a connection.
    pub connect_wait: Duration,
    /// Title given to the sessions Pal creates (best effort). `None` keeps Pando's.
    pub session_title: Option<String>,
}

impl PandoConfig {
    /// Defaults with the session id stored in `session_file`.
    pub fn new(session_file: impl Into<PathBuf>) -> Self {
        Self {
            endpoint: None,
            model: None,
            profile: None,
            session_file: session_file.into(),
            ca_path: None,
            registry_dir: None,
            connect_wait: Duration::from_secs(3),
            session_title: Some("Pando Pal".to_owned()),
        }
    }
}

/// Connection state as Pal shows it (character Offline when not `Online`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PandoStatus {
    /// Looking for Pando.
    Connecting,
    /// Connected and authenticated.
    Online {
        /// Server version, e.g. `v1.6.0`.
        version: String,
    },
    /// Not running or not reachable; retried with backoff (1 s doubling to 30 s).
    Offline {
        /// Short cause, no secrets.
        reason: String,
    },
    /// Reachable but the credentials were rejected.
    Unauthorized,
    /// Reachable but too old.
    TooOld {
        /// Minimum supported version.
        min: String,
        /// Version found.
        found: String,
    },
}

impl PandoStatus {
    /// Pando can take a question now.
    pub fn is_online(&self) -> bool {
        matches!(self, Self::Online { .. })
    }

    fn from_state(state: &ConnectionState) -> Self {
        match state {
            ConnectionState::Connecting => Self::Connecting,
            ConnectionState::Connected { version, .. } => Self::Online {
                version: version.clone(),
            },
            ConnectionState::Unavailable { reason } => Self::Offline {
                reason: reason.clone(),
            },
            ConnectionState::Unauthorized => Self::Unauthorized,
            ConnectionState::TooOld { min, found } => Self::TooOld {
                min: min.clone(),
                found: found.clone(),
            },
        }
    }
}

/// Errors of [`Conversation`] calls (errors during a reply arrive as [`ReplyEvent`]s).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Pando is not reachable (or still connecting).
    #[error("pando is offline: {0}")]
    Offline(String),
    /// Pando rejected the credentials.
    #[error("pando rejected the credentials")]
    Unauthorized,
    /// Pando is older than supported.
    #[error("pando {found} is older than the supported {min}")]
    TooOld {
        /// Minimum supported version.
        min: String,
        /// Version found.
        found: String,
    },
    /// The session file could not be read or written.
    #[error("session file: {0}")]
    SessionFile(#[from] std::io::Error),
    /// Any other answer from Pando (for example 409 `busy_elsewhere`).
    #[error(transparent)]
    Pando(pando_client::Error),
}

/// Result alias of this crate.
pub type Result<T> = std::result::Result<T, Error>;

impl From<PandoStatus> for Error {
    fn from(s: PandoStatus) -> Self {
        match s {
            PandoStatus::Connecting => Self::Offline("still connecting".to_owned()),
            PandoStatus::Online { .. } => Self::Offline("connection lost".to_owned()),
            PandoStatus::Offline { reason } => Self::Offline(reason),
            PandoStatus::Unauthorized => Self::Unauthorized,
            PandoStatus::TooOld { min, found } => Self::TooOld { min, found },
        }
    }
}

/// One event of a reply. A reply ends with exactly one of `Done`, `Error` or `Offline`, then
/// the channel closes. After [`Conversation::cancel`] the channel just closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyEvent {
    /// Raw answer text as it streams.
    Delta(String),
    /// A complete sentence for TTS (the first one is cut at a comma when long).
    Sentence(String),
    /// Pando waits for a tool approval. Answer with [`Conversation::respond_permission`].
    NeedsApproval(Approval),
    /// Pando started a tool call (once per call id).
    Tool {
        /// Tool name, e.g. `bash`.
        name: String,
        /// Display title or a short form of the arguments.
        detail: String,
    },
    /// Pando asks the user a question (v0.1 only reports it).
    Question(String),
    /// The run finished.
    Done,
    /// Pando reported an error for the run.
    Error(String),
    /// The connection dropped mid-reply (Pando stopped or restarted). The run may still be
    /// alive on the server; a reconnect is under way.
    Offline(String),
}

/// A tool approval Pando waits for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Approval {
    /// Request id (for [`Conversation::respond_permission`]).
    pub id: String,
    /// Session of the request.
    pub session_id: String,
    /// Tool asking, e.g. `bash`.
    pub tool: String,
    /// Pando's description, e.g. `Execute command: rm -rf build`.
    pub description: String,
    /// Pando never auto-approves it (dangerous command, sandbox escalation): only the user's
    /// explicit answer may allow it.
    pub explicit: bool,
}

impl Approval {
    /// `tool: description`, either part alone when the other is empty.
    pub fn summary(&self) -> String {
        match (self.tool.trim(), self.description.trim()) {
            ("", d) => d.to_owned(),
            (t, "") => t.to_owned(),
            (t, d) => format!("{t}: {d}"),
        }
    }
}

impl From<&PermissionRequest> for Approval {
    fn from(p: &PermissionRequest) -> Self {
        Self {
            id: p.id.clone(),
            session_id: p.session_id.clone(),
            tool: p.tool_name.clone(),
            description: p.description.clone(),
            explicit: p.require_explicit_approval,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    session_id: Option<String>,
    /// Pando's session auto-approve as last set by Pal: `(session, enabled)`. `None` =
    /// unknown (start, failed call), so the next ask sets it.
    auto_approve: Option<(String, bool)>,
    run: Option<Run>,
    next_run: u64,
    /// Session whose run was cancelled and may still be winding down on the server.
    cancelled: Option<String>,
}

#[derive(Debug)]
struct Run {
    id: u64,
    task: tokio::task::AbortHandle,
    /// An `agent` run: the session's auto-approve is on while it lasts.
    agent: bool,
}

#[derive(Debug)]
struct Inner {
    service: ConnectionService,
    store: SessionStore,
    model: Mutex<Option<String>>,
    profile: Option<String>,
    title: Option<String>,
    connect_wait: Duration,
    state: Mutex<State>,
}

/// Pando's answer to `POST /sessions/{id}/auto-approve`.
#[derive(Debug, Deserialize)]
struct AutoApprove {
    #[serde(default)]
    enabled: bool,
    /// Absent on a Pando that does not support it.
    #[serde(default, rename = "explicitApproval")]
    explicit_approval: Option<bool>,
}

/// Switches a session's auto-approve. Turning it on also asks Pando to keep requests
/// flagged `require_explicit_approval` (dangerous commands, sub-agents) prompting.
async fn post_auto_approve(
    client: &PandoClient,
    sid: &str,
    enabled: bool,
) -> pando_client::Result<AutoApprove> {
    let body = if enabled {
        serde_json::json!({ "enabled": true, "explicitApproval": true })
    } else {
        serde_json::json!({ "enabled": false })
    };
    client
        .post_json(&format!("/api/v1/sessions/{sid}/auto-approve"), &body)
        .await
}

impl Inner {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn model(&self) -> Option<String> {
        self.model
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records the session id announced by Pando; returns true when it is a new session.
    fn adopt_session(&self, id: &str) -> bool {
        let mut st = self.state();
        if st.session_id.as_deref() == Some(id) {
            return false;
        }
        st.session_id = Some(id.to_owned());
        drop(st);
        if let Err(e) = self.store.save(id) {
            tracing::warn!(error = %e, "could not persist the pando session id");
        }
        true
    }

    /// Sets Pando's session auto-approve unless Pal already set it that way. Failures are
    /// logged and leave the state unknown (the next ask tries again). Returns whether Pando
    /// confirmed the value.
    async fn set_auto_approve(&self, client: &PandoClient, sid: &str, enabled: bool) -> bool {
        if self.state().auto_approve.as_ref() == Some(&(sid.to_owned(), enabled)) {
            return true;
        }
        let ok =
            match tokio::time::timeout(CONTROL_TIMEOUT, post_auto_approve(client, sid, enabled))
                .await
            {
                Ok(Ok(AutoApprove { enabled: v, .. })) if v != enabled => {
                    tracing::warn!(enabled, got = v, "pando auto-approve not changed");
                    false
                }
                Ok(Ok(AutoApprove {
                    explicit_approval: Some(true),
                    ..
                })) => true,
                Ok(Ok(_)) if !enabled => true,
                Ok(Ok(AutoApprove {
                    explicit_approval, ..
                })) => {
                    // An older Pando ignores explicitApproval: auto-approve would let dangerous
                    // commands through. Turn it off again; Pal then answers each request itself
                    // (explicit ones need the confirm phrase).
                    tracing::warn!(
                        ?explicit_approval,
                        "pando cannot keep dangerous commands out of auto-approve; \
                     Pal answers each request instead"
                    );
                    if let Err(e) = post_auto_approve(client, sid, false).await {
                        tracing::warn!(error = %e, "could not turn pando auto-approve off again");
                    }
                    false
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, enabled, "pando auto-approve call failed");
                    false
                }
                Err(_) => {
                    tracing::warn!(enabled, "pando auto-approve call timed out");
                    false
                }
            };
        self.state().auto_approve = ok.then(|| (sid.to_owned(), enabled));
        tracing::info!(session = sid, enabled, ok, "pando auto-approve");
        ok
    }

    fn finish_run(&self, run_id: u64) {
        let mut st = self.state();
        if st.run.as_ref().is_some_and(|r| r.id == run_id) {
            st.run = None;
        }
    }
}

/// Pal's conversation with Pando: one persistent session, one run at a time.
#[derive(Debug, Clone)]
pub struct Conversation {
    inner: Arc<Inner>,
}

impl Conversation {
    /// Starts the connection service (discovery or `endpoint`, token, local CA) and waits up to
    /// `connect_wait` for a first answer. An offline Pando is not an error: the status says
    /// `Offline` and the service keeps retrying. Needs a tokio runtime.
    pub async fn connect(cfg: PandoConfig) -> Result<Self> {
        let store = SessionStore::new(cfg.session_file.clone());
        let session_id = store.load()?;
        let ca = match cfg
            .ca_path
            .clone()
            .or_else(pando_client::auth::default_ca_path)
        {
            Some(path) => pando_client::auth::load_local_ca(&path).map_err(Error::Pando)?,
            None => None,
        };
        let mut discovery = Discovery {
            manual_url: cfg.endpoint.clone(),
            root_certificate_pem: ca,
            ..Discovery::default()
        };
        if let Some(dir) = &cfg.registry_dir {
            discovery.registry_dir = dir.clone();
        }
        let service = ConnectionService::start(ConnectionOptions {
            discovery,
            ..ConnectionOptions::default()
        });
        let mut rx = service.subscribe();
        let _ = tokio::time::timeout(cfg.connect_wait, async {
            loop {
                if !matches!(rx.borrow_and_update().state, ConnectionState::Connecting) {
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
        Ok(Self {
            inner: Arc::new(Inner {
                service,
                store,
                model: Mutex::new(cfg.model.filter(|m| !m.is_empty())),
                profile: cfg.profile.filter(|p| !p.is_empty()),
                title: cfg.session_title,
                connect_wait: cfg.connect_wait,
                state: Mutex::new(State {
                    session_id,
                    ..State::default()
                }),
            }),
        })
    }

    /// Current connection status.
    pub fn status(&self) -> PandoStatus {
        PandoStatus::from_state(&self.inner.service.subscribe().borrow().state)
    }

    /// A watcher that wakes on status changes.
    pub fn status_watch(&self) -> StatusWatch {
        StatusWatch {
            rx: self.inner.service.subscribe(),
        }
    }

    /// The current session id (`None` until the first reply of a new session).
    pub fn session_id(&self) -> Option<String> {
        self.inner.state().session_id.clone()
    }

    /// Changes the model sent from the next turn on (`None` or empty = Pando decides).
    pub fn set_model(&self, model: Option<String>) {
        *self
            .inner
            .model
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = model.filter(|m| !m.is_empty());
    }

    /// A run is in flight.
    pub fn is_busy(&self) -> bool {
        self.inner.state().run.is_some()
    }

    /// Sends `ask` (wrapped by [`build_prompt`]) on the session and streams the reply. A run
    /// still in flight is cancelled first (barge-in). Fails fast when Pando is offline.
    ///
    /// `ask.agent` turns Pando's session auto-approve on for this run (off again when it
    /// ends or is cancelled); any other ask makes sure it is off first (ADR 0003).
    pub async fn ask(&self, ask: Ask) -> Result<mpsc::Receiver<ReplyEvent>> {
        self.start(&build_prompt(&ask), ask.agent).await
    }

    /// Like [`Conversation::ask`] with a prompt sent verbatim (no persona, facts or context).
    pub async fn ask_raw(&self, prompt: &str) -> Result<mpsc::Receiver<ReplyEvent>> {
        self.start(prompt, false).await
    }

    async fn start(&self, prompt: &str, agent: bool) -> Result<mpsc::Receiver<ReplyEvent>> {
        if self.is_busy() {
            self.cancel().await;
        }
        let client = self.client().await?;
        let (session_id, cancelled) = {
            let mut st = self.inner.state();
            (st.session_id.clone(), st.cancelled.take())
        };
        if let Some(sid) = cancelled.filter(|c| session_id.as_deref() == Some(c.as_str())) {
            wait_idle(&client, &sid).await;
        }
        // A new session gets it once Pando announces its id (see `pump`).
        if let Some(sid) = session_id.as_deref() {
            self.inner.set_auto_approve(&client, sid, agent).await;
        }
        let body = chat_body(
            session_id.as_deref(),
            prompt,
            self.inner.model().as_deref(),
            self.inner.profile.as_deref(),
        );
        let stream = client
            .open_sse(CHAT_STREAM_PATH, Some(&body))
            .await
            .map_err(|e| self.map_error(e))?;
        let (tx, rx) = mpsc::channel(REPLY_CHANNEL);
        let mut st = self.inner.state();
        st.next_run += 1;
        let run_id = st.next_run;
        let inner = self.inner.clone();
        let task = tokio::spawn(pump(inner, client, stream, tx, run_id, agent));
        st.run = Some(Run {
            id: run_id,
            task: task.abort_handle(),
            agent,
        });
        Ok(rx)
    }

    /// Aborts the reply in flight: drops the stream and asks Pando to cancel the run (Pando
    /// keeps runs alive across disconnects, so dropping alone would not stop it). The reply
    /// channel closes without a final event. No-op when idle.
    pub async fn cancel(&self) {
        let (run, sid) = {
            let mut st = self.inner.state();
            let run = st.run.take();
            if run.is_some() {
                st.cancelled = st.session_id.clone();
            }
            (run, st.session_id.clone())
        };
        let Some(run) = run else {
            return;
        };
        run.task.abort();
        let Some(sid) = sid else {
            // The run had not announced its (new) session yet: nothing to cancel by id.
            return;
        };
        let Some(client) = self.connected_client() else {
            if run.agent {
                self.inner.state().auto_approve = None;
            }
            return;
        };
        if run.agent {
            self.inner.set_auto_approve(&client, &sid, false).await;
        }
        match tokio::time::timeout(CANCEL_TIMEOUT, client.cancel(&sid)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "pando cancel failed"),
            Err(_) => tracing::warn!("pando cancel timed out"),
        }
        // Pando's bash asks outside the run context, so cancelling does not release a
        // request that waits for an answer: deny what is still pending (claude@pando, #4418).
        deny_pending(&client, &sid).await;
    }

    /// Answers a tool approval Pando waits for (`allow` once, or deny).
    pub async fn respond_permission(&self, approval: &Approval, allow: bool) -> Result<()> {
        let client = self
            .connected_client()
            .ok_or_else(|| Error::from(self.status()))?;
        let action = if allow {
            PermissionAction::Allow
        } else {
            PermissionAction::Deny
        };
        match tokio::time::timeout(
            CONTROL_TIMEOUT,
            client.permissions_respond(&approval.id, &approval.session_id, action),
        )
        .await
        {
            Ok(r) => r.map(|_| ()).map_err(|e| self.map_error(e)),
            Err(_) => Err(Error::Offline("permission answer timed out".to_owned())),
        }
    }

    /// Makes sure the session's auto-approve is off (daemon start and shutdown). Best effort.
    pub async fn end_agent(&self) {
        let Some(sid) = self.session_id() else {
            return;
        };
        let Some(client) = self.connected_client() else {
            return;
        };
        self.inner.set_auto_approve(&client, &sid, false).await;
    }

    /// Forgets the session ("olvida esta conversación"): cancels any run and the next ask
    /// starts a new Pando session. The old session stays in Pando's history.
    pub async fn reset(&self) -> Result<()> {
        self.cancel().await;
        {
            let mut st = self.inner.state();
            st.session_id = None;
            st.cancelled = None;
        }
        self.inner.store.clear()?;
        Ok(())
    }

    /// Pando's System One decision-model config (`GET /api/v1/config/decision-model`). Does
    /// not wait for a reconnect: an offline Pando fails at once, so callers on a latency
    /// budget (the System One fast path) can fall back immediately. The API key is never
    /// returned by Pando (only whether one is set, and a masked form).
    pub async fn decision_model_config(&self) -> Result<DecisionModelConfig> {
        let client = self
            .connected_client()
            .ok_or_else(|| Error::from(self.status()))?;
        client
            .decision_model_config()
            .await
            .map_err(|e| self.map_error(e))
    }

    /// Pando's chat models (`GET /api/v1/models`). Waits for a connection like
    /// [`Conversation::ask`].
    pub async fn list_models(&self) -> Result<ModelList> {
        let client = self.client().await?;
        client.list_models().await.map_err(|e| self.map_error(e))
    }

    fn connected_client(&self) -> Option<PandoClient> {
        let rx = self.inner.service.subscribe();
        let snap: &Snapshot = &rx.borrow();
        match (&snap.state, &snap.client) {
            (ConnectionState::Connected { .. }, Some(c)) => Some(c.clone()),
            _ => None,
        }
    }

    /// The client when connected; otherwise nudges a reconnect and waits up to `connect_wait`.
    async fn client(&self) -> Result<PandoClient> {
        if let Some(c) = self.connected_client() {
            return Ok(c);
        }
        self.inner.service.nudge();
        match tokio::time::timeout(self.inner.connect_wait, self.inner.service.link()).await {
            Ok(link) => Ok(link.client),
            Err(_) => Err(self.status().into()),
        }
    }

    fn map_error(&self, e: pando_client::Error) -> Error {
        use pando_client::Error as E;
        match e {
            E::Unreachable(m) => {
                self.inner.service.nudge();
                Error::Offline(m)
            }
            E::Timeout => {
                self.inner.service.nudge();
                Error::Offline("request timed out".to_owned())
            }
            E::Unauthorized | E::BasicAuthRequired => Error::Unauthorized,
            other => Error::Pando(other),
        }
    }
}

/// Watches [`PandoStatus`] changes.
#[derive(Debug)]
pub struct StatusWatch {
    rx: watch::Receiver<Snapshot>,
}

impl StatusWatch {
    /// The current status.
    pub fn current(&mut self) -> PandoStatus {
        PandoStatus::from_state(&self.rx.borrow_and_update().state)
    }

    /// Waits for the next status change. `None` once the conversation is gone.
    pub async fn changed(&mut self) -> Option<PandoStatus> {
        let before = self.current();
        loop {
            self.rx.changed().await.ok()?;
            let now = self.current();
            if now != before {
                return Some(now);
            }
        }
    }
}

/// Polls `/pending` until the session has no active run (bounded by [`IDLE_WAIT`]), so a new
/// prompt starts a run instead of steering the one being cancelled.
async fn wait_idle(client: &PandoClient, sid: &str) {
    let _ = tokio::time::timeout(IDLE_WAIT, async {
        loop {
            match client.pending(sid).await {
                Ok(p) if p.running => tokio::time::sleep(IDLE_POLL).await,
                _ => return,
            }
        }
    })
    .await;
}

fn describe_question(q: &QuestionRequest) -> String {
    q.questions
        .iter()
        .map(|q| q.question.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Denies every permission request still pending on `sid` (best effort, bounded).
async fn deny_pending(client: &PandoClient, sid: &str) {
    let pending = match tokio::time::timeout(CONTROL_TIMEOUT, client.pending(sid)).await {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "pending requests not read");
            return;
        }
        Err(_) => return,
    };
    for p in &pending.permissions {
        let r = tokio::time::timeout(
            CONTROL_TIMEOUT,
            client.permissions_respond(&p.id, sid, PermissionAction::Deny),
        )
        .await;
        tracing::info!(tool = %p.tool_name, ok = matches!(r, Ok(Ok(_))), "denied a pending request after cancel");
    }
}

/// Pando's chat endpoint (same path `PandoClient::chat_stream` uses).
const CHAT_STREAM_PATH: &str = "/api/v1/chat/stream";

/// Body of `POST /api/v1/chat/stream`. Like `PandoClient::chat_stream` plus `profile`, which
/// that client does not send yet. Empty values are left out.
fn chat_body(
    session_id: Option<&str>,
    prompt: &str,
    model: Option<&str>,
    profile: Option<&str>,
) -> serde_json::Value {
    let mut body = serde_json::json!({ "prompt": prompt });
    if let Some(s) = session_id.filter(|s| !s.is_empty()) {
        body["sessionId"] = s.into();
    }
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        body["model"] = m.into();
    }
    if let Some(p) = profile.filter(|p| !p.is_empty()) {
        body["profile"] = p.into();
    }
    body
}

/// Reads the chat stream and forwards [`ReplyEvent`]s until a terminal event.
async fn pump(
    inner: Arc<Inner>,
    client: PandoClient,
    mut stream: SseStream,
    tx: mpsc::Sender<ReplyEvent>,
    run_id: u64,
    agent: bool,
) {
    let mut seg = SentenceStream::new();
    let mut new_session: Option<String> = None;
    let mut tools_seen: Vec<String> = Vec::new();
    // `false` once the receiver is gone: stop reading (the run goes on in Pando).
    let send = |ev: ReplyEvent| {
        let tx = tx.clone();
        async move { tx.send(ev).await.is_ok() }
    };
    let terminal = loop {
        let ev = match stream.next_event().await {
            Ok(Some(frame)) => ChatEvent::from_sse(&frame),
            Ok(None) => {
                inner.service.nudge();
                break Some(ReplyEvent::Offline(
                    "the stream ended before the run finished".to_owned(),
                ));
            }
            Err(e) => {
                inner.service.nudge();
                break Some(ReplyEvent::Offline(e.to_string()));
            }
        };
        let mut out = Vec::new();
        match ev {
            ChatEvent::Session { session_id, .. } if !session_id.is_empty() => {
                if inner.adopt_session(&session_id) {
                    if agent {
                        inner.set_auto_approve(&client, &session_id, true).await;
                    }
                    new_session = Some(session_id);
                }
            }
            ChatEvent::ContentDelta(text) if !text.is_empty() => {
                let sentences = seg.push(&text);
                out.push(ReplyEvent::Delta(text));
                out.extend(sentences.into_iter().map(ReplyEvent::Sentence));
            }
            // A tool call or an injected prompt closes the current text block.
            ChatEvent::ToolCall(call) => {
                out.extend(seg.flush().into_iter().map(ReplyEvent::Sentence));
                if !tools_seen.contains(&call.id) {
                    tools_seen.push(call.id.clone());
                    let detail = if call.title.trim().is_empty() {
                        call.input.clone()
                    } else {
                        call.title.clone()
                    };
                    out.push(ReplyEvent::Tool {
                        name: call.name.clone(),
                        detail: detail.split_whitespace().collect::<Vec<_>>().join(" "),
                    });
                }
            }
            ChatEvent::SteeringInjected(_) | ChatEvent::ConclusionInjected(_) => {
                out.extend(seg.flush().into_iter().map(ReplyEvent::Sentence));
            }
            ChatEvent::PermissionRequest(p) => {
                out.push(ReplyEvent::NeedsApproval(Approval::from(&p)));
            }
            ChatEvent::QuestionRequest(q) => out.push(ReplyEvent::Question(describe_question(&q))),
            ChatEvent::Error(e) => {
                for s in seg.flush() {
                    if !send(ReplyEvent::Sentence(s)).await {
                        break;
                    }
                }
                break Some(ReplyEvent::Error(e));
            }
            ChatEvent::Done => {
                for s in seg.flush() {
                    if !send(ReplyEvent::Sentence(s)).await {
                        break;
                    }
                }
                break Some(ReplyEvent::Done);
            }
            _ => {}
        }
        let mut alive = true;
        for ev in out {
            if !send(ev).await {
                alive = false;
                break;
            }
        }
        if !alive {
            break None;
        }
    };
    let sid = inner.state().session_id.clone();
    if agent && let Some(sid) = sid {
        inner.set_auto_approve(&client, &sid, false).await;
    }
    if let Some(ev) = terminal {
        let done = ev == ReplyEvent::Done;
        let _ = tx.send(ev).await;
        if done
            && let (Some(sid), Some(title)) = (new_session, inner.title.clone())
            && let Err(e) = client.rename_session(&sid, &title).await
        {
            tracing::debug!(error = %e, "could not title the pando session");
        }
    }
    inner.finish_run(run_id);
}
