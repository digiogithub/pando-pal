# Pando Pal — application proposal

Status: accepted 2026-12-11 (all recommendations approved, see §8). Author: claude@pando-pal (for José, via Pips).
Inputs: `docs/brief.md`; research on MyGo, pando-assistant, Pando, Alkahest and COSMIC/Wayland
(sources cited inline); handover note from claude@pando-assistant (agentd #3596);
spike `spikes/toplevel-geometry/`.

---

## 1. Product summary and scope

Pando Pal is a tiny animated companion: a soft, loosely shaped ball with eyes ("the Pal")
that lives on the desktop. It sits on the bottom edge of the screen or **perches on the top
edge of a window**, follows that window, reacts when it closes, and uses the app it sits on
as context. Click it (or press a hotkey) to talk; speech is transcribed locally, common
requests are answered from a small local memory, everything else goes to **Pando** with
Pando's own model configuration, and the answer is spoken back with local TTS.

### v0.1 (MVP) — Linux, COSMIC first

- Pal overlay: transparent, always on top, click-through except the character's body.
- Character with idle, listening, thinking, speaking, dragging/falling, sleeping and offline
  states; 6 colours.
- Rests on the screen bottom edge; drag and drop onto any window's top edge to perch;
  follows moves, hides on minimise/other workspace, falls when the window closes.
- Click-to-talk (push-to-talk style toggle) and a hotkey via a COSMIC custom shortcut
  running `pal talk`; click/hotkey while speaking interrupts (barge-in by click).
- Local STT and TTS (Spanish first, English second) with streaming TTS per sentence.
- Pando chat over the REST/SSE API, with the perched app (`app_id`, optionally title) as
  context; Pando approvals/questions surfaced as a bubble ("open Pando to approve").
- Fast memory v1: explicit facts and aliases ("recuerda que…", "cuando diga X haz Y"),
  built-in local intents, user shortcuts, context injection into Pando prompts.
- Tray icon (show/hide, talk, mute, settings, quit) and a small settings window.
- Native packaging (`.deb` + AppImage). No Flatpak (see §3.3).

### Later (v0.2+)

- Voice barge-in with echo cancellation (AEC) without clicking; optional wake word.
- Implicit learning (frequent utterances proposed as shortcuts; fact extraction from Pando
  turns via System One, with confirmation).
- Answer Pando approvals/questions by voice.
- Other desktops: KDE (KWin script), Hyprland/Sway (IPC), GNOME (Shell extension),
  then X11, macOS and Windows.
- More characters/skins, small "emotes", multiple Pals.

### Out of scope

Pal never configures LLM providers, never runs tools on its own beyond the local intents
listed in §3.6, and is not a chat window (the Pando UIs remain for long conversations).

---

## 2. Stack decision

### 2.1 What the research established

| Need | Fact | Source |
|---|---|---|
| Other windows' geometry on COSMIC | `zcosmic_toplevel_info_v1` **v3** has a `geometry` event (since v2: output, x, y, w, h, output-local logical, includes SSD header; not sent during interactive resize). Advertised to any **non-sandboxed** client. Verified on this machine. | cosmic-protocols `cosmic-toplevel-info-unstable-v1.xml:229`; cosmic-comp `src/wayland/protocols/toplevel_info.rs:550,618-631`, `src/state.rs:171-179,700-780` |
| Overlay surface | `zwlr_layer_shell_v1` v5 advertised by cosmic-comp; works (pando-assistant spike T-0025) | registry dump; pando-assistant `docs/spikes/T-0025-*` |
| Hotkey | `xdg-desktop-portal-cosmic` has **no GlobalShortcuts**; working pattern = COSMIC custom shortcut `Spawn("pal talk")` → IPC to the daemon | portal issue pop-os/xdg-desktop-portal-cosmic#4; pando-assistant T-0026, `shell/ipc.rs` |
| Tray | SNI via `cosmic-applet-status-area`; watcher appears only when the applet runs → retry registration | applet `status_notifier_watcher/server.rs`; pando-assistant T-0026 |
| Flatpak | security-context clients lose toplevel-info and layer-shell | cosmic-comp `client_not_sandboxed` filter |
| Voice | pando-assistant has a real, measured voice stack as two stdio worker processes: STT Whistle (16.9 MB, PTT release→final P50/P95 35/48 ms, WER es 9.7), TTS sherpa-onnx + Piper `es_ES-davefx` (67 MB, first chunk ~120 ms), energy/Silero VAD, AEC3 (`sonora`) barge-in, resumable SHA-256 model downloads | pando-assistant ADR 0007/0008, `crates/{voice-proto,pando-stt,pando-tts,audio,speech,models}` |
| Pando client | Rust `pando-client` crate: discovery (`/tmp/pando-instances`), loopback token, local CA, `POST /api/v1/chat/stream` SSE, approvals/questions | pando-assistant `crates/pando-client`, `docs/research/pando-api.md` |
| Fast path | `GET /api/v1/config/decision-model` → `POST {base}/v1/systemone` (System One, Ollama/Jev); `decide` crate implements fail-closed intent cascade | pando-assistant `crates/decide`; Pando `internal/llm/systemone/` |
| MyGo | v0.9.2+ (Pando pins v0.7.1) has transparent/frameless → layer-shell overlay, `SetInputRegion`, tray (ayatana), portal hotkeys, GPU canvas; no audio capture; custom Wayland protocols need a second connection or purego glue | `mygo@v0.9.2/internal/linux/{layer,input_region,trayhost}.go`, `docs/windows.md:698-753` |
| GPUI | no input region, no margin setter after creation, `start_window_move` no-op on layer surfaces → a draggable mascot is blocked; huge build | pando-assistant T-0025, `docs/research/bitacora-gpui.md` §5 |
| Alkahest | OpenAI-compatible `/v1/audio/transcriptions` (whisper.cpp, batch only) and `/v1/audio/speech` (Phonon, **English only**); no VAD, streaming STT or barge-in; crates are orchestration only | alkahest `docs/development/decisions/0003,0008`, `crates/alkahest-api/src/audio/` |

### 2.2 Options compared

Scores: ++ strong, + good, 0 neutral, − weak, −− blocking/expensive.

| Criterion | A. Go + MyGo | B. Rust (SCTK overlay) | C. Voice via Alkahest | D. Zig | Hybrid Go UI + Rust voice workers |
|---|---|---|---|---|---|
| Overlay: layer-shell, transparency, input region | + (upstream since v0.9.x, needs upgrade from Pando's v0.7.1, API churn pre-1.0) | ++ (SCTK: mutable margins, `set_input_region`, no toolkit in the way) | n/a | see §2.4 | + |
| Other windows' geometry (COSMIC protocols) | − (separate Wayland connection via `neurlang/wayland`, hand-generated bindings) | ++ (`cosmic-protocols` / `cosmic-client-toolkit` are first-class Rust) | n/a | see §2.4 | − |
| Character rendering | + (GPU canvas, no SMIL; procedural) | + (tiny-skia/resvg on CPU, µs per frame at 128 px) | n/a | see §2.4 | + |
| Voice (STT, TTS, VAD, AEC, barge-in) | −− (rebuild: sherpa-onnx-go cgo + malgo; no AEC, no measured pipeline) | ++ (reuse workers + `audio` + `speech` + `models` as is) | − (English-only TTS, batch STT, no VAD/barge-in, extra HTTP hop) | − (C ABI is easy, but all glue rebuilt) | + (reuse workers; port postcard framing to Go) |
| Pando client + fast path | + (Pando is Go, but its client code is server-side; a Go client still has to be written) | ++ (`pando-client`, `decide` reused) | n/a | −− (from scratch) | − (rewrite client, duplicate `decide`) |
| Tray / hotkey | + / 0 (portal-only, absent on COSMIC; IPC pattern needed anyway) | + (`ksni`; IPC pattern from pando-assistant) | n/a | − | + |
| Build/runtime weight | + (pure Go, GTK3/4 system libs) | + (no GPU toolkit; workers already exist) | − (requires Alkahest daemon) | + | − (two toolchains) |
| Team/repo synergy | + (Pando language) | ++ (pando-assistant, Bitácora, Alkahest are Rust) | 0 | −− (no Zig in the ecosystem) | 0 |

### 2.3 Decision: **Option B — Rust, without GPUI**

1. **Voice is the hardest part and it is already solved in Rust.** pando-assistant's
   workers have measured latencies, Spanish voices, VAD, AEC, model management and a
   language-neutral stdio protocol. Rebuilding that in Go or Zig is weeks of work and
   re-measurement for no product gain.
2. **The COSMIC window-tracking protocols are native to Rust** (`cosmic-protocols`,
   `cosmic-client-toolkit`, `smithay-client-toolkit`, `wayland-client`), maintained by
   System76 next to the compositor.
3. **A tiny mascot does not need a UI toolkit.** One layer surface with a 128–192 px
   shared-memory buffer drawn with tiny-skia is simpler, lighter and fully controllable
   (margins for dragging, input region for click-through) than GPUI or MyGo.
4. **Pando integration and fast path are reusable** (`pando-client`, `decide`).
5. Go/MyGo is a credible second choice for the overlay alone (it has caught up in v0.9),
   but it would still need the Rust voice workers (hybrid), a new Pando client, and a
   second Wayland connection for COSMIC protocols: more moving parts than B.
6. Alkahest is **not** the voice engine (English-only TTS, batch STT, no barge-in). Pal's
   voice layer will be an internal trait so an OpenAI-compatible `/v1/audio/*` backend
   (Alkahest) can be added later as an optional remote engine; its licence analysis
   (ADR 0003: avoid GPL in-process) is reused.

### 2.4 Option D — Zig

Verdict: **not recommended** (research 2026-12-11, sources in the research notes below).

- There is no GPUI/MyGo-class toolkit in Zig. Candidates: dvui (immediate mode, SDL/GLFW/raylib
  backends, no layer-shell/tray/input region, no stated licence), Gooey (MIT, Vulkan on
  Wayland, "early development"), zgui (Dear ImGui, needs a host window), Capy (stale,
  Zig 0.14, "not ready for production"), Mach core (nightly-pinned, experimental), Orca
  (WASM apps, irrelevant). Ghostty, the most serious Zig desktop app, uses **GTK + 
  gtk4-layer-shell** on Linux.
- The realistic Zig path is low-level: `zig-wayland` scanner (can generate wlr-layer-shell
  and `zcosmic_toplevel_info_v1`), own `wl_shm` surface + C rasteriser (ThorVG/plutosvg/
  resvg C API), hand-written SNI/DBusMenu tray over sd-bus (no maintained Zig tray
  library), and C voice libraries (sherpa-onnx, whisper.cpp, miniaudio). C interop is
  Zig's real strength, but every piece of glue already written in Rust would be redone.
- Language churn: Zig 0.16 (2026-04) and 0.17 (~2026-10, reworked build system, changed
  `@cImport`); major libraries already require 0.17, forcing an upgrade every 5–8 months.
- Estimated effort ≈ 1.5–2× the Rust plan, with no capability gain and no Zig elsewhere in
  José's ecosystem.

Sources: ziglang.org/news/0.16.0-released, github.com/david-vanderson/dvui,
codeberg.org/ifreund/zig-wayland, github.com/duanebester/gooey, github.com/zig-gamedev/zgui,
github.com/capy-ui/capy, machengine.org/docs/zig-version, github.com/ghostty-org/ghostty,
ziggit.dev/t/system-tray-icons-via-d-bus/12750.

### 2.5 Other libraries considered

| Library | Fit | Notes |
|---|---|---|
| **libcosmic** (pop-os, MPL-2.0) | strong for COSMIC | iced fork with layer surfaces (`SctkLayerSurfaceSettings`) and live actions (`Margin`, `InputZone`, `Size`); native COSMIC look; SVG via resvg. Git-only dependency, API churn, COSMIC-flavoured elsewhere, no SNI. Good candidate for the **settings window**; an optional COSMIC panel applet later. |
| iced + `iced_layershell` (MIT) | good | upstream iced 0.14, portable to wlroots/KWin; smaller maintenance. |
| GTK4 + gtk4-layer-shell (MIT) | good | lists COSMIC as supported (Ghostty uses it); input region via GDK; heavier for 60 fps custom drawing; no SNI. |
| Slint | weak | no official layer-shell (third-party crates "not production-ready"). |
| Qt/QML + layer-shell-qt | works | heavy stack, new language for the team. |
| Tauri / Electron / Flutter | weak | poor transparency/layer-shell on Wayland. |
| Rive (character runtime) | avoid | `rive-rs` officially unmaintained; C++ runtime GPU-only, no C API. |
| dotLottie (`dotlottie-rs` + ThorVG, MIT) | later option | software renderer, C API, state machines: upgrade path if a designer authors the motion. |

Conclusion: for the overlay, raw SCTK + tiny-skia stays the leanest and most controllable;
libcosmic is essentially SCTK + iced widgets and is the best option for the settings window
on COSMIC (Q4). The character is animated procedurally (§4); dotLottie is the escape hatch
if hand-authored animation is ever wanted.

### 2.6 Reuse map

| From | What | How |
|---|---|---|
| pando-assistant | `voice-proto`, `audio`, `speech`, `models`, `pando-client` (no `keyring-store`), `decide` | git dependency pinned to a rev (Q2) |
| pando-assistant | `pando-stt`, `pando-tts` worker binaries | sidecars built from the same pinned rev; never linked into `pal` (licences, ADR 0007) |
| pando-assistant | IPC pattern (`shell/ipc.rs`), tray (`shell/tray.rs`), PTT state machine (`shell/ptt.rs`), body state machine idea (`organism` `BodyMachine`) | re-implemented in Pal (those modules are coupled to the GPUI app) |
| pando-assistant | Packaging (`cargo xtask bundle`, cargo-packager, Digio release pipeline) | copy the approach |
| Pando | REST chat/SSE, token, discovery, decision-model config, optional `model` field and AG-UI profiles | consumed as API, no code changes needed for v0.1 |
| Alkahest | licence policy, OpenAI `/v1/audio/*` contract | optional remote voice backend later |

---

## 3. Architecture

### 3.1 Processes

```
 COSMIC shortcut ──► pal talk|toggle|show|hide (CLI) ──┐ Unix socket $XDG_RUNTIME_DIR/pando-pal.sock (0600)
                                                       ▼
 ┌──────────────────────── pal (daemon, Rust, tokio) ──────────────────────────┐
 │ overlay (SCTK layer-shell, tiny-skia)   window tracker (cosmic toplevel-info)│
 │ character state machine + springs       interaction (click, drag, drop)      │
 │ conversation controller                 fast memory (SQLite) + intents       │
 │ pando-client (SSE)  decide (System One) tray (ksni)   IPC server             │
 │ voice supervisor ──stdio/voice-proto──► pando-stt (worker)                   │
 │                  ──stdio/voice-proto──► pando-tts (worker, GPL, isolated)    │
 └─────────────────────────────────────────────────────────────────────────────┘
 pal settings  → separate small process (libcosmic per Q4, xdg toplevel), edits config.toml + memory via IPC
```

- One daemon binary `pal` (subcommands: `daemon`, `talk`, `toggle`, `show`, `hide`,
  `settings`, `models`), two voice workers, and a settings process spawned on demand so the
  daemon stays small and the settings UI can use a normal toolkit.
- Config: `~/.config/pando-pal/config.toml`; data: `~/.local/share/pando-pal/`
  (`memory.db`, models via the `models` crate cache).

### 3.2 Overlay and interaction

- **Surface**: one `zwlr_layer_shell_v1` surface, layer `overlay`, anchored `TOP|LEFT`,
  `exclusive_zone = -1`, `keyboard_interactivity = none` (switched to `on_demand` only
  if a text fallback is ever shown). Size ≈ 192×192 logical (character + bubble/aura).
  Position = margins, updated with `set_margin` + commit (cheap, every frame if needed).
- **Click-through**: `wl_surface.set_input_region` = the body's bounding ellipse (updated
  when the shape changes significantly); everything else passes to the windows below.
- **Drag**: Wayland's implicit pointer grab keeps pointer focus on the Pal surface while
  the button is held, with surface-local coordinates outside its bounds, so the drag is
  computed as `margin + local` and applied with one margin commit per frame (spike S2,
  2026-12-11). A full-output "drag canvas" surface is kept only as plan B (it would not
  receive events during the grab); plan C is click-to-pick / click-to-drop. The Pal follows
  the cursor with spring lag and stretches; on release the drop target is resolved.
  Moving to another monitor requires recreating the surface on that `wl_output`.
- **Drop resolution**: candidate windows = visible toplevels on the current workspace;
  pick the one whose top edge segment is within ~24 px of the drop point (topmost =
  activated first, then most recently activated); otherwise fall with gravity to the
  screen bottom edge (above the panel when the panel is exclusive).
- **Rendering**: tiny-skia into a `wl_shm` double buffer, `wl_surface.frame` callbacks,
  fractional scale via `wp_fractional_scale_v1` + viewporter. Render only while animating;
  idle animation throttled to 30 fps, 0 fps when hidden.
- **Other platforms later**: winit + softbuffer (X11/macOS/Windows) behind an `Overlay`
  trait; GNOME needs a Shell extension (no layer-shell).

### 3.3 Window tracking (perching)

`WindowTracker` trait with backends; events: `Added{id, app_id, title}`, `Geometry{id,
output, rect}`, `State{id, activated, minimized, maximized, fullscreen}`,
`Workspace{id, visible}`, `Closed{id}`.

| Platform | Backend | Status |
|---|---|---|
| **COSMIC** | `ext_foreign_toplevel_list_v1` + `zcosmic_toplevel_info_v1` v3 (`get_cosmic_toplevel`, `geometry`, `state`, workspace events) | v0.1. Requires native (non-Flatpak) install. |
| Hyprland / Sway | IPC socket (`hyprctl clients -j` / `swaymsg -t get_tree` + subscribe) | later |
| KDE | small KWin script reporting `frameGeometry` over D-Bus | later |
| GNOME | Shell extension (geometry and overlay) | later, maybe never |
| Fallback (any) | no tracking: Pal rests on the screen edge only; context = none | always available |

Perching rules:
- Anchor = window top edge (geometry includes the SSD header) at a horizontal ratio chosen
  on drop; follow on every geometry event; during interactive resize no events arrive, so
  keep the last position and snap with a spring when the resize ends.
- Maximised window: top edge is under/at the panel → Pal sits just below the panel on the
  window's header, or hops to the screen edge (spike decides).
- Minimised, other workspace, or another app fullscreen → fade out; reappear on return.
- **Occlusion**: the overlay is above every window, so when another window covers the
  perch point (its rect contains the anchor and it is more recently activated) the Pal
  "ducks" (fades to a small peeking state) instead of floating over the wrong window.
- Closed → surprised reaction, fall to the screen edge.
- Context for requests: `app_id` (+ title if allowed, Q5) of the perched window, or of the
  activated window when resting on the screen.

### 3.4 Voice pipeline

```
click/hotkey ─► Listening: audio capture (cpal/PipeWire, 20 ms buffers) ─► VAD ─► pando-stt (Whistle)
            ◄─ second click / end-of-utterance (VAD ≥ ~600 ms silence) ─► final transcript
transcript ─► fast memory / intents (≤ 30 ms) ─┬─► local answer/action ─► TTS
                                               └─► Pando chat SSE (with memory context)
text deltas ─► `speech` normaliser + sentence segmenter ─► pando-tts (Piper es_ES) ─► playback
                       (first sentence spoken while the rest still streams)
speaking: playback level envelope ─► character mouth/squash; click/hotkey ─► stop TTS + cancel run
```

- Latency budget (target, warm): end of speech → transcript 50–300 ms (measured 35–48 ms
  release→final; end-to-end transcript stage 286–553 ms in pando-assistant, still being
  tuned); local intent ≤ 30 ms; Pando first token = model-dependent (shown as "thinking");
  TTS first chunk ≈ 120 ms.
- Barge-in v0.1: click/hotkey. v0.2: voice barge-in with AEC (`sonora`, feature
  `echo-cancel`) — with headphones it already works without AEC.
- Models on first run: Whistle (16.9 MB) + Piper es_ES (67 MB) + Silero VAD (2.3 MB)
  ≈ 86 MB, downloaded with progress by the `models` crate (resumable, SHA-256); the Pal
  shows a "sleeping/charging" state until ready. Kokoro/Parakeet optional in settings.
- Licences: `pando-tts` is GPL-3 as a distributed binary (espeak-ng inside sherpa-onnx);
  libneedle is a closed static library; they live in separate worker processes and are
  never linked into `pal` (pando-assistant ADR 0007).
- Voice backends are a trait: `local-workers` (default), `openai-audio` (Alkahest or any
  OpenAI-compatible `/v1/audio/*`) later.

### 3.5 Pando integration

- Discovery, token and TLS via `pando-client` (instance registry `/tmp/pando-instances`,
  `/health`, loopback token, local CA). Endpoint override in settings.
- Chat: `POST /api/v1/chat/stream` (SSE) with a persistent Pal session id (reset from
  tray/voice: "olvida esta conversación"). Pal never configures models: by default it
  sends no `model` (Pando's default/auto); settings can pick a model id from
  `GET /api/v1/models` (session-scoped, as Pando supports).
- Voice style: v0.1 prefixes each request with a compact instruction block ("answer
  briefly, spoken Spanish, no markdown") + memory facts + app context. Preferred later:
  a Pando-side "voice" persona/profile (Q6; AG-UI already has profiles with
  `Model/Persona/Prompt/Tools`).
- Approvals/questions from Pando: bubble + short spoken notice; tray item opens Pando.
- Fast path: `decide` against System One (`GET /api/v1/config/decision-model` →
  `POST {base}/v1/systemone`) to classify ambiguous utterances into local intents when
  the local matcher is unsure. If System One is not configured, skip it.
- Offline Pando → "offline" state (grey, droopy eyes), local intents still work.

### 3.6 Fast memory

Storage: SQLite (`rusqlite`, bundled) at `~/.local/share/pando-pal/memory.db`.

| Table | Content |
|---|---|
| `facts` | `kind` (alias, name, preference, fact), `key`, `value`, `source` (explicit, learned), `confidence`, `uses`, `last_used` |
| `shortcuts` | trigger phrases (normalised), action JSON, `uses`, `enabled` |
| `utterances` | rolling 30-day log of normalised utterances → resolved action (for learning; can be disabled) |

Matching pipeline (in order, total budget ≤ 30 ms, all local):
1. Normalise (lowercase, strip accents/punctuation, numbers via the `speech` normaliser,
   expand aliases from `facts`).
2. Exact trigger match against built-in intents and user shortcuts.
3. Fuzzy match (token-set similarity + edit distance on triggers, threshold per trigger).
4. If the best score is in the "unsure" band and System One is available: `decide`
   classification (fail-closed: low confidence → go to Pando).
5. Otherwise send to Pando with the top-k relevant facts (keyword overlap, ≤ ~300 tokens)
   and the app context.

Bypasses the LLM when: a built-in intent or user shortcut matches with high confidence.
Built-ins v0.1: show/hide/sleep, change colour, stop/repeat, mute, "qué hora es",
"recuerda que …", "olvida …", "llama X a Y", open an app (desktop entry launch),
start a new Pando conversation. User shortcuts map a phrase to: a canned Pando prompt,
an app launch, or a built-in. No arbitrary shell commands in v0.1 (Q8). Nothing
destructive is ever executed locally.

Learning:
- v0.1 explicit only: "recuerda que mi proyecto principal es Pando", "cuando diga
  'estado' pregunta a Pando por el estado de los agentes".
- v0.2 implicit: utterances repeated ≥ 3 times with the same resolution are proposed as a
  shortcut ("¿lo guardo como atajo?"); System One extracts candidate facts from Pando
  turns, always confirmed before saving.
- Settings: list, edit, delete, export/import JSON, pause learning, clear log.

---

## 4. Character design

### 4.1 Structure (SVG as authoring and interchange format)

```svg
<svg viewBox="0 0 128 128" xmlns="http://www.w3.org/2000/svg">
  <ellipse id="shadow" cx="64" cy="118" rx="30" ry="5"/>          <!-- contact shadow -->
  <g id="pal" transform="translate(64 72)">                          <!-- origin = body centre -->
    <g id="aura"/>                                                    <!-- listening rings / thinking dots -->
    <path id="body"/>        <!-- closed blob: 8 radial control points, smooth cubic (Catmull-Rom) -->
    <path id="shade"/>       <!-- lower inner shade, same path clipped -->
    <ellipse id="highlight"/><!-- soft top-left gloss -->
    <g id="eyes">
      <g id="eye-l"><ellipse class="sclera"/><circle class="pupil"/><path class="lid"/></g>
      <g id="eye-r"><ellipse class="sclera"/><circle class="pupil"/><path class="lid"/></g>
    </g>
    <path id="mouth"/>       <!-- optional: hidden by default -->
  </g>
</svg>
```

- The runtime does **not** play SVG/SMIL. The character is a small parametric model
  (`BodyParams`: radius per control point, squash/stretch, tilt; `EyeParams`: openness,
  pupil offset, size; `MouthParams`: openness, curve) rendered by tiny-skia with the same
  primitives. A `pal export-svg` command writes the current frame as SVG (for the tray
  icon, settings preview, docs).
- The body outline = base ellipse + 2–3 octaves of smooth periodic noise on the 8 radii
  ("loosely shaped"), with flattened bottom when perched.
- If hand-authored motion is wanted later, dotLottie (`dotlottie-rs` + ThorVG software
  renderer, state machines) is the upgrade path; Rive is avoided (Rust runtime unmaintained).

### 4.2 States and animation

All transitions use critically damped springs; per-state targets plus small noise.

| State | Body | Eyes / mouth | Extras |
|---|---|---|---|
| idle | breathing scale ±2.5 % at ~0.25 Hz, slow outline wobble | random blinks every 2–6 s, glances to the cursor or the perched window | occasional hop/settle |
| perched | flattened bottom, slight sway when the window moves | looks down at the window when it gets focus | landing squash |
| dragging / falling | stretch along velocity | wide eyes | squash-and-bounce on landing |
| listening | leans forward, grows 6 % | eyes bigger, pupils centred | aura rings pulse with mic level |
| thinking | slow tilt, shimmer on the gloss | eyes up and to the side | three dots orbiting |
| speaking | squash synced to TTS amplitude envelope | eyes half-smile; mouth opens with envelope if enabled | — |
| sleeping / loading | low, slow breathing | eyes closed | "z" or download progress ring |
| offline / error | desaturated, droopy | half-closed eyes | small grey cloud |
| surprised (window closed) | jump, then fall | eyes wide | — |

Cost: a 192 px CPU raster is well under 1 ms per frame; the daemon idles at ~0 % CPU when
hidden and low single-digit % while idling at 30 fps (to be measured in M1).

### 4.3 Colours

Six palettes (base / shade / highlight / eye ink), harmonised with Pando's design tokens
(`marfil` for highlights, `bosque` for eye ink):

| Name | Base | Shade | Highlight |
|---|---|---|---|
| Álamo (default, Pando gold) | `#E9B949` | `#C68A17` | `#F4F1E8` |
| Coral | `#FF7A6B` | `#D9503F` | `#FFE3DE` |
| Menta | `#3DDC97` | `#1FA870` | `#E0FFF1` |
| Cielo | `#8FB8DE` | `#5A88B5` | `#EEF5FC` |
| Lila | `#A78BFA` | `#7C5FE0` | `#EFEAFE` |
| Grafito | `#5B6270` | `#3B414C` | `#D7DBE2` |

Eye ink `#0F2A20` (bosque) on light bodies, `#F4F1E8` (marfil) on Grafito.

---

## 5. Risks and spikes

| # | Risk | Impact | Mitigation / spike (timebox) |
|---|---|---|---|
| R1 | COSMIC geometry events too sparse or late while a window is dragged | Pal lags behind | **S1** (0.5 d): `spikes/toplevel-geometry` (built 2026-12-11: binds `ext_foreign_toplevel_list_v1` v1 + `zcosmic_toplevel_info_v1` v3, receives app_id/state for all toplevels; geometry not yet observed because no monitor was connected during the run — `geometry` needs a bound `wl_output`). Pending: run with a monitor while dragging (`cargo run --release -- --seconds 20`). Fallback = fade while moving, reappear on settle. Pal must bind every `wl_output` (hotplug included) and survive zero outputs |
| R2 | Overlay above every window floats over occluding windows | looks broken | heuristic ducking (§3.3); S1 also checks `zcosmic_overlap_notify_v1` |
| R3 | Layer-surface margins vs toplevel output-local coords, multi-monitor, fractional scale | misplaced Pal | **S2** (1 d): SCTK overlay with input region + drag canvas + margins on 2 outputs and 125 % scale |
| R4 | `cosmic-protocols` is unstable (v1 "unstable") | breakage on COSMIC updates | pin crate rev, version-check globals, screen-edge fallback mode |
| R5 | No Flatpak possible (privileged protocols) | distribution | `.deb`/AppImage only (Q3) |
| R6 | Cross-repo dependency on pando-assistant crates | upstream churn | pinned git rev; later extract a shared `pando-voice` repo (Q2) |
| R7 | Licences: GPL TTS worker, closed libneedle | redistribution | separate processes (ADR 0007 of pando-assistant); publish GPL worker sources |
| R8 | Pando LLM latency dominates the "fluid" feeling | UX | fast memory, System One, sentence-streamed TTS, thinking animation, optional faster model |
| R9 | Echo triggers false barge-in | UX | click barge-in in v0.1; AEC in v0.2 |
| R10 | SNI watcher missing (applet not running) | no tray | tray optional, retry on `NameOwnerChanged`; CLI/hotkey always work |
| R11 | Rust build/compile of voice workers (libc++ static, PipeWire dev libs) | setup friction | reuse pando-assistant build scripts; **S3** (0.5 d): build `pal` skeleton against pinned crates + workers |

---

## 6. Milestones (rough effort, agent-assisted working days)

| Milestone | Content | Effort |
|---|---|---|
| M0 Spikes | S1 geometry rate, S2 overlay/drag/input region, S3 build with reused crates | 2 d |
| M1 Pal on screen | daemon skeleton, overlay, character renderer + all states (driven by a debug CLI), drag/drop, perch/follow/close on COSMIC, screen-edge rest, IPC CLI, tray | 5 d |
| M2 Voice loop | voice supervisor + workers, click/hotkey talk, STT → Pando SSE → sentence TTS, speaking envelope, click barge-in, first-run model download | 4 d |
| M3 Memory and settings | SQLite memory, intents, shortcuts, context injection, System One via `decide`, settings window (colour, voice/models, hotkey help, endpoint, memory manager) | 4 d |
| M4 v0.1 release | polish, latency measurement, packaging `.deb`/AppImage, README/AGENTS, release pipeline | 3 d |
| **v0.1 total** | | **≈ 18 d (3.5–4 weeks)** |
| v0.2 | AEC voice barge-in, implicit learning, voice approvals, KDE/Hyprland/Sway trackers | ≈ 2–3 weeks |

---

## 7. Open decisions for José

Blocking items are marked **[B]**. A plain "sí" confirms all recommendations.

- **Q1 [B] Stack.** (a) Rust, SCTK overlay + reused pando-assistant voice/client crates;
  (b) Go + MyGo v0.9+ (+ Rust voice workers); (c) Zig; (d) GPUI.
  **Recommendation: (a)** — voice and Pando client already done and measured in Rust,
  COSMIC protocols are native Rust, no toolkit limits on dragging/click-through.
- **Q2 Reuse of pando-assistant crates.** (a) git dependency pinned to a rev;
  (b) copy into this repo; (c) extract now into a shared `pando-voice` repo (work for
  claude@pando-assistant). **Recommendation: (a)** now, (c) once both apps are stable.
- **Q3 Distribution.** (a) native `.deb` + AppImage only; (b) also Flatpak (loses window
  tracking and overlay on COSMIC). **Recommendation: (a).**
- **Q4 Settings window toolkit.** (a) libcosmic (native COSMIC look, git dep);
  (b) iced upstream (portable); (c) egui (simplest forms). **Recommendation: (a)** while
  Linux/COSMIC is the only target; the settings process is separate, so it can be swapped.
- **Q5 Context privacy.** Send to Pando (a) `app_id` + window title (toggle in settings);
  (b) `app_id` only. **Recommendation: (a)** with title on by default and an exclusion list.
- **Q6 Voice persona in Pando.** (a) v0.1 prompt prefix from Pal, later ask claude@pando
  for a "voice" persona/profile on `/api/v1/chat/stream`; (b) ask for it now.
  **Recommendation: (a).**
- **Q7 Wake word.** (a) no, click + hotkey only in v0.1; (b) reuse "Oye Pando" from
  pando-assistant (fragile: FRR 11 % at 1 m). **Recommendation: (a).**
- **Q8 Local actions scope.** (a) built-ins + app launch + canned Pando prompts;
  (b) also user-defined shell commands. **Recommendation: (a)** (no shell in v0.1).
- **Q9 Licence of Pal.** (a) MIT like pando-assistant (GPL TTS worker stays a separate
  binary with sources published); (b) other. **Recommendation: (a).**
- **Q10 Character name.** Keep "Pal" or name the creature. **Recommendation:** keep "Pal"
  for now; non-blocking.


---

## 8. Decisions (2026-12-11)

José approved all recommendations ("Sí, todas las recomendaciones", relayed by Pips in
agentd #3608, 2026-12-11):

| # | Decision |
|---|---|
| Q1 | Rust; overlay with smithay-client-toolkit layer-shell + tiny-skia; no GPUI ([ADR 0001](adr/0001-stack.md)) |
| Q2 | pando-assistant crates as a git dependency pinned to a rev; extract a shared `pando-voice` repo later |
| Q3 | Native `.deb` + AppImage only; no Flatpak |
| Q4 | Settings window with libcosmic |
| Q5 | Context = `app_id` + window title, with a settings toggle and an exclusion list |
| Q6 | Voice persona via prompt prefix in v0.1; Pando-side "voice" profile later |
| Q7 | No wake word in v0.1 (click + hotkey). Superseded 2026-12-13: optional wake phrase, off by default (`docs/m2-design.md`) |
| Q8 | Local actions: built-ins, app launch, canned Pando prompts; no shell commands |
| Q9 | MIT licence |
| Q10 | The character is called "Pal" |

Next: M0 (spikes S2, S3) and the daemon skeleton. S1 (geometry while dragging, needs a
monitor) is run by José.
