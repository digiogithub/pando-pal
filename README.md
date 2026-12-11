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

TBD once the stack is decided.
