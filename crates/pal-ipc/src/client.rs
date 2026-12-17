//! IPC client used by `pal talk|toggle|show|hide|status|ask|say|memory`. Blocking std I/O: no runtime needed.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate as ipc;
use crate::{Command, MAX_LINE_BYTES, Request, Response};

const TIMEOUT: Duration = Duration::from_secs(3);
/// `ask` / `say` wait for the whole turn (Pando can take a while).
const TURN_TIMEOUT: Duration = Duration::from_secs(240);
/// A voice sample: up to 8 s waiting for speech, 10 s of speech, the embedding.
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The speaker model download (28 MB).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Client failures, each with its own exit code.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("pal daemon is not running (no socket at {0}); start it with `pal daemon`")]
    NotRunning(String),
    #[error("{0}")]
    Setup(String),
    #[error("IPC error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC error: {0}")]
    Proto(#[from] ipc::ProtoError),
    #[error("daemon refused the command: {0}")]
    Refused(String),
}

impl ClientError {
    /// Exit codes: 3 = daemon not running, 4 = IPC failure, 5 = refused, 1 = other.
    pub fn exit_code(&self) -> u8 {
        match self {
            ClientError::NotRunning(_) => 3,
            ClientError::Io(_) | ClientError::Proto(_) => 4,
            ClientError::Refused(_) => 5,
            ClientError::Setup(_) => 1,
        }
    }
}

/// Sends one command and returns the daemon's successful response.
pub fn send(cmd: Command) -> Result<Response, ClientError> {
    let paths = ipc::paths().map_err(ClientError::Setup)?;
    let sock = paths.socket.display().to_string();
    let stream = match UnixStream::connect(&paths.socket) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(ClientError::NotRunning(sock));
        }
        Err(e) => return Err(e.into()),
    };
    let read_timeout = match &cmd {
        Command::Ask { .. } | Command::Say { .. } => TURN_TIMEOUT,
        Command::Speaker { op } if op == "sample" || op == "test" => SAMPLE_TIMEOUT,
        Command::Speaker { op } if op == "download" => DOWNLOAD_TIMEOUT,
        _ => TIMEOUT,
    };
    stream.set_read_timeout(Some(read_timeout))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    (&stream).write_all(ipc::encode(&Request::new(cmd))?.as_bytes())?;

    let mut line = String::new();
    BufReader::new(&stream)
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_line(&mut line)?;
    if line.is_empty() {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    let resp = ipc::decode_response(line.trim_end())?;
    if !resp.ok {
        return Err(ClientError::Refused(
            resp.error.unwrap_or_else(|| "unknown error".to_owned()),
        ));
    }
    Ok(resp)
}
