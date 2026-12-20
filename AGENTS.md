# AGENTS.md — Pando Pal

Rules for AI agents working in this repository.

## Context
- Product brief and requirements: `docs/brief.md` (read it first).
- Sister projects (read-only references, never edit them from here):
  - `/www/MCP/Pando/pando` — Pando (Go). Native desktop app built with MyGo
    (`internal/nativeui/`, `cmd/desktop.go`). Owner agent: `claude@pando`.
  - `/www/MCP/Pando/pando-assistant` — Pando Desktop Assistant (Rust + GPUI), voice-first
    "organism" UI; voice stack research in `docs/research/voice-stack.md`.
    Owner agent: `claude@pando-assistant`.
  - `/www/MCP/Alchemai/alchemai-alkahest` — Alkahest (Rust), has speech models / TTS work
    (`docs/development/decisions/0003-tts-engine.md`, `0008-phonon-tts-engine.md`,
    `docs/development/plans/ALK-US-0139-0143-speech-models.md`). Owner agent: `claude@alchemai-alkahest`.
- Changes in a sister project are requested from its owner agent (agentd mailbox), not made here.

## Decisions in force (2026-12-11, see docs/adr/0001-stack.md)
- Rust, overlay via smithay-client-toolkit layer-shell + tiny-skia. No GPUI, no Flatpak.
- pando-assistant crates only as a git dependency pinned to a rev; never copy them and never
  edit that repo (ask `claude@pando-assistant`). Workers `pando-stt`/`pando-tts` stay separate
  processes and are never linked into `pal` (licences).
- Settings window: libcosmic, separate process. Licence MIT.
- Local actions: built-ins, app launch, canned prompts. Never shell commands. Exception
  (ADR 0003, 2026-12-17): in presentation mode Pal may send a closed list of named keys to
  the focused window; never text, never keys chosen by a model or read as free strings.
- Agent mode (ADR 0003, `docs/m3-design.md`): `agent` turns turn on Pando's session
  auto-approve for Pal's session and off when the turn ends; `chat` turns deny every
  permission request. Off by default; voice-started agent turns need the speaker check.
- Packaging (docs/adr/0002-packaging.md): `.deb` + AppImage only. Never bundle
  `pando-stt` / `pando-tts` or models; the `.deb` recommends `pando-assistant (>= 0.1.0)`.
  Debian package name `pando-pal`. Autostart is per-user opt-in (`pal autostart`), never
  `/etc/xdg/autostart`. Nothing is signed. Releases
  come only from `.github/workflows/release.yml`.

## Conventions
- Everything in the repository is in English (code, comments, docs, commit messages).
- Conventional commits. Do not push or create remotes without explicit approval from José.
- Keep `README.md` (humans) and this file (agents) up to date when the project changes.

## Layout
- `docs/` — `brief.md` (requirements), `proposal.md` (stack, architecture, milestones,
  decisions in §8), `adr/` (architecture decision records; 0001 = stack).
- `spikes/` — throwaway experiments, one folder each with its own README; never depended on
  by the app. `spikes/toplevel-geometry/`: Rust CLI that dumps COSMIC toplevel info/geometry
  (`~/.cargo/bin/cargo run --release -- --seconds 20`; cargo may not be on PATH in agent shells).
  `spikes/key-inject/`: lists COSMIC Wayland globals, checks `zwp_virtual_keyboard_v1`
  (S4; `--send-right` types into the focused window: never run it from an agent).
  Spikes are excluded from the Cargo workspace.
- `Cargo.toml` — workspace root (resolver 3, edition 2024, MIT, shared lints: `unwrap_used` /
  `expect_used` denied). pando-assistant crates are declared once here, pinned to one `rev`;
  bump them together. They come from the public
  `https://github.com/digiogithub/pando-desktop-assistant.git`, so CI needs no key.
  `rust-toolchain.toml` matches pando-assistant's.
