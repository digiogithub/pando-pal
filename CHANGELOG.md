# Changelog

All notable changes to Pando Pal. Format: [Keep a Changelog](https://keepachangelog.com/);
versions follow semantic versioning.

## [Unreleased]

## [0.5.0] — 2026-12-20

- **Character shape**: Settings → Appearance → Shape, or `shape = "lumen"` in
  `config.toml`: classic, cell, wisp (will-o'-the-wisp), bot, waves, constellation and
  lumen. Waves, constellation and lumen have no face: the state shows in their motion. The
  tray icon and the settings preview follow the shape; it applies live on save.

## [0.4.0] — 2026-12-19

- **Character size**: Settings → Appearance → Size (slider, 20 % to 100 %), or `size = 60`
  in `config.toml`. The overlay surface and its clickable area shrink with the character;
  it applies live on save (`reload_config`).
- Phonon voices (Gradium): set `[voice] voice` to a Phonon checkpoint folder
  (`~/.local/share/pando-pal/voices/phonon-40m-es`) and `speaker` to one of its voices
  (`Iker`). Pal starts Phonon's `ptts-openai-server` on a loopback port and speaks through its
  OpenAI-compatible API instead of `pando-tts`. Neither the server nor the weights are shipped:
  the Phonon 40m weights are CC BY-NC 4.0 (non-commercial).
- Voices in `~/.local/share/pando-pal/voices/<name>` win over the models dir, for any
  engine: e.g. Supertonic 3 (`speaker` = 0..9) with a `pando-tts` that supports it.
- Settings → Voice lists the voices in `~/.local/share/pando-pal/voices/` too, and offers
  "Voice of the model" for Phonon (names) and Supertonic (0..9).

### Added

- **Voice profile** (speaker check): record it in Settings → Voice profile or with
  `pal speaker enroll` (6 sentences); with `[speaker] check = true` the wake phrase and the
  presentation commands count only in the enrolled voice (fail closed when the model or the
  profile is missing). `pal speaker status|test|forget`. Needs a `pando-stt` that speaks
  voice protocol v3 (pando-assistant >= 0.2.0) and the CAM++ speaker model, which Pal
  downloads itself (Settings → Voice profile → Download, or `pal speaker download`: 28 MB,
  SHA-256 checked, into `~/.local/share/pando-pal/speaker/`). An older `pando-stt` keeps
  working without the check.

## [0.3.0] — 2026-12-17

### Added

- **Agent mode** (`[agent]`, off by default; ADR 0003). With `enabled = true`, a click on
  the character (or `pal ask --agent`) starts an agent turn: Pal turns on Pando's
  auto-approve for its session while the turn lasts, so Pando's tools run without a
  per-call approval, and the request carries an instruction to ask for «confirmo» before
  destructive or outward-facing actions. Actions Pando never auto-approves are read out and
  allowed only when you say the confirm phrase (`confirm_phrase`). Wake-phrase turns stay
  chat turns until the speaker check exists. Agent turns, tool calls and approvals are
  logged to `~/.local/state/pando-pal/actions.log`; `pal status` shows the mode.

- **Presentation mode** (`pal presentation on|off`). Say "siguiente", "anterior",
  "página siguiente", "empieza la presentación", "sal de la presentación" or "pantalla en
  negro" on its own and Pal sends the matching key (Right, Left, Page Down, F5, Escape, b)
  to the focused window, only when its app is in `[presentation] apps` (LibreOffice,
  browsers, PDF viewers by default). No wake phrase needed for these commands; answers are
  not spoken while it is on. Keys go through COSMIC's virtual keyboard; nothing to install.

- **Dangerous commands keep prompting in agent turns**: Pal turns Pando's auto-approve on
  with `explicitApproval`, so commands Pando flags as dangerous and sub-agent launches
  still come to Pal, which asks for the confirm phrase. A Pando that does not report
  `explicitApproval` gets no auto-approve: Pal answers each request itself.
- **Confirmation challenge**: Pal asks for the confirm phrase plus a random word
  ("confirmo naranja"), so a recording or a video of the user cannot confirm an action
  (`[agent] challenge`, on by default; switch in Settings → Agent).
- **Settings pages** "Agent" (turn agent mode on, click behaviour, confirm phrase) and
  "Presentation" (switch it on or off, apps that receive keys).

### Changed

- In a chat turn Pal now refuses Pando's permission requests instead of leaving the run
  waiting for an answer nobody could give.

## [0.2.0] — 2026-12-13

### Added

- **Wake phrase.** Say "Hola Pando" or "Hola Pips" (any phrases you choose) to start
  listening, alone or with the request in the same sentence. Off by default because the
  microphone stays open while it is on; audio is checked locally and not stored.
- **Follow-up.** After a spoken answer Pal listens 5 s for a reply (`follow_up_secs`, 0 =
  off). "Gracias", "nada más" and similar end the conversation.
- **Assistant name** (`assistant_name`, default "Pips"), sent to Pando with every question.

### Changed

- The pause that ends a question is 1200 ms by default instead of 600. An existing
  `config.toml` keeps its value.
- Pause, wake phrase, follow-up and name apply live when saved.

## [0.1.0] — 2026-12-12

First version: an animated companion on the COSMIC desktop that talks with you.

### Added

- **M0 — foundations.** Rust workspace (ADR 0001), `pal daemon` with a single-instance lock
  and a versioned JSON IPC over a Unix socket, `pal status|show|hide|toggle|doctor`; reuse
  of the pando-assistant crates (`voice-proto`, `audio`, `speech`, `models`, `pando-client`,
  `decide`) pinned to one git revision; spikes for COSMIC toplevel geometry and the overlay.
- **M1 — character on screen.** `pal-character` (parametric blob with eyes, states, springs,
  tiny-skia render, SVG export), `pal-overlay` (layer-shell surface with input region),
  `pal-tracker` (COSMIC toplevel tracking, perching on title bars, hiding with minimised /
  covered / fullscreen windows), drag & drop and falling, six colours (`pal colour`), tray
  icon (Show/Hide, Talk, Colour, Quit).
- **M2 — voice and Pando.** Voice loop with the `pando-stt` / `pando-tts` workers (click or
  `pal talk` to speak, barge-in by clicking), energy VAD, sentence-by-sentence speech of
  Pando's streamed answers, offline notice, latencies in `pal status`; `pal ask`, `pal say`.
- **M3 — fast memory and settings.** SQLite fast memory with built-in intents ("qué hora es",
  "abre Firefox", "escóndete"), explicit learning ("recuerda que …"), `pal memory`; System One
  fast path for ambiguous commands (fail-closed); `pal-settings` window (libcosmic) with
  Appearance, Voice, Pando, Context, Memory, Hotkey and About pages; `pal reload-config`.
- **Voice profile.** Pal's turns ask Pando for its `voice` profile (`pando_profile` in
  `config.toml`) together with the suggested fast model: the first answer starts in about
  0.8 s instead of 2.6–2.9 s on Pando v1.11.0 or newer; older Pando ignores the field.
- **Model picker.** The Pando settings page lists fast voice models (Claude Haiku 5.5, GPT-6
  Luna, MAI Code 2) and searches every model Pando has; `pal llm-models [words]` prints them.
  A new model applies from the next question, without restarting the daemon.
- **Pando folders.** Pal can run `pando serve` itself in a folder of your choice, so Pando uses
  that folder's configuration. List several folders in settings (Pando page, with a folder
  chooser) and switch between them there, from the tray or with `pal folder use <name>`: Pal
  stops its server and starts one in the new folder, live. Endpoint and profile changes no
  longer need a daemon restart either.
- **Release pipeline.** GitHub Actions builds the `.deb` and the AppImage for a `v*` tag and
  prepares a draft release with `SHA256SUMS`.
- **M4 — packaging.** `.deb` and AppImage built by `scripts/package.sh` (cargo-packager,
  ADR 0002) with menu entries, icons generated from the character, a per-user autostart
  (`pal autostart enable|disable|status`), an optional systemd user unit, MIT licence and
  generated third-party notices with a licence gate. The `.deb` recommends
  `pando-assistant (>= 0.1.0)` for the voice workers instead of bundling them.

### Changed (M4)

- `pal --version` (and `pal doctor`) show the git revision.
- Missing voice workers are reported with the hint "install pando-assistant (>= 0.1.0)" in
  `pal status`, `pal doctor` and the settings Voice page.
- Saving the configuration (settings window, `pal colour`) keeps comments and formatting in
  `config.toml` (`toml_edit`).
