//! Fake voice worker for tests: speaks `voice-proto` on stdin/stdout like `pando-stt` /
//! `pando-tts`, without models.
//!
//! Usage: `fake-worker stt|tts [--version N] [--final TEXT] [--transcribe TEXT] [--crash-once MARKER]
//!         [--fail-load] [--ms-per-char N]`
//! - `stt`: `StreamChunk` -> `Partial` ("parcial N"), `StreamStop` -> `Transcript` (the
//!   `--final` text, default "hola pal"), `Transcribe` -> `Transcript` (the
//!   `--transcribe` text, default the `--final` one).
//! - `tts`: `Synth` -> sine-wave `Pcm` chunks (22 050 Hz, 100 ms each, `--ms-per-char` of
//!   audio per character, default 10) then `SynthDone`.
//! - `--version N`: answer `Hello` with protocol version N (mismatch tests).
//! - `--crash-once MARKER`: if MARKER does not exist, create it and exit(3) on the first
//!   request after `Ready` (restart tests).
//! - `--fail-load`: answer the load request with a `ModelLoad` error.
//! - `--only-v2`: behave like a worker from before protocol v3 (refuse any other `Hello`).
//! - `--embed X,Y,..`: vector answered to every `Embed` (default `1,0`); `LoadSpeaker` answers
//!   `SpeakerReady` unless the path contains `missing`.
//!
//! `fake-worker speech-server [--exit] --addr HOST:PORT`: a stand-in for Phonon's
//! `ptts-openai-server`. `GET /health` answers ok; `POST /v1/audio/speech` answers 300 ms of
//! 24 kHz 16-bit PCM, or 400 when the body names the voice `nobody`. `--exit`: exit(4) at once.

use std::io::{BufReader, BufWriter, Write};

use voice_proto::{ErrorCode, FromWorker, PROTOCOL_VERSION, Role, ToWorker, read_msg, write_msg};

const RATE: u32 = 22_050;

struct Opts {
    role: Role,
    version: u16,
    final_text: String,
    transcribe_text: Option<String>,
    crash_once: Option<std::path::PathBuf>,
    fail_load: bool,
    ms_per_char: u32,
    only_v2: bool,
    embed: Vec<f32>,
}

fn parse() -> Result<Opts, String> {
    let mut args = std::env::args().skip(1);
    let role = match args.next().as_deref() {
        Some("stt") => Role::Stt,
        Some("tts") => Role::Tts,
        other => return Err(format!("role must be stt or tts, got {other:?}")),
    };
    let mut o = Opts {
        role,
        version: PROTOCOL_VERSION,
        final_text: "hola pal".into(),
        transcribe_text: None,
        crash_once: None,
        fail_load: false,
        ms_per_char: 10,
        only_v2: false,
        embed: vec![1.0, 0.0],
    };
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--version" => o.version = val()?.parse().map_err(|e| format!("{e}"))?,
            "--final" => o.final_text = val()?,
            "--transcribe" => o.transcribe_text = Some(val()?),
            "--crash-once" => o.crash_once = Some(val()?.into()),
            "--fail-load" => o.fail_load = true,
            "--only-v2" => o.only_v2 = true,
            "--embed" => {
                o.embed = val()?
                    .split(',')
                    .map(|x| x.trim().parse::<f32>().map_err(|e| format!("{e}")))
                    .collect::<Result<_, _>>()?;
            }
            "--ms-per-char" => o.ms_per_char = val()?.parse().map_err(|e| format!("{e}"))?,
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    Ok(o)
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("speech-server") {
        speech_server();
    }
    let o = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fake-worker: {e}");
            std::process::exit(2);
        }
    };
    let stdin = std::io::stdin();
    let mut r = BufReader::new(stdin.lock());
    let mut w = BufWriter::new(std::io::stdout().lock());
    if let Err(e) = serve(&o, &mut r, &mut w) {
        eprintln!("fake-worker: {e}");
        std::process::exit(1);
    }
}