- `crates/pal/` — the `pal` binary: `main.rs` (clap CLI), `daemon.rs` (single-instance lock,
  stale-socket cleanup, IPC server, the director task that owns all state and wires overlay +
  tracker + tray + IPC + voice task + Pando task; graceful shutdown that waits for the voice
  workers), `conversation.rs` (conversation controller: pure state machine Event → Effect,
  owns the fast memory; idle/listening/transcribing/thinking/speaking, local intents, Pando
  turns, barge-in, offline notice, latencies; unit-tested with fake ports and in-memory
  memory), `decision.rs` (System One fast path for `Unsure` matches over `decide`: endpoint
  from Pando's decision-model config or `[decision] base_url`, constrained choice schema,
  fail-closed floors, reqwest transport; tested against a mock `/v1/systemone` server), `services.rs` (config → voice/Pando/memory, worker and models lookup, app launch
  via `gtk-launch`/`gio launch` argv, local time), `director.rs` (pure motion logic: resting /
  perched / falling / dragging / surprised / hidden, owns `pal_tracker::perch::Perch`,
  unit-tested with fake time), `scene.rs` (`CharacterScene`: `pal_overlay::Scene` over
  `pal_character::Character`, driven through `SceneControl`), `tray.rs` (ksni tray, retries
  while there is no StatusNotifierWatcher), `ipc.rs` (versioned newline-delimited JSON
  protocol, socket paths), `client.rs` (blocking IPC client, exit codes), `doctor.rs`
  (environment report; exercises the reused pando-assistant crates).
- `crates/pal-character/` — pure character model: states, springs, tiny-skia render, SVG export.
  `form.rs`: the `Form`s (classic, cell, wisp, bot, waves, constellation, lumen). Every form
  shares the springs and the `pal` transform; a form only gives the outline (= hit region),
  `BodyStyle`, `Face` and extra `Layer`s. SVG export (`to_svg`, icons) draws the classic
  layers only. Eyeball them with `cargo run -p pal-character --example form_sheet -- out.png
  [palette] [time]`. Config `shape` (`pal_config::Shape`, same names) maps to it in
  `tray::form_of`; it applies live (`SceneParams::form`, `ReloadPlan::shape`).
- `crates/pal-overlay/` — SCTK layer-shell surface on its own thread; renders a `Scene`,
  reports pointer gestures and outputs. Starts hidden; `Hide` destroys the surface.
- `crates/pal-tracker/` — COSMIC toplevel tracker thread + pure perch logic (`perch.rs`).
- Dependency rule: `pal-character`, `pal-overlay`, `pal-tracker` never depend on each other;
  only `pal` depends on all three.
- `crates/pal-config/` — `config.toml` schema with defaults, load/create. `size` (percent,
  20..=100, `Config::size_factor`) scales the character: `pal_overlay::OverlayConfig::size`
  shrinks the surface, the feet and the hit region and renders the scene at `scale × size`;
  `OverlayCommand::SetSize` applies it live (surface recreated, feet kept).
- `crates/pal-ipc/` — the IPC protocol v1 (`Command`, `Response`, `State`, encode/decode,
  socket paths) and the blocking client; `pal`'s `ipc.rs` / `client.rs` re-export it so the
  daemon keeps `crate::ipc::*`. Shared by `pal` and `pal-settings`.
- `crates/pal-settings/` — the `pal-settings` binary (libcosmic, separate process, Q4):
  `model.rs` (pure view-model: `Form` <-> `Config`, restart rules, worker/models/voices
  lookup for display, memory export parsing; unit-tested), `preview.rs` (character preview
  via pal-character), `app.rs` (cosmic `Application`, nav bar pages incl. Agent and
  Presentation, IPC on tokio's blocking pool; the presentation switch is a live IPC
  `presentation` call, not a saved field), `main.rs`. libcosmic is a git dependency pinned to one rev with
  `default-features = false, features = ["wayland", "tokio", "xdg-portal"]` (portal = folder
  chooser; no a11y, dbus-config, x11); bump deliberately. It never links pal-memory or the voice crates: memory is read
  and edited over IPC (`memory export` / `forget #id`).
