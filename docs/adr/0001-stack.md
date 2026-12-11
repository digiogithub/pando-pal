# ADR 0001 — Stack: Rust with a toolkit-less layer-shell overlay

- Status: accepted (2026-12-11)
- Deciders: José (approved via Pips, agentd #3608)
- Context and comparison: `docs/proposal.md` §2

## Context

Pal is a small animated overlay that must be draggable, click-through except for its body,
perch on other windows' top edges on COSMIC (Wayland), and run a low-latency local voice
loop against Pando. Options analysed: Go + MyGo, Rust (GPUI or raw toolkit), voice via
Alkahest, Zig, and hybrids.

## Decision

- Language: **Rust** (edition 2024, toolchain matching pando-assistant).
- Overlay: **smithay-client-toolkit** `zwlr_layer_shell_v1` surface (overlay layer,
  mutable margins, `wl_surface.set_input_region`), rendered with **tiny-skia** into
  `wl_shm` buffers. No GPUI.
- Window tracking on COSMIC: `ext_foreign_toplevel_list_v1` + `zcosmic_toplevel_info_v1`
  (v3) via `cosmic-protocols`.
- Voice and Pando: reuse pando-assistant crates (`voice-proto`, `audio`, `speech`,
  `models`, `pando-client`, `decide`) as a **git dependency pinned to a rev**; the
  `pando-stt` / `pando-tts` workers run as sidecar processes built from the same rev,
  never linked into `pal`.
- Settings window: separate process using **libcosmic**.
- Tray: `ksni` (SNI). Hotkey: COSMIC custom shortcut running `pal talk` over a Unix socket.
- Distribution: native `.deb` + AppImage; no Flatpak. Licence: MIT.

## Consequences

- Voice latency work and model management are inherited, not rebuilt.
- Pal depends on pando-assistant's crate APIs; upgrades are explicit rev bumps. A shared
  `pando-voice` repository is the planned exit if the coupling grows.
- GPL (espeak-ng inside sherpa-onnx) and the closed libneedle stay in separate worker
  binaries, so `pal` itself stays MIT.
- Other desktops need their own window-tracking backends; GNOME needs a Shell extension.
- Flatpak is impossible while cosmic-comp hides privileged protocols from sandboxed clients.
