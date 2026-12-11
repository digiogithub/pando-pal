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
- Local actions: built-ins, app launch, canned prompts. Never shell commands.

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

## Commands
- TBD once the stack is decided.