- `crates/pal/src/settings.rs` — `pal settings` / tray "Settings…": spawns `pal-settings`
  (next to `pal`, else `PATH`) detached (own process group, reaped by a thread), no shell.
- `crates/pal/src/reload.rs` — `ReloadPlan`: IPC `reload_config` re-reads `config.toml`;
  colour, `assistant_name`, pause / wake phrase / follow-up (`VoiceSettings::copy_live`), `[context]`, `model`, `memory.log_utterances`, `hotkey_help` and the Pando connection
  (`[pando_serve]`, endpoint, profile) apply live; the rest of `[voice]`, memory on/off, `[decision]` and
  unknown sections are reported as "restart needed". `pal colour` / tray colour now persist only the colour (re-read the file)
  so they never overwrite restart-only edits made by settings.
- Agent mode (ADR 0003): `conversation.rs` sets the turn mode (click → agent when
  `[agent] enabled && click`; wake phrase → chat; follow-up inherits; `pal ask --agent`),
  answers approvals (chat: deny; agent: allow non-explicit, explicit ones need
  `is_confirmation` of `[agent] confirm_phrase` heard in the same turn, fail-closed) and emits
  `Effect::Audit` lines (`services::audit` → `$XDG_STATE_HOME/pando-pal/actions.log`).
  `pal-pando` switches Pando's session auto-approve on (with `explicitApproval: true`; a
  Pando that does not report it gets none) for agent runs and off at their end,
  on cancel, on every chat ask and at connect/disconnect (`Conversation::end_agent`).
- Presentation mode: `presentation.rs` (pure: command phrases → `keys::Key`, app allowlist
  `[presentation] apps`), `keys.rs` (`KeySender`: own thread, `zwp_virtual_keyboard_v1`, fixed
  keymap with only the `Key` variants; never add a text or free-key variant). `pal-voice`
  `Tuning::commands` + `VoiceEvent::Command` (whole-utterance match, `wake::match_command`);
  the daemon tunes them in only while presentation is on and checks the focused app before
  sending. `pal presentation [on|off]`. Never press keys from an agent shell on José's
  session.
- Voice profile: `crates/pal/src/speaker.rs` (profile file, model lookup, gate, status label);
  daemon IPC `speaker` ops; `pal speaker status|download|enroll|test|forget` (download uses
  pando-assistant's `models` crate with its `http` feature: manifest id `campplus-sv-zh-en`,
  pinned URL and SHA-256); settings page "Voice
  profile". `pal-voice`: v3 handshake with v2 fallback (`worker.rs`), `SpeakerGate`,
  `VoiceHandle::sample`, `VoiceEvent::Speaker` / `NotRecognised`. Fail closed: with
  `[speaker] check` and no model or profile, wake phrases and commands are ignored. Never
  record or keep audio: only the averaged embedding is stored.
- `crates/pal/src/pando_serve.rs` — the `pando serve` Pal runs in the active
  `[pando_serve]` folder (`ServeProcess`: free port, registry + `/health` readiness, SIGTERM then
  SIGKILL, dies with the daemon). Owned by `daemon.rs::pando_loop`, which stops the old server
  before starting the next. Never signal a Pando that Pal did not start.
- Phonon voice: `pal-voice/src/server.rs` (`SpeechServer`: starts `ptts-openai-server`
  on 127.0.0.1, `/health`, streamed `POST /v1/audio/speech` `pcm` 24 kHz, looks like a TTS
  worker to the engine); `services::phonon_dir` / `phonon_server` (`[voice] voice` is a
  checkpoint folder in `~/.local/share/pando-pal/voices/`, `speaker` = voice name,
  `phonon_server` or `$PANDO_PAL_PHONON_SERVER`). Any other voice folder in that dir
  (Supertonic 3: `speaker` = sid 0..9, needs a `pando-tts` with Supertonic) goes to `pando-tts`
  (`services::own_voice_dir`). Never bundle the server or the Phonon 40m
  weights (CC BY-NC). Fake: `fake-worker speech-server`.
