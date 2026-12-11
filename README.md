# Pando Pal

A small animated desktop companion for [Pando](../../MCP/Pando/pando): a soft SVG "blob"
with eyes (optionally a mouth) that lives on top of your desktop, perches on the top edge
of windows or of the screen, and talks with you by voice. Click it (or a hotkey) to talk;
it transcribes locally, answers fast from a small local memory when it can, and otherwise
forwards the request to a running Pando instance using Pando's own LLM configuration.

> **Status:** 2026-12-11 — proposal accepted (`docs/proposal.md`, `docs/adr/0001-stack.md`).
> Stack: Rust (layer-shell overlay with smithay-client-toolkit + tiny-skia, voice workers
> and Pando client reused from pando-assistant). Milestone M0 (spikes + daemon skeleton)
> in progress.

## Goals

- Cross-platform desktop (Linux first, **Wayland** required; macOS/Windows later).
- Fluid, low-latency voice loop: fast local STT and TTS.
- Uses the LLM/model configuration of Pando (no separate LLM setup).
- Tray icon to show/hide the companion; simple settings window (colour, voice, hotkey, Pando endpoint).
- Small fast memory of user habits and phrases, resolved before reaching the LLM.

## Install / usage

Pre-release (M1): the character lives on screen (overlay, perching on COSMIC windows,
drag & drop, tray); no voice yet. Manual test plan: `docs/m1-checklist.md`.

```sh
# Debian/Ubuntu/Pop!_OS build dependencies
sudo apt install pkg-config libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libclang-dev
cargo build --release          # needs SSH access to the pando-assistant repository
target/release/pal daemon &    # one per session; socket at $XDG_RUNTIME_DIR/pando-pal.sock
target/release/pal status      # also: talk, toggle, show, hide, doctor
target/release/pal colour menta   # alamo, coral, menta, cielo, lila, grafito (saved)
target/release/pal state thinking # debug: force a character state; `pal state auto` undoes it
PAL_LOG=debug target/release/pal daemon   # verbose logs
```

Drag the character with the mouse and drop it on a window's title bar to perch there; it
follows the window and hides when the window is minimised, on another workspace, covered or
behind a fullscreen app. Drop it anywhere else and it falls to the bottom of the screen.
Clicking it toggles the listening pose (voice comes in M2). The tray icon (COSMIC status
area applet) has Show/Hide, Talk, Colour and Quit. Window tracking needs COSMIC; elsewhere
Pal stays on the screen edge.

Configuration lives in `~/.config/pando-pal/config.toml` (created with defaults on first
run): colour (`alamo`, `coral`, `menta`, `cielo`, `lila`, `grafito`), voice, Pando endpoint
override, model, and the app context sent to Pando. Bind the talk hotkey in COSMIC Settings >
Keyboard > Custom shortcuts to `pal talk`.
