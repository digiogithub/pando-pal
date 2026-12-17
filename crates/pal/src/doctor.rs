//! `pal doctor`: environment report. It also exercises every pando-assistant crate Pal
//! reuses (spike S3), so a successful run proves they compile, link and work from outside
//! their workspace. Never fails on a missing Pando or missing models: it only reports.

use anyhow::{Context, Result};
use pal_config::Config;

use crate::ipc::{self, Command};

pub fn run() -> Result<()> {
    let (config, config_path) = Config::load_default().context("loading config")?;
    println!("pal           {}", crate::VERSION);
    println!("config        {}", config_path.display());
    println!("colour        {}", config.colour.as_str());
    println!("voice         {}", config.voice.voice);
    let models = crate::services::models_dir(config.voice.models_dir.as_deref());
    if let Some(dir) = crate::services::phonon_dir(&config.voice.voice, &models) {
        let speaker = config.voice.speaker.trim();
        println!(
            "phonon        {} (voice {})",
            dir.display(),
            if speaker.is_empty() {
                "default"
            } else {
                speaker
            }
        );
        match crate::services::phonon_server(config.voice.phonon_server.as_deref()) {
            Ok(p) => println!("phonon server {}", p.display()),
            Err(e) => println!("phonon server missing: {e}"),
        }
    }
    for (name, path, env) in [
        (
            "pando-stt",
            config.voice.stt_worker.as_deref(),
            crate::services::STT_ENV,
        ),
        (
            "pando-tts",
            config.voice.tts_worker.as_deref(),
            crate::services::TTS_ENV,
        ),
    ] {
        match crate::services::worker_path(path, name, env) {
            Ok(p) => println!("{name:<13} {}", p.display()),
            Err(e) => println!("{name:<13} missing: {e}"),
        }
    }
    match crate::autostart::user_entry() {
        Some(p) if p.is_file() => println!("autostart     enabled ({})", p.display()),
        _ => println!("autostart     disabled (`pal autostart enable`)"),
    }
    println!("hotkey        {}", config.hotkey_help);

    // Daemon.
    match ipc::paths() {
        Ok(p) => println!("socket        {}", p.socket.display()),
        Err(e) => println!("socket        unavailable: {e}"),
    }
    match crate::client::send(Command::Status) {
        Ok(r) => match r.state {
            Some(s) => println!(
                "daemon        running (pid {}, mode {})",
                s.pid,
                s.mode.as_str()
            ),
            None => println!("daemon        running"),
        },
        Err(e) => println!("daemon        {e}"),
    }

    // pando-client: discovery of a running Pando instance.
    let discovery = pando_client::Discovery {
        manual_url: config.pando_endpoint.clone(),
        // Pando serves https with its own local CA; trust it like pando-assistant does.
        root_certificate_pem: pando_client::auth::default_ca_path()
            .and_then(|path| pando_client::auth::load_local_ca(&path).ok().flatten()),
        ..Default::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting tokio")?;
    match rt.block_on(discovery.discover()) {
        Ok(found) => println!(
            "pando         found {} (version {}, mode {})",
            found.base_url,
            found.info.version,
            found
                .entry
                .as_ref()
                .map_or(found.info.startup_mode.as_str(), |e| e.mode.as_str())
        ),
        Err(e) => println!("pando         not found ({e})"),
    }

    // models: embedded manifest and install state in Pal's models dir.
    let manifest = models::Manifest::embedded().context("parsing embedded models manifest")?;
    // Same lookup as the daemon: config → ours → pando-assistant's (read-only fallback).
    let store = models::ModelStore::at(
        crate::services::models_dir(config.voice.models_dir.as_deref()),
        manifest,
    );
    println!("models dir    {}", store.root().display());
    for (entry, state) in store.list() {
        let state = match state {
            models::ModelState::Ok => "installed".to_owned(),
            models::ModelState::Missing => "missing".to_owned(),
            models::ModelState::Corrupt(why) => format!("corrupt: {why}"),
        };
        println!(
            "  {:<28} {:<4} {:>6.1} MB  {}",
            entry.id,
            entry.kind,
            entry.size as f64 / 1_000_000.0,
            state
        );
    }

    // speech: normaliser used before TTS and by the fast-memory matcher.
    let sample = "**Hola**, son las 10:30 y tengo 3 tareas.";
    println!(
        "speech        {:?} -> {:?}",
        sample,
        speech::normalize(sample, speech::Lang::Es)
    );

    // voice-proto and decide: protocol constants only (no worker, no System One call).
    println!(
        "voice-proto   protocol v{}, {} Hz STT input",
        voice_proto::PROTOCOL_VERSION,
        voice_proto::STT_SAMPLE_RATE
    );
    let t = decide::policy::FLOORS;
    println!(
        "decide        confidence floors execute={} reversible={} destructive={}",
        t.execute, t.reversible, t.destructive
    );

    // audio: compiled-in cpal hosts and the default devices (no stream is opened).
    println!(
        "audio hosts   {}",
        audio::device::available_hosts().join(", ")
    );
    let default_name = |r: Result<Vec<audio::DeviceInfo>, audio::AudioError>| match r {
        Ok(devs) => devs
            .into_iter()
            .find(|d| d.is_default)
            .map_or_else(|| "(no default)".to_owned(), |d| d.name),
        Err(e) => format!("error: {e}"),
    };
    println!(
        "audio input   {}",
        default_name(audio::list_input_devices(None))
    );
    println!(
        "audio output  {}",
        default_name(audio::list_output_devices(None))
    );
    Ok(())
}
