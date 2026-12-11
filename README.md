# Pando Pal

A small animated desktop companion for [Pando](../../MCP/Pando/pando): a soft SVG "blob"
with eyes (optionally a mouth) that lives on top of your desktop, perches on the top edge
of windows or of the screen, and talks with you by voice. Click it (or a hotkey) to talk;
it transcribes locally, answers fast from a small local memory when it can, and otherwise
forwards the request to a running Pando instance using Pando's own LLM configuration.

> **Status:** 2026-12-11 — proposal accepted (`docs/proposal.md`, `docs/adr/0001-stack.md`).
> Stack: Rust (layer-shell overlay with smithay-client-toolkit + tiny-skia, voice workers
> and Pando client reused from pando-assistant). Milestone M0 (spikes + daemon skeleton)
> done; M1 (character on screen) and M2/M3 (voice loop, Pando, fast memory) implemented.

## Goals

- Cross-platform desktop (Linux first, **Wayland** required; macOS/Windows later).
- Fluid, low-latency voice loop: fast local STT and TTS.
- Uses the LLM/model configuration of Pando (no separate LLM setup).
- Tray icon to show/hide the companion; simple settings window (colour, voice, hotkey, Pando endpoint).
- Small fast memory of user habits and phrases, resolved before reaching the LLM.

## Install / usage

Pre-release (M2): the character lives on screen (overlay, perching on COSMIC windows,
drag & drop, tray) and talks: click it (or `pal talk`) to speak, click again or pause to
stop; local commands ("qué hora es", "recuerda que …", "abre Firefox", "escóndete") are
answered without Pando, everything else is asked to Pando and spoken sentence by sentence.
Manual test plan: `docs/m1-checklist.md` (M1 + "Voice (M2)").

Voice needs the `pando-stt` / `pando-tts` worker binaries from pando-assistant (found via
`[voice]` in the config, `$PANDO_PAL_STT_WORKER` / `$PANDO_PAL_TTS_WORKER`, next to `pal`,
or `PATH`) and the models in `~/.local/share/pando-pal/models` (if missing,
`~/.local/share/pando-assistant/models` is used read-only). `pal doctor` shows what it found.

```sh
# Debian/Ubuntu/Pop!_OS build dependencies
sudo apt install pkg-config libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libclang-dev
cargo build --release          # needs SSH access to the pando-assistant repository
target/release/pal daemon &    # one per session; socket at $XDG_RUNTIME_DIR/pando-pal.sock
target/release/pal status      # also: talk, toggle, show, hide, doctor
target/release/pal colour menta   # alamo, coral, menta, cielo, lila, grafito (saved)
target/release/pal state thinking # debug: force a character state; `pal state auto` undoes it
target/release/pal ask "qué hora es"     # a full turn from text (no STT); --silent: no TTS
target/release/pal say "Hola, soy Pal"   # debug: speak through TTS
target/release/pal memory list           # also: memory forget <words|#id>, memory export
target/release/pal settings              # settings window (pal-settings, libcosmic)
target/release/pal reload-config         # daemon re-reads config.toml
PAL_LOG=debug target/release/pal daemon   # verbose logs
```

Drag the character with the mouse and drop it on a window's title bar to perch there; it
follows the window and hides when the window is minimised, on another workspace, covered or
behind a fullscreen app. Drop it anywhere else and it falls to the bottom of the screen.
Clicking it starts listening; clicking while it thinks or speaks interrupts it and listens
again. The tray icon (COSMIC status area applet) has Show/Hide, Talk, Colour and Quit; its
tooltip says when Pando waits for your approval. Window tracking needs COSMIC; elsewhere
Pal stays on the screen edge.

Configuration lives in `~/.config/pando-pal/config.toml` (created with defaults on first
run): colour (`alamo`, `coral`, `menta`, `cielo`, `lila`, `grafito`), Pando endpoint
override (`pando_endpoint`) and `model`, `[voice]` (`stt_worker`, `tts_worker`,
`models_dir`, `voice`, `language`, `end_of_speech_ms`), `[memory]` (`enabled`,
`log_utterances`), `[decision]` (`enabled`, `timeout_ms`, optional `base_url`/`model`: the
System One fast path that classifies ambiguous commands with Pando's decision model, or a
local Ollama when Pando's model key is not available to Pal) and `[context]` (`send_title`,
`exclude_apps`: what is sent to Pando about the focused window). Fast memory lives in `~/.local/share/pando-pal/memory.db`. Bind the
talk hotkey in COSMIC Settings > Keyboard > Custom shortcuts to `pal talk`.

Settings window: `pal settings` (or the tray's "Settings…") starts `pal-settings`, a
libcosmic window in its own process (the `pal-settings` binary must sit next to `pal` or be
on `PATH`). Pages: Appearance (colour with a live preview), Voice (workers found, voice,
language, end-of-speech pause), Pando (endpoint, model, connection status), Context (window
title toggle, excluded apps), Memory (facts, aliases, shortcuts; delete facts; export JSON;
pause learning), Hotkey (how to bind `pal talk`) and About. Save writes `config.toml` and
asks the daemon to reload it: colour, context and pause learning apply at once; voice,
Pando and memory on/off apply after restarting `pal daemon` (the window says so).
