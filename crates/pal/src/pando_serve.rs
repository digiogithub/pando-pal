//! The `pando serve` Pal runs itself, in the folder chosen in `[pando_serve]`.
//!
//! Pando takes its configuration from its working directory, so one server per folder is how
//! Pal changes assistant. [`ServeProcess`] is one such server: started on a free loopback
//! port, located through Pando's instance registry (by folder and port, or by pid), probed with
//! `/health`, and stopped with SIGTERM. Pal only ever stops the process it started here: a
//! Pando run by the user or by another program is never touched.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pal_config::Config;
use pando_client::Discovery;
use pando_client::discovery::{DEFAULT_REGISTRY_DIR, read_registry};
use tokio::process::{Child, Command};

/// Longest wait for a server to answer (a first start in a folder creates its database).
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const READY_POLL: Duration = Duration::from_millis(150);
/// SIGTERM → SIGKILL. Pando's own watchdog force-exits after 6 s.
const STOP_TIMEOUT: Duration = Duration::from_secs(7);
/// How much of the log's end is searched for the reason of a failed start.
const LOG_TAIL_BYTES: u64 = 4096;
/// Variables that would make `pando serve` behave as the child of another Pando (Pal may have
/// been started from one of its terminals).
const PARENT_ENV: [&str; 5] = [
    "PANDO_PARENT_INSTANCE",
    "PANDO_PARENT_PID",
    "PANDO_PROJECT_ID",
    "PANDO_CHILD_API_TOKEN",
    "PANDO_PUBLIC_BASE",
];

/// What to run and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeSpec {
    /// Configured `pando` binary (`None` = look it up).
    pub command: Option<PathBuf>,
    /// Working directory.
    pub dir: PathBuf,
    /// Receives the server's output (truncated at every start).
    pub log: PathBuf,
    /// Pando's instance registry.
    pub registry_dir: PathBuf,
    /// `https`, always, for a real `pando serve`.
    pub scheme: &'static str,
}

impl ServeSpec {
    /// The server `cfg` asks for; `None` when no folder is active.
    pub fn from_config(cfg: &Config, data_dir: &Path) -> Option<Self> {
        Some(Self {
            command: cfg.pando_serve.command.clone(),
            dir: cfg.pando_serve.active.clone()?,
            log: data_dir.join("pando-serve.log"),
            registry_dir: PathBuf::from(DEFAULT_REGISTRY_DIR),
            scheme: "https",
        })
    }
}

/// `pando`: configured path → `PATH` → the usual per-user places, because a session started
/// at login often has a shorter `PATH` than a terminal.
pub fn locate_pando(configured: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = configured {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!("pando: configured path {} not found", p.display()))
        };
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(b) = directories::BaseDirs::new() {
        dirs.push(b.home_dir().join("bin"));
        dirs.push(b.home_dir().join(".local/bin"));
    }
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.into_iter()
        .map(|d| d.join("pando"))
        .find(|p| p.is_file())
        .ok_or_else(|| "pando not found (PATH, ~/bin, ~/.local/bin, /usr/local/bin)".to_owned())
}

/// The CA that signs the certificate of a Pando started from this environment:
/// `$XDG_CONFIG_HOME/pando/tls/ca.crt`, else `~/.config/pando/tls/ca.crt`.
pub fn ca_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("pando/tls/ca.crt"))
        .or_else(pando_client::auth::default_ca_path)
}

/// A running (or starting) `pando serve`. Call [`stop`](Self::stop) to end it; dropping it
/// only sends SIGTERM.
#[derive(Debug)]
pub struct ServeProcess {
    child: Child,
    pid: u32,
    port: u16,
    spec: ServeSpec,
}

