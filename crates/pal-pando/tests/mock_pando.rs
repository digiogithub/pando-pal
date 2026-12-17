//! `Conversation` against a local mock of Pando's HTTP API. The SSE frames follow Pando's
//! wire format (`internal/api/handlers_chat.go`, pando-client `tests/fixtures/*.sse`).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use pal_pando::{Approval, Ask, Conversation, Error, PandoConfig, ReplyEvent, build_prompt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// What the mock saw and how it answers.
#[derive(Default)]
struct Mock {
    chat_bodies: Vec<Value>,
    cancels: Vec<String>,
    renames: Vec<(String, String)>,
    /// Frames of the next chat stream; `None` = a stream that never ends (for cancel).
    script: Option<Vec<(String, Value)>>,
    /// Session id announced when the request carries none.
    new_session: String,
    /// `POST /sessions/{id}/auto-approve` calls: `(session, enabled)`.
    auto_approve: Vec<(String, bool)>,
    /// The `explicitApproval` field of each of those calls.
    explicit_requested: Vec<Option<bool>>,
    /// A Pando without `explicitApproval` (it ignores the field and never reports it).
    old_pando: bool,
    /// `POST /permissions/respond` bodies.
    responses: Vec<Value>,
    /// Permission requests `GET /sessions/{id}/pending` reports.
    pending_permissions: Vec<Value>,
}

type Shared = Arc<Mutex<Mock>>;

fn lock(s: &Shared) -> std::sync::MutexGuard<'_, Mock> {
    s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn frame(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

async fn chat(State(s): State<Shared>, body: axum::Json<Value>) -> Response {
    let body = body.0;
    let (sid, script) = {
        let mut m = lock(&s);
        m.chat_bodies.push(body.clone());
        let sid = body
            .get("sessionId")
            .and_then(Value::as_str)
            .map_or_else(|| m.new_session.clone(), str::to_owned);
        (sid, m.script.clone())
    };
    let (tx, rx) = mpsc::channel::<String>(64);
    tokio::spawn(async move {
        let _ = tx
            .send(frame(
                "session",
                &json!({"sessionId": sid, "running": true}),
            ))
            .await;
        let _ = tx
            .send(frame("run", &json!({"runSeq": 1, "sessionId": sid})))
            .await;
        match script {
            Some(frames) => {
                for (ev, data) in frames {
                    // Split delivery so frames can straddle network chunks.
                    let f = frame(&ev, &data);
                    let (a, b) = f.split_at(f.len() / 2);
                    let _ = tx.send(a.to_owned()).await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    let _ = tx.send(b.to_owned()).await;
                }
            }
            None => {
                let _ = tx
                    .send(frame("content_delta", &json!({"text": "Pensando"})))
                    .await;
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if tx
                        .send(frame(
                            "heartbeat",
                            &json!({"sessionId": sid, "running": true}),
                        ))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|chunk| (Ok::<_, std::io::Error>(chunk), rx))
    });
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn cancel(State(s): State<Shared>, Path(id): Path<String>) -> axum::Json<Value> {
    lock(&s).cancels.push(id.clone());
    axum::Json(json!({"sessionId": id, "cancelled": true}))
}

async fn rename(
    State(s): State<Shared>,
    Path(id): Path<String>,
    body: axum::Json<Value>,
) -> axum::Json<Value> {
    let title = body
        .0
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    lock(&s).renames.push((id, title));
    axum::Json(json!({}))
}

async fn set_auto_approve(
    State(s): State<Shared>,
    Path(id): Path<String>,
    body: axum::Json<Value>,
) -> axum::Json<Value> {
    let enabled = body
        .0
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit = body.0.get("explicitApproval").and_then(Value::as_bool);
    let mut m = lock(&s);
    m.auto_approve.push((id.clone(), enabled));
    m.explicit_requested.push(explicit);
    if m.old_pando {
        return axum::Json(json!({"sessionId": id, "enabled": enabled}));
    }
    axum::Json(json!({
        "sessionId": id,
        "enabled": enabled,
        "explicitApproval": explicit.unwrap_or(false),
    }))
}

async fn permission_respond(State(s): State<Shared>, body: axum::Json<Value>) -> axum::Json<Value> {
    lock(&s).responses.push(body.0);
    axum::Json(json!({"status": "ok"}))
}

struct Server {
    addr: SocketAddr,
    state: Shared,
    handle: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve_on(addr: SocketAddr, state: Shared) -> Server {
    let app = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(json!({"status": "healthy", "version": "v1.6.0"})) }),
        )
        .route(
            "/api/v1/sessions",
            get(|| async { axum::Json(json!({"sessions": [], "total": 0})) }),
        )
        .route("/api/v1/chat/stream", post(chat))
        .route("/api/v1/sessions/{id}/cancel", post(cancel))
        .route(
            "/api/v1/sessions/{id}/pending",
            get(|State(s): State<Shared>| async move {
                let perms = lock(&s).pending_permissions.clone();
                axum::Json(json!({"running": false, "permissions": perms, "runSeq": 1}))
            }),
        )
        .route("/api/v1/sessions/{id}", patch(rename))
        .route("/api/v1/sessions/{id}/auto-approve", post(set_auto_approve))
        .route("/api/v1/permissions/respond", post(permission_respond))
        .with_state(state.clone());
    let listener = TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("addr: {e}"));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Server {
        addr,
        state,
        handle,
    }
}

