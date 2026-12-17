//! A speech server in place of `pando-tts`: Phonon's `ptts-openai-server` (Gradium, MIT OR
//! Apache-2.0), started by Pal on a loopback port and spoken to over its OpenAI-compatible
//! HTTP API. Separate process, like the workers: nothing of it is linked into Pal.
//!
//! The task looks like a TTS worker to the engine: it reports `Ready` once `GET /health`
//! answers, turns each `Synth` into `POST /v1/audio/speech` (`response_format: pcm`, 16-bit mono
//! at 24 kHz, streamed) and answers with `Pcm` chunks and `SynthDone`; `Cancel` drops a queued
//! request or closes the running one (the server stops generating). One request at a time, in
//! order, as the server serves one generation at a time. A server that dies is started again
//! with the worker backoff.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use voice_proto::{ErrorCode, FromWorker, PROTOCOL_VERSION, Role, ToWorker};

use crate::worker::{Backoff, WorkerHandle, WorkerNews};

/// Sample rate of the API's `pcm` format.
const PCM_RATE: u32 = 24_000;
/// Loading a checkpoint takes a few seconds; leave room for a slow disk.
const READY_DEADLINE: Duration = Duration::from_secs(90);
/// Smallest chunk handed to the engine (100 ms): fewer, larger playback appends.
const MIN_CHUNK: usize = PCM_RATE as usize / 10;

/// How to start the speech server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechServer {
    /// `ptts-openai-server` binary.
    pub program: PathBuf,
    /// Arguments; `--addr 127.0.0.1:<port>` is added.
    pub args: Vec<String>,
}

pub(crate) fn spawn_speech_server(
    spec: SpeechServer,
    backoff: Backoff,
    news: mpsc::UnboundedSender<WorkerNews>,
) -> (WorkerHandle, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let join = tokio::spawn(supervise(spec, backoff, rx, news));
    (WorkerHandle::new(tx), join)
}

enum Ended {
    Shutdown,
    Died(String),
}

async fn supervise(
    spec: SpeechServer,
    backoff: Backoff,
    mut rx: mpsc::UnboundedReceiver<ToWorker>,
    news: mpsc::UnboundedSender<WorkerNews>,
) {
    let mut failures = 0_u32;
    loop {
        let started = Instant::now();
        let reason = match run(&spec, &mut rx, &news).await {
            Ended::Shutdown => return,
            Ended::Died(reason) => reason,
        };
        if started.elapsed() >= backoff.healthy_after {
            failures = 0;
        }
        failures += 1;
        let fatal = failures >= backoff.max_failures;
        tracing::warn!(failures, fatal, "speech server down: {reason}");
        let _ = news.send(WorkerNews::Down {
            role: Role::Tts,
            reason,
            fatal,
        });
        if fatal {
            return;
        }
        let sleep = tokio::time::sleep(backoff.delay(failures));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => break,
                m = rx.recv() => if m.is_none() { return },
            }
        }
    }
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

fn launch(spec: &SpeechServer, port: u16, last: Arc<Mutex<String>>) -> std::io::Result<Child> {
    let mut child = Command::new(&spec.program)
        .args(&spec.args)
        .arg("--addr")
        .arg(format!("127.0.0.1:{port}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!("speech server: {line}");
                if !line.trim().is_empty()
                    && let Ok(mut l) = last.lock()
                {
                    *l = line;
                }
            }
        });
    }
    Ok(child)
}

async fn exited(status: std::io::Result<std::process::ExitStatus>, last: &Mutex<String>) -> Ended {
    // Let the stderr reader take the last lines first.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let last = last.lock().map(|l| l.clone()).unwrap_or_default();
    let status = status.map_or_else(|e| e.to_string(), |s| s.to_string());
    Ended::Died(format!("the speech server exited ({status}): {last}"))
}

