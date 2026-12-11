# Pando Pal

A small animated desktop companion for [Pando](../../MCP/Pando/pando): a soft SVG "blob"
with eyes (optionally a mouth) that lives on top of your desktop, perches on the top edge
of windows or of the screen, and talks with you by voice. Click it (or a hotkey) to talk;
it transcribes locally, answers fast from a small local memory when it can, and otherwise
forwards the request to a running Pando instance using Pando's own LLM configuration.

> **Status:** project created on 2026-12-11. Analysis and application proposal in progress
> (see `docs/brief.md`). No code yet.

## Goals

- Cross-platform desktop (Linux first, **Wayland** required; macOS/Windows later).
- Fluid, low-latency voice loop: fast local STT and TTS.
- Uses the LLM/model configuration of Pando (no separate LLM setup).
- Tray icon to show/hide the companion; simple settings window (colour, voice, hotkey, Pando endpoint).
- Small fast memory of user habits and phrases, resolved before reaching the LLM.

## Install / usage

TBD once the stack is decided.