async fn serve(script: Option<Vec<(String, Value)>>) -> Server {
    let state = Arc::new(Mutex::new(Mock {
        script,
        new_session: "sess-new-1".to_owned(),
        ..Mock::default()
    }));
    serve_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

fn config(server: &Server, dir: &tempfile::TempDir) -> PandoConfig {
    let mut cfg = PandoConfig::new(dir.path().join("pando-session"));
    cfg.endpoint = Some(format!("http://{}", server.addr));
    cfg.ca_path = Some(dir.path().join("no-ca.crt"));
    cfg.connect_wait = Duration::from_secs(3);
    cfg
}

fn deltas(texts: &[&str]) -> Vec<(String, Value)> {
    let mut v: Vec<(String, Value)> = vec![(
        "system_message".into(),
        json!({"session_id": "x", "text": "Auto: routing\n"}),
    )];
    for t in texts {
        v.push(("content_delta".into(), json!({ "text": t })));
    }
    v.push((
        "token_usage".into(),
        json!({"prompt_tokens": 10, "completion_tokens": 5, "session_id": "x"}),
    ));
    v.push(("goal_status".into(), json!({"goal": null})));
    v.push(("done".into(), json!({})));
    v
}

async fn collect(mut rx: mpsc::Receiver<ReplyEvent>) -> Vec<ReplyEvent> {
    let mut out = Vec::new();
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("reply timed out after {out:?}"))
    {
        out.push(ev);
    }
    out
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"))
}

