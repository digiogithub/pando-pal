//! CLI <-> daemon protocol: one JSON object per line over a Unix socket.
//!
//! Every request and response carries `v` (the protocol version). The daemon answers each
//! request line with exactly one response line; a version it does not speak is answered with
//! an error response, never by closing the socket silently.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Current protocol version.
pub const PROTOCOL_VERSION: u16 = 1;

/// Upper bound for one request/response line, newline included.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// Socket file name inside `$XDG_RUNTIME_DIR`.
pub const SOCKET_NAME: &str = "pando-pal.sock";

/// Lock file name inside `$XDG_RUNTIME_DIR` (single-instance guard).
pub const LOCK_NAME: &str = "pando-pal.lock";

/// Environment override for the socket path (tests, several instances while developing).
pub const SOCKET_ENV: &str = "PANDO_PAL_SOCKET";

/// What the client asks the daemon to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Start talking (or stop, when already listening): the hotkey action.
    Talk,
    /// Flip visibility.
    Toggle,
    Show,
    Hide,
    /// Report the daemon state.
    Status,
}

/// One request line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub v: u16,
    #[serde(flatten)]
    pub cmd: Command,
}

impl Request {
    pub fn new(cmd: Command) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            cmd,
        }
    }
}

/// What the character is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Idle,
    Listening,
    Thinking,
    Speaking,
    Sleeping,
    Offline,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Idle => "idle",
            Mode::Listening => "listening",
            Mode::Thinking => "thinking",
            Mode::Speaking => "speaking",
            Mode::Sleeping => "sleeping",
            Mode::Offline => "offline",
        }
    }
}

/// Daemon state as reported by `status` (and returned by every successful command).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub visible: bool,
    pub mode: Mode,
    pub colour: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub version: String,
    pub config_path: PathBuf,
}

/// One response line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub v: u16,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(state: State) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            state: Some(state),
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            state: None,
            error: Some(msg.into()),
        }
    }
}

/// Protocol-level errors.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("malformed message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported protocol version {got} (this build speaks {PROTOCOL_VERSION})")]
    Version { got: u16 },
    #[error("message longer than {MAX_LINE_BYTES} bytes")]
    TooLong,
}

/// Serialises `msg` as one line (trailing `\n`).
pub fn encode<T: Serialize>(msg: &T) -> Result<String, ProtoError> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    Ok(line)
}

/// Peeks the version first so that a future request shape still gets a clean version error.
fn check_version(line: &str) -> Result<(), ProtoError> {
    #[derive(Deserialize)]
    struct Versioned {
        v: u16,
    }
    let Versioned { v } = serde_json::from_str(line)?;
    if v != PROTOCOL_VERSION {
        return Err(ProtoError::Version { got: v });
    }
    Ok(())
}

/// Parses one request line (with or without the trailing newline).
pub fn decode_request(line: &str) -> Result<Request, ProtoError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    check_version(line)?;
    Ok(serde_json::from_str(line)?)
}

/// Parses one response line.
pub fn decode_response(line: &str) -> Result<Response, ProtoError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong);
    }
    check_version(line)?;
    Ok(serde_json::from_str(line)?)
}

/// Where the socket and the lock file live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub socket: PathBuf,
    pub lock: PathBuf,
}

/// `$PANDO_PAL_SOCKET`, else `$XDG_RUNTIME_DIR/pando-pal.sock`. The lock sits next to the socket.
pub fn paths() -> Result<Paths, String> {
    let socket = match std::env::var_os(SOCKET_ENV).filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None => {
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "XDG_RUNTIME_DIR is not set".to_owned())?;
            PathBuf::from(dir).join(SOCKET_NAME)
        }
    };
    let lock = socket.with_file_name(match socket.file_name() {
        Some(n) if n != SOCKET_NAME => format!("{}.lock", n.to_string_lossy()),
        _ => LOCK_NAME.to_owned(),
    });
    Ok(Paths { socket, lock })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State {
            visible: true,
            mode: Mode::Listening,
            colour: "coral".to_owned(),
            pid: 42,
            uptime_secs: 7,
            version: "0.1.0".to_owned(),
            config_path: PathBuf::from("/home/u/.config/pando-pal/config.toml"),
        }
    }

    #[test]
    fn request_wire_format() -> Result<(), ProtoError> {
        let line = encode(&Request::new(Command::Status))?;
        assert_eq!(line, "{\"v\":1,\"cmd\":\"status\"}\n");
        Ok(())
    }

    #[test]
    fn request_roundtrip_all_commands() -> Result<(), ProtoError> {
        for cmd in [
            Command::Talk,
            Command::Toggle,
            Command::Show,
            Command::Hide,
            Command::Status,
        ] {
            let line = encode(&Request::new(cmd))?;
            assert!(line.ends_with('\n'));
            assert_eq!(line.matches('\n').count(), 1);
            assert_eq!(decode_request(&line)?, Request::new(cmd));
        }
        Ok(())
    }

    #[test]
    fn response_roundtrip() -> Result<(), ProtoError> {
        let ok = Response::ok(state());
        assert_eq!(decode_response(&encode(&ok)?)?, ok);
        let err = Response::err("nope");
        let line = encode(&err)?;
        assert!(!line.contains("state"));
        assert_eq!(decode_response(&line)?, err);
        Ok(())
    }

    #[test]
    fn mode_wire_names() -> Result<(), ProtoError> {
        let line = encode(&Response::ok(state()))?;
        assert!(line.contains("\"mode\":\"listening\""));
        assert_eq!(Mode::Listening.as_str(), "listening");
        Ok(())
    }

    #[test]
    fn rejects_other_versions() {
        let e = decode_request("{\"v\":2,\"cmd\":\"status\"}");
        assert!(matches!(e, Err(ProtoError::Version { got: 2 })));
        let e = decode_response("{\"v\":0,\"ok\":true}");
        assert!(matches!(e, Err(ProtoError::Version { got: 0 })));
    }

    #[test]
    fn rejects_garbage_and_unknown_commands() {
        assert!(matches!(decode_request("hello"), Err(ProtoError::Json(_))));
        assert!(matches!(
            decode_request("{\"cmd\":\"status\"}"),
            Err(ProtoError::Json(_))
        ));
        assert!(matches!(
            decode_request("{\"v\":1,\"cmd\":\"rm -rf\"}"),
            Err(ProtoError::Json(_))
        ));
    }

    #[test]
    fn rejects_oversized_lines() {
        let big = format!(
            "{{\"v\":1,\"cmd\":\"status\",\"x\":\"{}\"}}",
            "a".repeat(MAX_LINE_BYTES)
        );
        assert!(matches!(decode_request(&big), Err(ProtoError::TooLong)));
    }
}
