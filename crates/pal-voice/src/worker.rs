//! Supervisor of one voice worker process (`pando-stt` or `pando-tts`), tokio flavour of
//! pando-assistant's `app/src/voice/supervisor.rs`.
//!
//! One task per worker: launch the child, `Hello` handshake (version and role checked), send
//! the load request (`LoadStt` / `LoadTts`), wait for `Ready` (60 s deadline), then forward
//! requests from the engine and every [`FromWorker`] message back to it. When the process dies
//! it is relaunched with exponential backoff. A protocol version mismatch, a wrong role or a
//! model that cannot be loaded are permanent: restarting would not fix them.
//!
//! The handshake asks for the newest protocol ([`PROTOCOL_VERSION`], 3 = speaker embeddings).
//! A worker that only speaks v2 refuses it; the supervisor then relaunches it once with v2, so
//! an older `pando-stt` keeps working without the speaker messages.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use voice_proto::{
    ErrorCode, FrameDecoder, FromWorker, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, Role, ToWorker,
};

/// How long a worker has to answer `Hello` and load its model.
const READY_DEADLINE: Duration = Duration::from_secs(60);
/// Grace period for a clean exit after `Shutdown` before the process is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

/// Exponential restart backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// First delay.
    pub initial: Duration,
    /// Cap.
    pub max: Duration,
    /// Consecutive failures after which the supervisor gives up.
    pub max_failures: u32,
    /// A run that lasted this long resets the failure counter.
    pub healthy_after: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(30),
            max_failures: 6,
            healthy_after: Duration::from_secs(10),
        }
    }
}

impl Backoff {
    /// Delay before relaunching after `failures` consecutive failures (1-based).
    #[must_use]
    pub fn delay(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        self.initial.saturating_mul(1 << shift).min(self.max)
    }
}

/// How to start one worker.
#[derive(Debug, Clone)]
pub(crate) struct WorkerSpec {
    pub role: Role,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// `LoadStt` or `LoadTts`, sent right after the handshake.
    pub load: ToWorker,
    pub backoff: Backoff,
}

/// What a worker task reports to the engine.
#[derive(Debug)]
pub(crate) enum WorkerNews {
    /// Handshake done (at this protocol version) and model loaded.
    Ready(Role, u16),
    /// The incarnation ended; `fatal` means no restart will follow.
    Down {
        role: Role,
        reason: String,
        fatal: bool,
    },
    /// A protocol message (`Hello` and `Ready` are consumed by the supervisor).
    Msg(Role, FromWorker),
}

/// Handle used by the engine to send requests. Dropping it shuts the worker down.
#[derive(Debug)]
pub(crate) struct WorkerHandle {
    tx: mpsc::UnboundedSender<ToWorker>,
}

impl WorkerHandle {
    pub(crate) fn new(tx: mpsc::UnboundedSender<ToWorker>) -> Self {
        Self { tx }
    }

    /// Queue a request for the current incarnation (dropped if it dies first).
    pub fn send(&self, msg: ToWorker) {
        let _ = self.tx.send(msg);
    }
}

/// Start supervising `spec` on the current tokio runtime.
pub(crate) fn spawn_worker(
    spec: WorkerSpec,
    news: mpsc::UnboundedSender<WorkerNews>,
) -> (WorkerHandle, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let join = tokio::spawn(supervise(spec, rx, news));
    (WorkerHandle { tx }, join)
}

/// How one incarnation ended.
enum Ended {
    /// The engine dropped its handle.
    Shutdown,
    /// Died; restart with backoff.
    Died(String),
    /// Refused for good (version mismatch, wrong role, model load failure).
    Fatal(String),
    /// The worker refused the protocol version Pal asked for.
    Version(String),
}

async fn supervise(
    spec: WorkerSpec,
    mut rx: mpsc::UnboundedReceiver<ToWorker>,
    news: mpsc::UnboundedSender<WorkerNews>,
) {
    let role = spec.role;
    let mut failures = 0_u32;
    let mut hello = PROTOCOL_VERSION;
    loop {
        let started = Instant::now();
        let ended = match launch(&spec) {
            Ok(child) => serve(&spec, hello, child, &mut rx, &news).await,
            Err(e) => Ended::Died(format!("could not launch {}: {e}", spec.program.display())),
        };
        let reason = match ended {
            Ended::Shutdown => return,
            Ended::Version(reason) if hello > MIN_PROTOCOL_VERSION => {
                tracing::info!(
                    ?role,
                    hello,
                    "older voice worker ({reason}); retrying with v{MIN_PROTOCOL_VERSION}"
                );
                hello = MIN_PROTOCOL_VERSION;
                continue;
            }
            Ended::Fatal(reason) | Ended::Version(reason) => {
                tracing::warn!(?role, "voice worker refused: {reason}");
                let _ = news.send(WorkerNews::Down {
                    role,
                    reason,
                    fatal: true,
                });
                return;
            }
            Ended::Died(reason) => reason,
        };
        if started.elapsed() >= spec.backoff.healthy_after {
            failures = 0;
        }
        failures += 1;
        let fatal = failures >= spec.backoff.max_failures;
        tracing::warn!(?role, failures, fatal, "voice worker down: {reason}");
        let _ = news.send(WorkerNews::Down {
            role,
            reason,
            fatal,
        });
        if fatal {
            return;
        }
        // Back off; requests sent meanwhile are dropped (the engine knows the worker is down).
        let sleep = tokio::time::sleep(spec.backoff.delay(failures));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => break,
                m = rx.recv() => if m.is_none() { return },
            }
        }
    }
}