- `crates/pal-voice/` — voice supervisor: `pando-stt`/`pando-tts` worker processes over
  voice-proto, mic capture/playback (`audio`), energy VAD, fake worker for tests. `wake.rs` =
  wake phrase matching; `Tuning` = the part that changes live (`VoiceHandle::tune`). The
  worker's own hands-free mode is not used: its phrases are fixed. The wake phrase must stay
  off by default (open microphone) and deaf while Pal speaks (no echo cancellation).
- `crates/pal-pando/` — Pando conversation: discovery, chat SSE, sentence streaming, cancel,
  voice prompt builder. Chat bodies are built in `conversation.rs::chat_body` (adds
  `"profile"`, which `pando-client` lacks) and opened with `PandoClient::open_sse`.
- `crates/pal-memory/` — fast memory (SQLite), normaliser, intent matcher, built-ins,
  explicit learning, desktop-entry lookup (never executes anything).
- `crates/pal/src/autostart.rs` — `pal autostart enable|disable|status`: writes/removes
  `~/.config/autostart/pando-pal.desktop` from `packaging/linux/pando-pal-autostart.desktop`
  (embedded), `Exec` = running `pal` or `$APPIMAGE`. `crates/pal/build.rs` embeds the git
  revision (`PAL_GIT_REV`) in `pal --version`. `main.rs` drops the `daemon` argument that the
  AppImage's AppRun injects when more arguments follow (`$APPIMAGE` set).
- `crates/pal-config` `Config::save` updates an existing file with `toml_edit` (comments
  and untouched formatting are kept).
- `packaging/` — `Packager.toml` (cargo-packager), `linux/` (menu entries, autostart
  template, systemd user unit). `scripts/package.sh` (driver), `scripts/third_party.py`
  (notices + licence allow-list). `assets/icons/` — committed icons generated by
  `cargo run -p pal-character --example export_icon -- assets/icons`. `LICENSE` (MIT),
  `CHANGELOG.md` (update it with every user-visible change).
- `docs/spikes/` — spike reports (S3 = reuse/build of pando-assistant crates, S4 = key
  injection on COSMIC).
- `docs/m1-design.md` (M1 contracts), `docs/m2-design.md` (voice/Pando/memory contracts),
  `docs/m3-design.md` (agent mode, speaker check, presentation mode),
  `docs/m1-checklist.md` (manual checklist: M1 visuals + "Voice (M2)").

## CI and releases
- Remote: `digiogithub/pando-pal` (public). Tags, releases and the visibility of the
  repository are José's decisions: never create or change them without José's approval.
- `.github/workflows/ci.yml`: fmt, clippy and test on pushes to `main` and pull requests
  (skipped for docs-only changes). Keep it equal to the gates in `.sluice.toml`.
- `.github/workflows/release.yml`: Linux x86_64 `.deb` + AppImage through
  `scripts/package.sh`. A `vX.Y.Z` tag (equal to the workspace version) creates a **draft**
  release with both packages and `SHA256SUMS`; `workflow_dispatch` is a dry run that only
  keeps workflow artifacts.

## Commands
- Cargo lives at `~/.cargo/bin/cargo` (often not on PATH in agent shells).
- Before committing, run the Sluice `verify` tool (gates in `.sluice.toml`: fmt, clippy, test);
  do not run those commands through the shell.
- Build / test / lint: `cargo build`, `cargo test`, `cargo clippy --all-targets` (must be
  warning-free), `cargo fmt --all`.
- Build deps: `pkg-config libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libclang-dev`
  (see `docs/spikes/S3-reuse-build.md`).
