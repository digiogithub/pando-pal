//! The `pal daemon` process: config, single-instance guard and the IPC server.
//!
//! M0 skeleton: it only holds the state (visibility, mode) that the overlay, voice supervisor
//! and Pando conversation will drive in later milestones.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use pal_config::Config;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tracing::{debug, info, warn};

use crate::ipc::{self, Command, MAX_LINE_BYTES, Mode, Paths, Request, Response, State};

/// Mutable daemon state shared by connections.
#[derive(Debug)]
struct Shared {
    visible: bool,
    mode: Mode,
    config: Config,
    config_path: PathBuf,
    started: Instant,
}

impl Shared {
    fn snapshot(&self) -> State {
        State {
            visible: self.visible,
            mode: self.mode,
            colour: self.config.colour.as_str().to_owned(),
            pid: std::process::id(),
            uptime_secs: self.started.elapsed().as_secs(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            config_path: self.config_path.clone(),
        }
    }

    /// Applies one command. The real actions (overlay, voice) plug in here later.
    fn apply(&mut self, cmd: Command) -> State {
        match cmd {
            Command::Show => self.visible = true,
            Command::Hide => self.visible = false,
            Command::Toggle => self.visible = !self.visible,
            Command::Talk => {
                // Push-to-talk toggle: talking always shows the character.
                self.visible = true;
                self.mode = match self.mode {
                    Mode::Listening => Mode::Idle,
                    _ => Mode::Listening,
                };
            }
            Command::Status => {}
        }
        self.snapshot()
    }
}

type SharedState = Arc<Mutex<Shared>>;

/// Holds the single-instance lock and removes the socket on drop.
#[derive(Debug)]
struct Guard {
    _lock: File,
    socket: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.socket)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(socket = %self.socket.display(), "cannot remove socket: {e}");
        }
    }
}

/// Takes the lock file (another daemon holds it => error), then removes a stale socket.
fn acquire(paths: &Paths) -> Result<Guard> {
    if let Some(dir) = paths.socket.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)
        .with_context(|| format!("opening lock {}", paths.lock.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            bail!(
                "another pal daemon is already running (lock {} is held)",
                paths.lock.display()
            )
        }
        Err(fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("locking {}", paths.lock.display()));
        }
    }
    // We own the lock, so anything at the socket path is left over from a dead daemon.
    remove_stale_socket(&paths.socket)?;
    Ok(Guard {
        _lock: lock,
        socket: paths.socket.clone(),
    })
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            info!(socket = %path.display(), "removing stale socket");
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))
        }
        Ok(_) => bail!(
            "{} exists and is not a socket; refusing to replace it",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("checking {}", path.display())),
    }
}

/// Entry point of `pal daemon`.
pub fn run() -> Result<()> {
    let (config, config_path) = Config::load_default().context("loading config")?;
    info!(path = %config_path.display(), colour = config.colour.as_str(), "config loaded");
    let paths = ipc::paths().map_err(anyhow::Error::msg)?;
    let guard = acquire(&paths)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting tokio")?;
    let shared = Arc::new(Mutex::new(Shared {
        visible: true,
        mode: Mode::Idle,
        config,
        config_path,
        started: Instant::now(),
    }));
    let res = rt.block_on(serve(&paths.socket, shared));
    drop(guard);
    res
}

async fn serve(socket: &Path, shared: SharedState) -> Result<()> {
    let listener =
        UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    // $XDG_RUNTIME_DIR is 0700 already; 0600 on the socket is defence in depth.
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 0600 {}", socket.display()))?;
    info!(socket = %socket.display(), pid = std::process::id(), "pal daemon listening");

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing SIGTERM handler")?;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle(stream, shared).await {
                            debug!("connection ended: {e:#}");
                        }
                    });
                }
                Err(e) => warn!("accept failed: {e}"),
            },
            _ = tokio::signal::ctrl_c() => { info!("SIGINT, shutting down"); break; }
            _ = term.recv() => { info!("SIGTERM, shutting down"); break; }
        }
    }
    Ok(())
}

/// Serves request lines on one connection until EOF.
async fn handle(stream: UnixStream, shared: SharedState) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    let mut line = String::new();
    loop {
        line.clear();
        // +1 so an over-long line is detected instead of silently split.
        let n = (&mut rd)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_line(&mut line)
            .await?;
        if n == 0 {
            return Ok(());
        }
        let too_long = n > MAX_LINE_BYTES;
        let resp = if too_long {
            Response::err(ipc::ProtoError::TooLong.to_string())
        } else {
            respond(line.trim_end(), &shared)
        };
        wr.write_all(ipc::encode(&resp)?.as_bytes()).await?;
        if too_long {
            return Ok(());
        }
    }
}

fn respond(line: &str, shared: &SharedState) -> Response {
    match ipc::decode_request(line) {
        Ok(Request { cmd, .. }) => {
            let Ok(mut s) = shared.lock() else {
                return Response::err("daemon state poisoned");
            };
            let state = s.apply(cmd);
            if cmd != Command::Status {
                info!(
                    ?cmd,
                    visible = state.visible,
                    mode = state.mode.as_str(),
                    "command"
                );
            } else {
                debug!("status");
            }
            Response::ok(state)
        }
        Err(e) => {
            warn!("bad request: {e}");
            Response::err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        Shared {
            visible: true,
            mode: Mode::Idle,
            config: Config::default(),
            config_path: PathBuf::from("/x/config.toml"),
            started: Instant::now(),
        }
    }

    #[test]
    fn commands_change_state() {
        let mut s = shared();
        assert!(!s.apply(Command::Hide).visible);
        assert!(s.apply(Command::Toggle).visible);
        assert!(!s.apply(Command::Toggle).visible);
        let st = s.apply(Command::Talk);
        assert!(st.visible);
        assert_eq!(st.mode, Mode::Listening);
        assert_eq!(s.apply(Command::Talk).mode, Mode::Idle);
        assert_eq!(s.apply(Command::Status).colour, "alamo");
    }

    #[test]
    fn respond_reports_errors() {
        let s: SharedState = Arc::new(Mutex::new(shared()));
        let r = respond("{\"v\":9,\"cmd\":\"show\"}", &s);
        assert!(!r.ok);
        assert!(r.error.is_some_and(|e| e.contains("version 9")));
        assert!(respond("{\"v\":1,\"cmd\":\"hide\"}", &s).ok);
    }

    #[test]
    fn single_instance_and_stale_socket() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths {
            socket: dir.path().join("pal.sock"),
            lock: dir.path().join("pal.lock"),
        };
        // A stale socket from a dead daemon is removed.
        drop(std::os::unix::net::UnixListener::bind(&paths.socket)?);
        assert!(paths.socket.exists());
        let g = acquire(&paths)?;
        assert!(!paths.socket.exists());
        // A second daemon is refused while the first holds the lock.
        assert!(acquire(&paths).is_err());
        drop(g);
        assert!(acquire(&paths).is_ok());
        // A regular file at the socket path is never deleted.
        fs::write(&paths.socket, b"keep")?;
        assert!(acquire(&paths).is_err());
        Ok(())
    }
}
