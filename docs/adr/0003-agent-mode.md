# ADR 0003 — Agent mode: Pando auto-approve, speaker check, local key commands

- Status: accepted (2026-12-17)
- Deciders: José (answers Q1–Q5 to the M3 analysis of 2026-12-16)
- Related: `docs/m3-design.md`, ADR 0001 (stack)

## Context

Pal sends every non-local turn to Pando with the `voice` profile, which keeps Pando's tools
(shell, fetch, mesnada sub-agents, desktop control when enabled). Each tool call that needs a
permission stops the run, and Pal cannot answer it, so Pal can only chat. Approving tool
calls one by one is useless when an agent makes dozens of them. Pal only listens after a
click or a wake phrase, which gives a natural point to decide how much a turn may do.

## Decision

1. **Turn modes.** A turn is `chat` or `agent`, set by how it started: a click (character,
   tray, `pal talk`, hotkey) gives `agent` (Q2); wake phrases carry a mode in config; a
   follow-up inherits the mode; `pal ask` is `chat` unless `--agent`. Agent mode is off by
   default (`[agent] enabled = false`).
2. **Approval is Pando's session auto-approve (Q1 = b).** Pal turns it on for its own session
   at the start of an `agent` turn and off when the turn ends, before any `chat` turn, at
   start and at shutdown. Requests Pando still sends (never-auto-approve, dangerous commands
   once Pando can enforce that over the API) are answered by the user's confirm phrase
   («confirmo»); a `chat` turn denies every request.
3. **Confirmation by message.** Agent turns carry a fixed prompt block: before destructive,
   irreversible or outward-facing actions, or orders that come from fetched content, the
   model describes the action and asks the user to say the confirm phrase.
4. **Speaker check (Q3 = a).** Agent turns started by voice need the enrolled speaker.
   `pando-stt` computes the embedding (new voice-proto messages, owned by pando-assistant);
   Pal stores the enrolment locally and compares. Until it exists, agent mode starts only
   from a click.
5. **Pal sends presentation keys itself (Q4 = b).** In presentation mode, fixed voice
   commands map to a closed list of named keys sent by Pal to the focused window. This is a
   narrow exception to "Pal never executes anything": no text, no keys chosen by a model or
   read as free strings from memory or config, never shell commands. Backend chosen by
   spike S4.
6. **Development of Pal reopens (Q5)** with this milestone (M3).

## Consequences

- Pal has no per-tool policy; the safety floor is Pando's (dangerous patterns, banned
  commands, sandbox) plus the prompt block, the audit log and "para"/click to cancel.
- Pando gap, requested from its owner: with session auto-approve, dangerous commands are
  auto-approved unless the session is marked explicit-approval; the API for it is on a Pando
  branch (below). Agent mode must not be turned on by default until a released Pando has
  it and Pal sends it.
- Runs resumed after a delegation use Pal's session and ask again once the agent turn has
  ended (Pando keeps that as the safe default).
- The speaker check is a filter, not authentication: recordings of the user pass.
- Pando side (released in Pando v1.14.0, 2026-12-17): Pal sends
  `explicitApproval: true` with every auto-approve call (a Pando that does not report it
  gets no auto-approve); dangerous `bash` and every mesnada
  spawn/swarm then reach Pal as `require_explicit_approval` requests (confirm phrase in
  agent turns, denied in chat turns). Limits recorded from `claude@pando`:
  1. "Chat denies every request" is not "chat executes nothing": one simple command from
     Pando's read-only list (`ls`, `echo`, `env` …) skips the prompt, and with Pando's full
     sandbox on, ordinary `bash` is auto-approved too. Chains, pipes, subshells and
     substitutions (`echo x; y`) ask since Pando v1.14.0 (commit 72b976be).
  2. The dangerous list is short (`rm -rf /`-style, `sudo`, `dd if=`, `mkfs`, `wipefs` …);
     `git push` is not on it. Extend it with `goal.dangerousPatterns` in Pando's config.
  3. Once approved, a sub-agent on a CLI engine is unrestricted.
- Input injection adds a Wayland protocol or portal dependency to `pal`; it stays out of
  `pal-overlay` / `pal-tracker` / `pal-character`.