#[tokio::test]
async fn streams_deltas_into_sentences_and_persists_session() {
    let server = serve(Some(deltas(&[
        "Hola",
        ", José",
        ". Hoy",
        " hace 3",
        ".5 grados",
        " en Murcia.",
        "\n\n",
        "¿Algo más?",
    ])))
    .await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(conv.status().is_online(), "{:?}", conv.status());
    assert_eq!(conv.session_id(), None);

    let ask = Ask::new("¿qué tiempo hace?");
    let events = collect(
        conv.ask(ask.clone())
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    let sentences: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ReplyEvent::Sentence(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sentences,
        vec![
            "Hola, José.",
            "Hoy hace 3.5 grados en Murcia.",
            "¿Algo más?"
        ]
    );
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ReplyEvent::Delta(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        text,
        "Hola, José. Hoy hace 3.5 grados en Murcia.\n\n¿Algo más?"
    );
    // The first sentence is out before the last delta.
    let first_sentence = events
        .iter()
        .position(|e| matches!(e, ReplyEvent::Sentence(_)))
        .unwrap_or(usize::MAX);
    let last_delta = events
        .iter()
        .rposition(|e| matches!(e, ReplyEvent::Delta(_)))
        .unwrap_or(0);
    assert!(first_sentence < last_delta);
    assert_eq!(events.last(), Some(&ReplyEvent::Done));

    // Session adopted, persisted and titled.
    assert_eq!(conv.session_id().as_deref(), Some("sess-new-1"));
    let saved = std::fs::read_to_string(dir.path().join("pando-session")).unwrap_or_default();
    assert_eq!(saved.trim(), "sess-new-1");
    {
        let m = lock(&server.state);
        assert_eq!(m.chat_bodies.len(), 1);
        assert_eq!(m.chat_bodies[0]["prompt"], json!(build_prompt(&ask)));
        assert!(m.chat_bodies[0].get("sessionId").is_none());
        assert!(m.chat_bodies[0].get("model").is_none());
        assert!(m.chat_bodies[0].get("profile").is_none());
        assert_eq!(
            m.renames,
            vec![("sess-new-1".to_owned(), "Pando Pal".to_owned())]
        );
    }

    // A second conversation object reuses the persisted session.
    let conv2 = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(conv2.session_id().as_deref(), Some("sess-new-1"));
    let _ = collect(
        conv2
            .ask(Ask::new("otra"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    {
        let m = lock(&server.state);
        assert_eq!(m.chat_bodies[1]["sessionId"], json!("sess-new-1"));
        assert_eq!(m.renames.len(), 1, "an existing session is not renamed");
    }

    // reset: the next ask starts a new session.
    conv2.reset().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(conv2.session_id(), None);
    assert!(!dir.path().join("pando-session").exists());
    let _ = collect(
        conv2
            .ask(Ask::new("nueva"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert!(
        lock(&server.state).chat_bodies[2]
            .get("sessionId")
            .is_none()
    );
}

#[tokio::test]
async fn model_is_passed_through() {
    let server = serve(Some(deltas(&["Vale."]))).await;
    let dir = tmp();
    let mut cfg = config(&server, &dir);
    cfg.model = Some("copilot.gpt-6-luna".to_owned());
    let conv = Conversation::connect(cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ev = collect(
        conv.ask(Ask::new("x"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert_eq!(
        ev,
        vec![
            ReplyEvent::Delta("Vale.".into()),
            ReplyEvent::Sentence("Vale.".into()),
            ReplyEvent::Done
        ]
    );
    assert_eq!(
        lock(&server.state).chat_bodies[0]["model"],
        json!("copilot.gpt-6-luna")
    );
}

#[tokio::test]
async fn profile_is_sent_with_model_as_fallback() {
    let server = serve(Some(deltas(&["Vale."]))).await;
    let dir = tmp();
    let mut cfg = config(&server, &dir);
    cfg.model = Some("copilot.claude-haiku-5.5".to_owned());
    cfg.profile = Some("voice".to_owned());
    let conv = Conversation::connect(cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ev = collect(
        conv.ask(Ask::new("x"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert_eq!(ev.last(), Some(&ReplyEvent::Done));
    let m = lock(&server.state);
    assert_eq!(m.chat_bodies[0]["profile"], json!("voice"));
    assert_eq!(m.chat_bodies[0]["model"], json!("copilot.claude-haiku-5.5"));
}

#[tokio::test]
async fn set_model_applies_to_the_next_turn() {
    let server = serve(Some(deltas(&["Vale."]))).await;
    let dir = tmp();
    let mut cfg = config(&server, &dir);
    cfg.model = Some("copilot.claude-haiku-5.5".to_owned());
    let conv = Conversation::connect(cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for model in [Some("copilot.gpt-6-luna".to_owned()), None] {
        conv.set_model(model);
        collect(
            conv.ask(Ask::new("x"))
                .await
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await;
    }
    let m = lock(&server.state);
    assert_eq!(m.chat_bodies[0]["model"], json!("copilot.gpt-6-luna"));
    assert!(m.chat_bodies[1].get("model").is_none());
}

#[tokio::test]
async fn permission_question_and_tool_flush() {
    let script = vec![
        ("content_delta".into(), json!({"text": "Voy a mirarlo"})),
        (
            "tool_call".into(),
            json!({"id": "c1", "name": "bash", "kind": "execute", "status": "in_progress",
                   "input": "{\"command\":\"ls\"}", "title": "ls", "locations": null}),
        ),
        (
            "permission_request".into(),
            json!({"id": "p1", "session_id": "sess-new-1", "tool_name": "bash",
                   "description": "Run ls", "action": "execute", "path": "/tmp", "params": {}}),
        ),
        (
            "question_request".into(),
            json!({"id": "q1", "session_id": "sess-new-1", "questions": [
                {"id": "a", "header": "H", "question": "¿Cuál?", "multiSelect": false,
                 "options": null}]}),
        ),
        ("thinking_delta".into(), json!({"text": "hmm"})),
        ("error".into(), json!({"error": "provider failed"})),
    ];
    let server = serve(Some(script)).await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ev = collect(
        conv.ask(Ask::new("x"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert_eq!(
        ev,
        vec![
            ReplyEvent::Delta("Voy a mirarlo".into()),
            ReplyEvent::Sentence("Voy a mirarlo".into()),
            ReplyEvent::Tool {
                name: "bash".into(),
                detail: "ls".into(),
            },
            ReplyEvent::NeedsApproval(Approval {
                id: "p1".into(),
                session_id: "sess-new-1".into(),
                tool: "bash".into(),
                description: "Run ls".into(),
                explicit: false,
            }),
            ReplyEvent::Question("¿Cuál?".into()),
            ReplyEvent::Error("provider failed".into()),
        ]
    );
    assert!(!conv.is_busy());
}

#[tokio::test]
async fn cancel_drops_stream_and_cancels_server_side() {
    let server = serve(None).await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = conv
        .ask(Ask::new("cuéntame algo largo"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    assert_eq!(
        first.ok().flatten(),
        Some(ReplyEvent::Delta("Pensando".into()))
    );
    assert!(conv.is_busy());
    conv.cancel().await;
    assert!(!conv.is_busy());
    // The channel closes without a terminal event.
    let rest = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    assert_eq!(rest.ok().flatten(), None);
    assert_eq!(lock(&server.state).cancels, vec!["sess-new-1".to_owned()]);
    // Cancel when idle is a no-op.
    conv.cancel().await;
    assert_eq!(lock(&server.state).cancels.len(), 1);

    // A new ask while one runs cancels the old one first (barge-in).
    let _rx1 = conv
        .ask(Ask::new("uno"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _rx2 = conv
        .ask(Ask::new("dos"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(lock(&server.state).cancels.len(), 2);
}

#[tokio::test]
async fn offline_then_reconnects_after_restart() {
    // Reserve a port, then free it: Pando is "down".
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let addr = probe.local_addr().unwrap_or_else(|e| panic!("{e}"));
    drop(probe);
    let dir = tmp();
    let mut cfg = PandoConfig::new(dir.path().join("pando-session"));
    cfg.endpoint = Some(format!("http://{addr}"));
    cfg.ca_path = Some(dir.path().join("no-ca.crt"));
    cfg.connect_wait = Duration::from_millis(500);
    let conv = Conversation::connect(cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        matches!(conv.status(), pal_pando::PandoStatus::Offline { .. }),
        "{:?}",
        conv.status()
    );
    match conv.ask(Ask::new("hola")).await {
        Err(Error::Offline(_)) => {}
        other => panic!("expected Offline, got {other:?}"),
    }

    // Pando comes back on the same port: the next ask nudges a reconnect and works.
    let state = Arc::new(Mutex::new(Mock {
        script: Some(deltas(&["Hola."])),
        new_session: "s2".into(),
        ..Mock::default()
    }));
    let _server = serve_on(addr, state).await;
    let mut watch = conv.status_watch();
    let rx = conv
        .ask(Ask::new("hola"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(collect(rx).await.last(), Some(&ReplyEvent::Done));
    assert!(watch.current().is_online());
}

#[tokio::test]
async fn stream_cut_mid_reply_maps_to_offline() {
    // A script without `done`: the body closes early, as when Pando dies mid-run.
    let script = vec![("content_delta".into(), json!({"text": "Hola. Esto"}))];
    let server = serve(Some(script)).await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ev = collect(
        conv.ask(Ask::new("x"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert_eq!(ev[0], ReplyEvent::Delta("Hola. Esto".into()));
    assert_eq!(ev[1], ReplyEvent::Sentence("Hola.".into()));
    assert!(matches!(ev.last(), Some(ReplyEvent::Offline(_))), "{ev:?}");
}

#[tokio::test]
async fn agent_turns_switch_auto_approve_around_the_run() {
    let server = serve(Some(deltas(&["Hecho."]))).await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    // New session: switched on when Pando announces it, off when the run ends.
    let mut ask = Ask::new("borra build");
    ask.agent = true;
    collect(
        conv.ask(ask.clone())
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    // Known session, agent again: on before the request, off after.
    collect(conv.ask(ask).await.unwrap_or_else(|e| panic!("{e}"))).await;
    // Chat turn: already off, no call.
    collect(
        conv.ask(Ask::new("hola"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    let m = lock(&server.state);
    let s = "sess-new-1".to_owned();
    assert_eq!(
        m.auto_approve,
        vec![
            (s.clone(), true),
            (s.clone(), false),
            (s.clone(), true),
            (s.clone(), false),
        ]
    );
    assert_eq!(
        m.explicit_requested,
        vec![Some(true), None, Some(true), None],
        "turning auto-approve on keeps dangerous commands prompting"
    );
    assert!(
        build_prompt(&Ask::new("x")).len()
            < m.chat_bodies[0]["prompt"].as_str().map_or(0, str::len)
    );
}

#[tokio::test]
async fn old_pando_without_explicit_approval_keeps_auto_approve_off() {
    let server = serve(Some(deltas(&["Hecho."]))).await;
    lock(&server.state).old_pando = true;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut ask = Ask::new("borra build");
    ask.agent = true;
    collect(conv.ask(ask).await.unwrap_or_else(|e| panic!("{e}"))).await;
    let m = lock(&server.state);
    let s = "sess-new-1".to_owned();
    // On (refused: no explicitApproval in the answer), straight off again, off at the end.
    assert_eq!(m.auto_approve[..2], [(s.clone(), true), (s.clone(), false)]);
    assert_eq!(m.auto_approve.last(), Some(&(s, false)));
}

#[tokio::test]
async fn chat_turn_on_a_stored_session_turns_auto_approve_off() {
    let server = serve(Some(deltas(&["Hola."]))).await;
    let dir = tmp();
    std::fs::write(dir.path().join("pando-session"), "sess-old").unwrap_or_else(|e| panic!("{e}"));
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    collect(
        conv.ask(Ask::new("hola"))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .await;
    assert_eq!(
        lock(&server.state).auto_approve,
        vec![("sess-old".to_owned(), false)]
    );
}

#[tokio::test]
async fn respond_permission_posts_the_answer() {
    let server = serve(Some(deltas(&["x"]))).await;
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let a = Approval {
        id: "p9".into(),
        session_id: "s1".into(),
        tool: "bash".into(),
        description: "Execute command: rm -rf build".into(),
        explicit: true,
    };
    conv.respond_permission(&a, true)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    conv.respond_permission(&a, false)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let m = lock(&server.state);
    assert_eq!(
        m.responses[0],
        json!({"id": "p9", "sessionId": "s1", "action": "allow"})
    );
    assert_eq!(m.responses[1]["action"], json!("deny"));
}

#[tokio::test]
async fn cancel_denies_requests_left_pending() {
    let server = serve(None).await;
    lock(&server.state).pending_permissions = vec![json!({
        "id": "p7", "session_id": "sess-new-1", "tool_name": "bash",
        "description": "Execute command: make", "action": "execute", "path": "/tmp", "params": {}
    })];
    let dir = tmp();
    let conv = Conversation::connect(config(&server, &dir))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = conv
        .ask(Ask::new("compila"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    // Wait until the session is announced, then cancel.
    let _ = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    conv.cancel().await;
    let m = lock(&server.state);
    assert_eq!(m.cancels, vec!["sess-new-1".to_owned()]);
    assert_eq!(
        m.responses,
        vec![json!({"id": "p7", "sessionId": "sess-new-1", "action": "deny"})]
    );
}