async fn run(
    spec: &SpeechServer,
    rx: &mut mpsc::UnboundedReceiver<ToWorker>,
    news: &mpsc::UnboundedSender<WorkerNews>,
) -> Ended {
    let last = Arc::new(Mutex::new(String::new()));
    let port = match free_port() {
        Ok(p) => p,
        Err(e) => return Ended::Died(format!("no free port: {e}")),
    };
    let mut child = match launch(spec, port, last.clone()) {
        Ok(c) => c,
        Err(e) => {
            return Ended::Died(format!("could not launch {}: {e}", spec.program.display()));
        }
    };
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // Ready: /health answers. Requests meanwhile are dropped (the engine waits for Ready).
    let deadline = tokio::time::Instant::now() + READY_DEADLINE;
    loop {
        let health = client
            .get(format!("{base}/health"))
            .timeout(Duration::from_secs(2))
            .send();
        tokio::select! {
            r = health => if r.is_ok_and(|r| r.status().is_success()) { break },
            status = child.wait() => return exited(status, &last).await,
            m = rx.recv() => match m {
                None | Some(ToWorker::Shutdown) => return Ended::Shutdown,
                Some(_) => continue,
            },
        }
        if tokio::time::Instant::now() >= deadline {
            return Ended::Died("the speech server did not become ready in time".into());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tracing::info!(%base, "speech server ready");
    let _ = news.send(WorkerNews::Ready(Role::Tts, PROTOCOL_VERSION));

    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<u64>();
    let mut queue: VecDeque<(u64, String, String)> = VecDeque::new();
    let mut current: Option<(u64, tokio::task::JoinHandle<()>)> = None;
    loop {
        if current.is_none()
            && let Some((id, text, voice)) = queue.pop_front()
        {
            let task = tokio::spawn(synth(
                client.clone(),
                base.clone(),
                id,
                text,
                voice,
                news.clone(),
                done_tx.clone(),
            ));
            current = Some((id, task));
        }
        tokio::select! {
            m = rx.recv() => match m {
                None | Some(ToWorker::Shutdown) => return Ended::Shutdown,
                Some(ToWorker::Synth { id, text, voice, .. }) => queue.push_back((id, text, voice)),
                Some(ToWorker::Cancel { id }) => {
                    queue.retain(|(q, ..)| *q != id);
                    if let Some((c, task)) = current.take_if(|(c, _)| *c == id) {
                        task.abort();
                        let _ = news.send(WorkerNews::Msg(Role::Tts, FromWorker::Error {
                            id: Some(c),
                            code: ErrorCode::Cancelled,
                            message: "cancelled".into(),
                        }));
                    }
                }
                Some(other) => tracing::debug!("speech server: ignoring {other:?}"),
            },
            Some(id) = done_rx.recv() => {
                if current.as_ref().is_some_and(|(c, _)| *c == id) {
                    current = None;
                }
            }
            status = child.wait() => return exited(status, &last).await,
        }
    }
}

/// One request: streamed PCM chunks, then `SynthDone` (or an `Error`).
async fn synth(
    client: reqwest::Client,
    base: String,
    id: u64,
    text: String,
    voice: String,
    news: mpsc::UnboundedSender<WorkerNews>,
    done: mpsc::UnboundedSender<u64>,
) {
    let send = |m: FromWorker| {
        let _ = news.send(WorkerNews::Msg(Role::Tts, m));
    };
    match stream(&client, &base, id, &text, &voice, &send).await {
        Ok(()) => send(FromWorker::SynthDone { id }),
        Err(message) => send(FromWorker::Error {
            id: Some(id),
            code: ErrorCode::Engine,
            message,
        }),
    }
    let _ = done.send(id);
}

async fn stream(
    client: &reqwest::Client,
    base: &str,
    id: u64,
    text: &str,
    voice: &str,
    send: &impl Fn(FromWorker),
) -> Result<(), String> {
    let voice = if voice.trim().is_empty() {
        "default"
    } else {
        voice.trim()
    };
    let body = serde_json::json!({
        "model": "phonon",
        "input": text,
        "voice": voice,
        "response_format": "pcm",
    });
    let mut resp = client
        .post(format!("{base}/v1/audio/speech"))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("speech server: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("speech server answered {status}: {text}"));
    }
    let mut pending: Vec<u8> = Vec::new();
    let mut samples: Vec<f32> = Vec::new();
    while let Some(bytes) = resp
        .chunk()
        .await
        .map_err(|e| format!("speech server: {e}"))?
    {
        pending.extend_from_slice(&bytes);
        let whole = pending.len() / 2 * 2;
        samples.extend(
            pending[..whole]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0),
        );
        pending.drain(..whole);
        if samples.len() >= MIN_CHUNK {
            send(FromWorker::Pcm {
                id,
                sample_rate: PCM_RATE,
                samples: std::mem::take(&mut samples),
            });
        }
    }
    if !samples.is_empty() {
        send(FromWorker::Pcm {
            id,
            sample_rate: PCM_RATE,
            samples,
        });
    }
    Ok(())
}