fn launch(spec: &WorkerSpec) -> std::io::Result<Child> {
    let mut child = Command::new(&spec.program)
        .args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(stderr) = child.stderr.take() {
        let role = spec.role;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(?role, "worker: {line}");
            }
        });
    }
    Ok(child)
}

async fn serve(
    spec: &WorkerSpec,
    hello: u16,
    mut child: Child,
    rx: &mut mpsc::UnboundedReceiver<ToWorker>,
    news: &mpsc::UnboundedSender<WorkerNews>,
) -> Ended {
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Ended::Died("worker stdio not piped".into());
    };
    // Writer task: big frames (audio) never block the reader, so the two pipes cannot deadlock.
    let (wtx, mut wrx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        while let Some(frame) = wrx.recv().await {
            if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
                return;
            }
        }
    });
    let send = |m: &ToWorker| -> bool {
        match voice_proto::encode_frame(m) {
            Ok(f) => wtx.send(f).is_ok(),
            Err(e) => {
                tracing::warn!("cannot encode {m:?}: {e}");
                true
            }
        }
    };

    let ended = 'conv: {
        if !send(&ToWorker::Hello { version: hello }) {
            break 'conv Ended::Died("could not write the handshake".into());
        }
        let mut dec = FrameDecoder::new();
        let mut buf = vec![0u8; 64 * 1024];
        let (mut greeted, mut ready) = (false, false);
        let mut version = hello;
        let deadline = tokio::time::Instant::now() + READY_DEADLINE;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline), if !ready => {
                    break 'conv Ended::Died("the worker did not become ready in time".into());
                }
                cmd = rx.recv() => match cmd {
                    None => break 'conv Ended::Shutdown,
                    Some(cmd) => {
                        if !ready {
                            continue;
                        }
                        if !send(&cmd) {
                            break 'conv Ended::Died("the worker closed its input".into());
                        }
                    }
                },
                n = stdout.read(&mut buf) => {
                    let n = match n {
                        Ok(0) => break 'conv Ended::Died(exit_reason(&mut child).await),
                        Ok(n) => n,
                        Err(e) => break 'conv Ended::Died(format!("read error: {e}")),
                    };
                    dec.push(buf.get(..n).unwrap_or_default());
                    loop {
                        let msg = match dec.next_msg::<FromWorker>() {
                            Ok(Some(m)) => m,
                            Ok(None) => break,
                            Err(e) => break 'conv Ended::Died(format!("protocol error: {e}")),
                        };
                        match msg {
                            FromWorker::Hello { version: v, role } if !greeted => {
                                if let Err((_, why)) = voice_proto::check_version(v) {
                                    break 'conv Ended::Fatal(why);
                                }
                                if v > hello {
                                    break 'conv Ended::Fatal(format!(
                                        "asked for protocol v{hello}, the worker answered v{v}"
                                    ));
                                }
                                version = v;
                                if role != spec.role {
                                    break 'conv Ended::Fatal(format!(
                                        "expected a {:?} worker, got {role:?}",
                                        spec.role
                                    ));
                                }
                                greeted = true;
                                if !send(&spec.load) {
                                    break 'conv Ended::Died("could not write the load request".into());
                                }
                            }
                            FromWorker::Ready if greeted && !ready => {
                                ready = true;
                                let _ = news.send(WorkerNews::Ready(spec.role, version));
                            }
                            FromWorker::Error { code, message, .. } if !ready => {
                                let why = format!("{code:?}: {message}");
                                break 'conv match code {
                                    ErrorCode::VersionMismatch if !greeted => Ended::Version(why),
                                    ErrorCode::VersionMismatch | ErrorCode::ModelLoad => Ended::Fatal(why),
                                    _ => Ended::Died(why),
                                };
                            }
                            other if ready => {
                                let _ = news.send(WorkerNews::Msg(spec.role, other));
                            }
                            other => tracing::debug!(role = ?spec.role, "ignored before ready: {other:?}"),
                        }
                    }
                }
            }
        }
    };

    if matches!(ended, Ended::Shutdown) {
        let _ = send(&ToWorker::Shutdown);
        drop(wtx);
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, writer).await;
        if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
            .await
            .is_ok()
        {
            return ended;
        }
    } else {
        writer.abort();
    }
    let _ = child.kill().await;
    ended
}

async fn exit_reason(child: &mut Child) -> String {
    match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
        Ok(Ok(status)) => format!("the worker exited ({status})"),
        _ => "the worker closed its output".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let b = Backoff::default();
        assert_eq!(b.delay(1), Duration::from_millis(500));
        assert_eq!(b.delay(2), Duration::from_secs(1));
        assert_eq!(b.delay(3), Duration::from_secs(2));
        assert_eq!(b.delay(30), Duration::from_secs(30));
    }
}
