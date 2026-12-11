# Pando Pal — product brief (from José, 2026-12-11)

## What José asked for

A new, **simple and fast** variation of the Pando Desktop Assistant frontend
(`/www/MCP/Pando/pando-assistant`, Rust + GPUI), much smaller in scope.

Inspiration: the small animated on-screen companions that have appeared recently
(Meta's Muse, the Grok bot, OpenAI "dots"): tiny animated elements that live on the screen
and you can interact with. Do not copy any of them; build an original character.

### Requirements

1. **Character**: an SVG-based animation. A "dot"-like creature: a soft, loosely shaped ball
   with eyes, with or without a mouth (only eyes is fine). Several colours to choose from.
   Idle animation, listening, thinking and speaking states.
2. **Placement**: it rests on the **top edge of a window** or on the screen (bottom edge /
   desktop). The user can **drag** it; dropped on a window it perches on that window's top
   edge and interacts with it (follows it when it moves, reacts when it closes, knows which
   app it sits on so that can be context for the request).
3. **Interaction**: click it to talk (also a global hotkey if the platform allows). Fast
   local **speech-to-text** and **text-to-speech**. Conversation must feel fluid
   (low latency, streaming, barge-in desirable).
4. **Backend**: requests go to **Pando**. The LLM/model configuration is the one Pando
   already has: Pal does not configure LLM providers itself.
5. **Fast memory**: a small, quick learning memory of basic things José usually says or
   uses (aliases, preferences, frequent commands, names), so he does not have to explain
   details every time, and so that common requests are **resolved before reaching the LLM**
   (local intent matching / shortcuts) when possible.
6. **Tray icon** to show/hide the companion. **Simple settings window** (colour, voice,
   STT/TTS model, hotkey, Pando endpoint, memory management).
7. **Platforms**: cross-platform desktop, but right now **Linux with Wayland** is what José
   uses (Pop!_OS COSMIC desktop). Wayland support is mandatory from day one.

### Stack question José wants analysed

- **Option A — Go + MyGo** (`github.com/egoist/mygo`), the native Go UI toolkit used in the new
  Pando native desktop app (`/www/MCP/Pando/pando/internal/nativeui/`, `cmd/desktop.go`,
  plan `.kb/pando/plans/native_desktop_mygo.md`). Same language as Pando; could reuse Pando's
  client code.
- **Option B — Rust**, because integrated voice models are easier (sherpa-onnx, Whistle STT,
  Piper TTS, cpal…) and pando-assistant already researched/built part of this
  (`docs/research/voice-stack.md`, GPUI with Wayland LayerShell).
- **Option C — voice via Alkahest** (`/www/MCP/Alchemai/alchemai-alkahest`), which José thinks
  already has a voice API (STT/TTS), though it may be more complicated to depend on.
- Any hybrid (e.g. Go UI + Rust/sherpa voice sidecar, or voice handled by Pando itself) if
  it is better. Argue it.

## Known hard points (verify, do not assume)

- **Wayland and other windows' geometry**: Wayland clients normally cannot read other windows'
  positions or place themselves at absolute coordinates. Perching on a window's top edge
  needs a compositor-specific source (COSMIC toplevel protocols, wlr-foreign-toplevel,
  KWin scripting, GNOME Shell extension, Hyprland/Sway IPC, AT-SPI accessibility as Pando's
  `desktop_*` tools do…) plus an overlay surface (layer-shell, click-through except the
  character). Find out what actually works on **COSMIC** and what the fallback is.
- Transparent, always-on-top, input-shaped (click-through) window per toolkit and per OS.
- Tray on Wayland (StatusNotifierItem / `ksni`), global hotkey on Wayland
  (XDG GlobalShortcuts portal, not available everywhere).
- Mic capture and echo cancellation while it speaks; model download size and first-run UX.
- How Pando exposes chat/streaming (AG-UI server in `internal/agui/`, API documented in
  `pando-assistant/docs/research/pando-api.md`) and whether a "fast path"/System One endpoint
  exists for cheap decisions.

## Expected output: application proposal

`docs/proposal.md` (English) with:

1. Product summary and scope of v0.1 (MVP) vs later.
2. Stack decision (A/B/C/hybrid) with a comparison and the reasoning; what is reused from
   pando-assistant, Pando and Alkahest.
3. Architecture: processes, UI/overlay, window tracking per platform (COSMIC first),
   voice pipeline, Pando integration, fast memory design (storage, matching, learning,
   when it bypasses the LLM).
4. Character design: SVG structure, states, animation approach, colours.
5. Risks and spikes to run first (with timebox).
6. Milestones with rough effort.
7. Open decisions for José (options + recommendation).