fn serve(
    o: &Opts,
    r: &mut impl std::io::Read,
    w: &mut impl Write,
) -> Result<(), voice_proto::ProtoError> {
    let mut ready = false;
    let mut chunks = 0u32;
    while let Some(m) = read_msg::<_, ToWorker>(r)? {
        if ready
            && let Some(marker) = &o.crash_once
            && !marker.exists()
        {
            let _ = std::fs::write(marker, b"crashed");
            eprintln!("fake-worker: crashing on purpose");
            std::process::exit(3);
        }
        match m {
            ToWorker::Hello { version } if o.only_v2 && version != 2 => {
                write_msg(
                    w,
                    &FromWorker::Error {
                        id: None,
                        code: ErrorCode::VersionMismatch,
                        message: format!("peer speaks protocol v{version}, this build speaks v2"),
                    },
                )?;
                return Ok(());
            }
            ToWorker::Hello { version } => write_msg(
                w,
                &FromWorker::Hello {
                    version: if o.version == PROTOCOL_VERSION {
                        version.min(PROTOCOL_VERSION)
                    } else {
                        o.version
                    },
                    role: o.role,
                },
            )?,
            ToWorker::LoadSpeaker { model_path } => {
                if model_path.contains("missing") {
                    write_msg(
                        w,
                        &FromWorker::Error {
                            id: None,
                            code: ErrorCode::ModelLoad,
                            message: "fake speaker model missing".into(),
                        },
                    )?;
                } else {
                    write_msg(
                        w,
                        &FromWorker::SpeakerReady {
                            dim: o.embed.len() as u32,
                        },
                    )?;
                }
            }
            ToWorker::Embed { id, .. } => write_msg(
                w,
                &FromWorker::Embedding {
                    id,
                    vector: o.embed.clone(),
                },
            )?,
            ToWorker::LoadStt { .. } | ToWorker::LoadTts { .. } => {
                if o.fail_load {
                    write_msg(
                        w,
                        &FromWorker::Error {
                            id: None,
                            code: ErrorCode::ModelLoad,
                            message: "fake model missing".into(),
                        },
                    )?;
                } else {
                    ready = true;
                    write_msg(w, &FromWorker::Ready)?;
                }
            }
            ToWorker::StreamChunk { id, .. } => {
                chunks += 1;
                write_msg(
                    w,
                    &FromWorker::Partial {
                        id,
                        text: format!("parcial {chunks}"),
                    },
                )?;
            }
            ref m @ (ToWorker::StreamStop { id } | ToWorker::Transcribe { id, .. }) => {
                chunks = 0;
                let text = match (m, &o.transcribe_text) {
                    (ToWorker::Transcribe { .. }, Some(t)) => t,
                    _ => &o.final_text,
                };
                write_msg(
                    w,
                    &FromWorker::Transcript {
                        id,
                        text: text.clone(),
                        lang: "es".into(),
                        words: Vec::new(),
                        ttft_ms: None,
                    },
                )?;
            }
            ToWorker::Synth { id, text, .. } => {
                let total =
                    (text.chars().count() as u64 * u64::from(o.ms_per_char) * u64::from(RATE))
                        / 1000;
                let mut n = 0u64;
                while n < total {
                    let len = (total - n).min(u64::from(RATE) / 10);
                    let samples: Vec<f32> = (n..n + len)
                        .map(|i| {
                            0.3 * (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin()
                        })
                        .collect();
                    n += len;
                    write_msg(
                        w,
                        &FromWorker::Pcm {
                            id,
                            sample_rate: RATE,
                            samples,
                        },
                    )?;
                }
                write_msg(w, &FromWorker::SynthDone { id })?;
            }
            ToWorker::Health => write_msg(
                w,
                &FromWorker::Health {
                    role: o.role,
                    loaded: ready,
                    rss_bytes: None,
                },
            )?,
            ToWorker::Shutdown => return Ok(()),
            ToWorker::Cancel { .. } | ToWorker::HandsFree { .. } | ToWorker::Audio { .. } => {}
        }
    }
    Ok(())
}

/// The `speech-server` mode (see the module docs). Never returns.
fn speech_server() -> ! {
    use std::io::{BufRead, Read};
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--exit") {
        eprintln!("fake speech server: refusing to start");
        std::process::exit(4);
    }
    let addr = args
        .iter()
        .position(|a| a == "--addr")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:8880".into());
    let listener = match std::net::TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("fake speech server: {e}");
            std::process::exit(1);
        }
    };
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(&stream);
            let mut line = String::new();
            if r.read_line(&mut line).is_err() {
                return;
            }
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = r.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body);
            let (status, payload): (&str, Vec<u8>) = if line.starts_with("GET /health") {
                ("200 OK", br#"{"status":"ok"}"#.to_vec())
            } else if line.starts_with("POST /v1/audio/speech") && body.contains("\"nobody\"") {
                (
                    "400 Bad Request",
                    br#"{"error":{"message":"unknown voice"}}"#.to_vec(),
                )
            } else if line.starts_with("POST /v1/audio/speech") {
                let pcm = (0..7_200)
                    .flat_map(|i| {
                        let t = f64::from(i) / 24_000.0;
                        #[allow(clippy::cast_possible_truncation)]
                        let v = ((t * 440.0 * std::f64::consts::TAU).sin() * 8_000.0) as i16;
                        v.to_le_bytes()
                    })
                    .collect();
                ("200 OK", pcm)
            } else {
                ("404 Not Found", Vec::new())
            };
            let mut w = &stream;
            let _ = write!(
                w,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = w.write_all(&payload);
        });
    }
    std::process::exit(0);
}