- Run: `pal daemon` (logs to stderr, filter with `PAL_LOG`, e.g. `PAL_LOG=debug`), then
  `pal status [--json]|talk|toggle|show|hide`, `pal state <name|auto>` (debug: force the
  character state), `pal colour <name>` (live + saved to config.toml), `pal doctor`,
  `pal presentation [on|off]`, `pal ask [--silent] [--agent] [--json] "<text>"` (full turn from text, prints answer +
  timings; `--agent` = agent turn when `[agent] enabled`),
  `pal say "<text>"` (TTS only), `pal memory list|forget <words|#id>|export`,
  `pal settings` (window), `pal llm-models [words]` (Pando chat models),
  `pal folder [list|use <name|path>|off]` (folder of Pal's `pando serve`), `pal reload-config` (daemon re-reads config.toml).
- Voice workers: config `[voice]` → `PANDO_PAL_STT_WORKER`/`PANDO_PAL_TTS_WORKER` → next to
  `pal` → `PATH`. Models: config → `$XDG_DATA_HOME/pando-pal/models` → pando-assistant's
  models dir (read-only fallback). `pal ask` / `pal say` play audio on the real speakers:
  use `--silent` in automated runs.
  The daemon survives without overlay (headless), without tracker (screen-edge only) and
  without tray (retries), without voice workers (voice off), with Pando offline and without
  memory; `pal status` reports each (voice, pando, memory, System One decision, conversation
  phase, last transcript and latencies). System One must stay fail-closed: never let it
  invent slots or lower the learning floor (0.9) without updating `docs/m2-design.md`. Client exit codes: 3 daemon not running, 4 IPC error, 5 refused, 2 not implemented.
- Isolated manual runs: set `PANDO_PAL_SOCKET=<path>` and `XDG_CONFIG_HOME`/`XDG_DATA_HOME`
  to a scratch dir so the real socket and `~/.config/pando-pal` are untouched. From an agent
  shell add `WAYLAND_DISPLAY=wayland-1 XDG_RUNTIME_DIR=/run/user/$(id -u)`; with no monitor
  the overlay reports no outputs and the character stays unplaced. Kill only the daemon you
  started. Pal's `pando serve` inherits `XDG_CONFIG_HOME`: link `pando` in the scratch config
  dir to `~/.config/pando` or its providers have no credentials.
- Settings window: `target/debug/pal-settings` (or `pal settings`). With no monitor the
  window is created (xdg_toplevel) but never mapped; check start-up with the isolated env
  above plus `PAL_LOG=info,pal_settings=debug timeout 8 target/debug/pal-settings` (logs
  `daemon status` and `memory loaded` when a daemon is up). Kill only the instance you started.
- Never add `pando-stt` / `pando-tts` (or sherpa-onnx, needle-sys) as dependencies of `pal`.
- Packaging: `scripts/package.sh [--no-build] [--formats deb,appimage]` → release build,
  symbol gate (no `espeak_`/`needle_`/sherpa in the binaries), third-party notices + licence
  gate, stripped copies in `target/packaging/bin`, cargo-packager, `.deb` fix-up (Recommends,
  `pando-pal.desktop`, md5sums) → `target/packages/pando-pal_<v>_amd64.deb` and
  `pando-pal_<v>_x86_64.AppImage`. Keep `packaging/Packager.toml` `version` equal to the
  workspace version. Inspect without installing: `dpkg-deb -I/-c`; AppImage: extract with
  `unsquashfs -o <ELF size>` (or `--appimage-extract` with `APPIMAGELAUNCHER_DISABLE=1`), then
  run `usr/bin/pal --version` / `pal doctor` with isolated XDG dirs. Never `sudo apt install`
  the package from an agent. AppImageLauncher (binfmt) is installed on José's machine: the
  script zeroes the AppImage magic of the cached linuxdeploy plugin, as pando-assistant does.
- Regenerate icons after changing the character's look: `cargo run -p pal-character
  --example export_icon -- assets/icons`.