impl ServeProcess {
    /// Starts the server. It answers requests once [`wait_ready`](Self::wait_ready) returns.
    pub fn spawn(spec: ServeSpec) -> Result<Self, String> {
        if !spec.dir.is_absolute() {
            return Err(format!("{}: the path must be absolute", spec.dir.display()));
        }
        if !spec.dir.is_dir() {
            return Err(format!("folder {} not found", spec.dir.display()));
        }
        let bin = locate_pando(spec.command.as_deref())?;
        let port = free_port().map_err(|e| format!("no free port: {e}"))?;
        let log = open_log(&spec.log).map_err(|e| format!("{}: {e}", spec.log.display()))?;
        let err_log = log.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(&bin);
        cmd.args(["serve", "--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .current_dir(&spec.dir)
            // `current_dir` does not update it, and programs may trust it.
            .env("PWD", &spec.dir)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err_log)
            // Own group: Ctrl+C on `pal daemon` must not stop it behind our back.
            .process_group(0);
        for var in PARENT_ENV {
            cmd.env_remove(var);
        }
        let parent = std::process::id();
        // SAFETY: the closure runs between fork and exec and only makes async-signal-safe
        // system calls (prctl, getppid); it allocates nothing.
        unsafe {
            cmd.pre_exec(move || {
                // Never outlive the daemon, even when it is killed. The signal follows the
                // thread that forked: the daemon spawns from a runtime worker thread, which
                // lives as long as the runtime.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if u32::try_from(libc::getppid()) != Ok(parent) {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
        let pid = child.id().ok_or("pando serve exited at once")?;
        tracing::info!(pid, port, dir = %spec.dir.display(), bin = %bin.display(), "pando serve started");
        Ok(Self {
            child,
            pid,
            port,
            spec,
        })
    }

    /// Waits until the server answers `/health` and returns its base URL. Safe to cancel.
    pub async fn wait_ready(&mut self) -> Result<String, String> {
        let mut last = "it did not register".to_owned();
        match tokio::time::timeout(READY_TIMEOUT, self.poll_ready(&mut last)).await {
            Ok(r) => r,
            Err(_) => Err(format!(
                "pando serve not ready after {} s: {last}",
                READY_TIMEOUT.as_secs()
            )),
        }
    }

    /// `last` receives why the latest probe failed.
    async fn poll_ready(&mut self, last: &mut String) -> Result<String, String> {
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(match last_log_line(&self.spec.log) {
                    Some(line) => format!("pando serve failed ({status}): {line}"),
                    None => format!("pando serve failed ({status})"),
                });
            }
            if let Some(port) = self.registered_port() {
                // Read each time: the very first `pando serve` creates this CA.
                let ca =
                    ca_path().and_then(|p| pando_client::auth::load_local_ca(&p).ok().flatten());
                let probe = Discovery {
                    root_certificate_pem: ca,
                    ..Discovery::default()
                };
                let url = format!("{}://127.0.0.1:{port}", self.spec.scheme);
                match probe.probe(&url).await {
                    Ok(_) => return Ok(url),
                    Err(e) => *last = e.to_string(),
                }
            }
            tokio::time::sleep(READY_POLL).await;
        }
    }

    /// The port our process announced. Pando moves to another port when the requested one was
    /// taken meanwhile, so the requested port alone could belong to somebody else.
    fn registered_port(&self) -> Option<u16> {
        let entries = read_registry(&self.spec.registry_dir);
        entries
            .iter()
            // The normal case, also when `pando` is a wrapper script (another pid).
            .find(|e| e.web_port == self.port && Path::new(&e.path) == self.spec.dir)
            .or_else(|| entries.iter().find(|e| e.web_port > 0 && e.pid == self.pid))
            .map(|e| e.web_port)
    }

    /// Resolves when the server ends by itself, with the reason. Safe to cancel.
    pub async fn exited(&mut self) -> String {
        match self.child.wait().await {
            Ok(status) => format!("pando serve stopped ({status})"),
            Err(e) => format!("pando serve: {e}"),
        }
    }

    /// SIGTERM, then SIGKILL to its whole group when it does not finish in time.
    pub async fn stop(mut self) {
        if let Ok(Some(_)) = self.child.try_wait() {
            return;
        }
        self.signal(libc::SIGTERM);
        if tokio::time::timeout(STOP_TIMEOUT, self.child.wait())
            .await
            .is_err()
        {
            tracing::warn!(pid = self.pid, "pando serve ignored SIGTERM, killing it");
            if let Ok(pid) = libc::pid_t::try_from(self.pid) {
                // SAFETY: plain system call. The child is not reaped yet, so its pid (also its
                // group id, see `process_group(0)`) cannot have been reused.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = self.child.wait().await;
        }
        tracing::info!(pid = self.pid, dir = %self.spec.dir.display(), "pando serve stopped");
    }

    /// Signals the server unless it was already reaped (its pid may then be someone else's).
    fn signal(&self, sig: libc::c_int) {
        if let Some(pid) = self.child.id().and_then(|p| libc::pid_t::try_from(p).ok()) {
            // SAFETY: plain system call on our own unreaped child.
            unsafe { libc::kill(pid, sig) };
        }
    }
}

impl Drop for ServeProcess {
    fn drop(&mut self) {
        self.signal(libc::SIGTERM);
    }
}

/// A loopback port that is free right now.
fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port())
}

fn open_log(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Append mode: stdout and stderr share the file without overwriting each other.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.set_len(0)?;
    Ok(file)
}

/// The last non-empty line of the log, shortened for a status line.
fn last_log_line(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(LOG_TAIL_BYTES)))
        .ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    type Res = Result<(), Box<dyn std::error::Error>>;

    /// A fake `pando` running `body`; `$REG` is the registry dir.
    fn spec(root: &Path, body: &str) -> Result<ServeSpec, std::io::Error> {
        let (reg, dir) = (root.join("reg"), root.join("folder"));
        std::fs::create_dir_all(&reg)?;
        std::fs::create_dir_all(&dir)?;
        let bin = root.join("pando");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\nREG='{}'\n{body}\n", reg.display()),
        )?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
        Ok(ServeSpec {
            command: Some(bin),
            dir,
            log: root.join("log/serve.log"),
            registry_dir: reg,
            scheme: "http",
        })
    }

    /// Answers every request with a healthy `/health`.
    async fn health_server() -> std::io::Result<u16> {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = l.local_addr()?.port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = s.read(&mut buf).await;
                    let body = r#"{"status":"healthy","version":"v1.11.0"}"#;
                    let _ = s
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        Ok(port)
    }

    fn alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    #[tokio::test]
    async fn starts_in_the_folder_and_stops() -> Res {
        let d = tempfile::tempdir()?;
        let port = health_server().await?;
        // Announces another port than the requested one, as Pando does when that is taken.
        let s = spec(
            d.path(),
            &format!(
                "pwd > cwd.txt; echo \"$@\" > args.txt; echo \"p=$PANDO_PARENT_INSTANCE\" > env.txt\n\
                 echo \"{{\\\"pid\\\":$$,\\\"web_port\\\":{port}}}\" > $REG/x.json\nexec sleep 60"
            ),
        )?;
        let dir = s.dir.clone();
        let mut p = ServeProcess::spawn(s)?;
        assert_eq!(p.wait_ready().await?, format!("http://127.0.0.1:{port}"));
        assert_eq!(
            std::fs::read_to_string(dir.join("cwd.txt"))?.trim(),
            std::fs::canonicalize(&dir)?.to_string_lossy()
        );
        let args = std::fs::read_to_string(dir.join("args.txt"))?;
        assert!(
            args.starts_with("serve --host 127.0.0.1 --port "),
            "{args:?}"
        );
        assert_eq!(std::fs::read_to_string(dir.join("env.txt"))?, "p=\n");
        let pid = p.pid;
        assert!(alive(pid));
        p.stop().await;
        assert!(!alive(pid));
        Ok(())
    }

    #[tokio::test]
    async fn failed_start_reports_the_last_log_line() -> Res {
        let d = tempfile::tempdir()?;
        let s = spec(d.path(), "echo starting; echo 'bad config' >&2; exit 3")?;
        let mut p = ServeProcess::spawn(s)?;
        let e = p.wait_ready().await.err().unwrap_or_default();
        assert!(e.contains("bad config") && e.contains('3'), "{e}");
        Ok(())
    }

    #[test]
    fn bad_specs_are_refused() -> Res {
        let d = tempfile::tempdir()?;
        let mut s = spec(d.path(), "exit 0")?;
        s.dir = d.path().join("missing");
        let e = ServeProcess::spawn(s.clone()).err().unwrap_or_default();
        assert!(e.contains("not found"), "{e}");
        s.dir = PathBuf::from("relative");
        let e = ServeProcess::spawn(s).err().unwrap_or_default();
        assert!(e.contains("absolute"), "{e}");
        assert!(locate_pando(Some(&d.path().join("nope"))).is_err());
        Ok(())
    }
}
