# M1 manual checklist: Pal on screen

For José, on the COSMIC desktop with a monitor. Visual checks cannot run headless; the
automated tests cover the director logic with fake time (`crates/pal/src/director.rs`),
perch rules (`pal-tracker`), overlay geometry (`pal-overlay`) and the character
(`pal-character`). Written 2026-12-11.

## Setup

```sh
~/.cargo/bin/cargo build --release -p pal
# Logs to stderr; PAL_LOG takes tracing filters (info by default).
PAL_LOG=debug target/release/pal daemon
# Quieter, only Pal's own modules at debug:
PAL_LOG=info,pal=debug,pal_overlay=debug,pal_tracker=debug target/release/pal daemon
```

Isolated run (does not touch the real socket or `~/.config/pando-pal`):

```sh
export PANDO_PAL_SOCKET=/tmp/pal-test/pal.sock XDG_CONFIG_HOME=/tmp/pal-test/cfg XDG_DATA_HOME=/tmp/pal-test/data
target/release/pal daemon   # the CLI commands below need the same PANDO_PAL_SOCKET
```

`pal status` shows overlay / tracker / tray availability, motion mode, character state and
the outputs at every step; use it when something looks wrong.

### Talk hotkey (COSMIC custom shortcut)

COSMIC Settings → Keyboard → Keyboard shortcuts → Custom shortcuts → Add shortcut:
name `Pal talk`, command `pal talk` (absolute path if `pal` is not on `PATH`, e.g.
`/home/<you>/.cargo/bin/pal talk` or the `target/release/pal` path), then press the key
combination. In M1 `talk` only toggles the listening pose (voice arrives in M2).

## Checks

Mark each with OK / FAIL + note.

| # | Action | Expected |
|---|---|---|
| 1 | Start `pal daemon` | Character appears at the bottom-right of the first output (feet ≈ 160 px from the right edge, on the bottom edge). `pal status`: overlay `ok`, tracker `running (N windows)`, motion `resting on <output>`. |
| 2 | Watch for 30 s | Idle animation: breathing, blinks every 2–6 s, glances, an occasional hop. No flicker, no black box around the body. |
| 3 | Click the body | Toggles listening (grows, big eyes, aura rings) / back to idle. Log: `character clicked mode=listening`. |
| 4 | Click just outside the body (inside the 192 px square) | Click goes through to the window/desktop below (click-through). |
| 5 | Drag the character | It follows the pointer exactly, stretches along the motion, wide eyes. |
| 6 | Drop with the feet near (±24 px) a window's top edge | Perches on the title bar at that x; flattened bottom; looks towards the window. `pal status`: `perched on <app_id>`. |
| 7 | Move that window | The character follows with a slight spring lag and sways. |
| 8 | Resize the window from the left/right edge | During the interactive resize it may stay put; on release it slides to the new anchor. |
| 9 | Minimise the window | Character hides. Restore → reappears on the title bar. |
| 10 | Switch workspace | Character hides; switching back shows it again on the window. |
| 11 | Put another app fullscreen on the same output | Character hides; leaving fullscreen shows it again. |
| 12 | Focus another window that covers the perch point | Character hides (occluded); focus the perched window again → reappears. |
| 13 | Close the perched window | Surprised jump (~0.6 s), then falls to the bottom edge with a landing squash, then idle. |
| 14 | Drop on the desktop (far from any top edge) | Falls with gravity to the bottom edge of that output, squash on landing. |
| 15 | Multi-monitor: drag towards the other monitor and drop past the edge | While dragging, the character stays clamped to the current output (moving the surface to another output would end the pointer grab). On drop it reappears on the other output at the drop point and falls/perches there. |
| 16 | Scale 125 % and 150 % (Settings → Displays) | Character is crisp (no blur), same logical size, hit area matches the body. After a scale/resolution change it stays on the bottom edge. |
| 17 | Tray (needs the COSMIC status area applet in the panel) | Icon shows the character in the current colour. Menu: Hide/Show toggles, Talk toggles listening, Colour submenu (6 radio items) changes colour live and persists, Quit stops the daemon cleanly. Left click on the icon toggles visibility. Without the applet: daemon keeps running, `pal status` shows `tray waiting: ...`; adding the applet later registers the tray within ≤ 60 s. |
| 18 | `pal state thinking` | Thinking pose (tilt, eyes up, orbiting dots) regardless of motion; `pal status` says `(forced)`. `pal state auto` returns control. Try every state: idle, perched, dragging, falling, listening, thinking, speaking, sleeping, offline, surprised. |
| 19 | `pal colour menta` | Colour changes live; `config.toml` now has `colour = "menta"`; restart keeps it. `pal colour pink` → refused, exit code 5. |
| 20 | `pal hide` / `pal show` / `pal toggle` | Surface disappears / reappears at the same place. |
| 21 | CPU while idle and visible | `top -p $(pgrep -f 'pal daemon')`: < ~3 % (idle animation renders at 30 fps). Hidden (`pal hide`): ~0 %. |
| 22 | Stop with Ctrl-C, `kill <pid>` (SIGTERM) and tray Quit | Character disappears, log ends with `pal daemon stopped`, socket file removed, exit code 0. |

## Known limits (M1)

- `pal-overlay` lets the 192 px canvas overflow the output vertically (negative top margin,
  feet clamped to `[24, height]`), so the Pal can sit on maximised windows' title bars and
  rest 8 px above the bottom edge. Negative layer-shell margins are not verified on
  cosmic-comp yet: in checks 2 and 6 (with a maximised window) confirm the feet touch the
  bottom edge / title bar. If cosmic-comp clamps or rejects them, report it (fallback: anchor
  the surface BOTTOM instead of TOP near the edges).
- Dragging across monitors moves the character only on drop (see check 15).
- Voice arrived in M2: see the next section.

## Voice (M2)

Added 2026-12-11. Needs the voice workers and models (`pal doctor` lists `pando-stt`,
`pando-tts` and the models dir) and a running Pando for checks 6–9. `pal status` shows
`voice ready`, `pando online (vX)` and `memory ok (...)`. Speak Spanish.

| # | Action | Expected |
|---|---|---|
| 1 | COSMIC Settings > Keyboard > Custom shortcuts: add e.g. Super+Space running `pal talk` (full path to the binary if it is not on `PATH`) | The shortcut behaves exactly like clicking the character (checks 2–3, 7). |
| 2 | Click the character and say "qué hora es"; wait | Listening pose with rings pulsing with your voice. ~0.6 s after you stop talking it stops listening by itself, briefly thinks, then says the time ("Son las …") with the speaking squash. Pando is not involved (`PAL_LOG=info` shows no `asking pando`). |
| 3 | Click, say something, click again before the pause | Listening stops on the second click; same flow as 2. |
| 4 | Click and say nothing; click again | Short surprised look ("didn't hear"), back to idle; nothing is spoken. |
| 5 | Local intents: "escóndete" (hides; `pal show` brings it back), "ponte de color menta", "duérmete" (sleeping pose until the next click), "abre Firefox" ("Abriendo Firefox" and Firefox starts), "recuerda que mi proyecto principal es Pando" ("Vale, lo recordaré"; `pal memory list` shows it), "olvida lo del proyecto", "silénciate" (no more speech; tray tooltip says muted) then "vuelve a hablar" | Each runs locally with a short spoken confirmation where it applies. |
| 6 | Ask Pando: "¿qué es una tortuga laúd? en una frase" | Thinking pose (orbiting dots) until the first sentence, then it speaks sentence by sentence while the rest streams. `pal status` → `latency` shows final→first sentence and first sentence→audio. |
| 7 | Barge-in: ask something long ("cuéntame la historia de Roma") and click (or the shortcut) while it is thinking, then again while it is speaking | Speech stops at once, Pando's run is cancelled, and it listens again for a new question. |
| 8 | Perch on a window (e.g. a terminal titled with the project), ask "¿en qué app estoy?" | Pando's answer refers to that app (context = perched window, else the focused one). With `[context] send_title = false` the title is not sent; an app id in `exclude_apps` sends no context at all. |
| 9 | Ask something that needs a tool approval in Pando | "Pando necesita tu aprobación; ábrelo para responder"; the tray tooltip says the same. |
| 10 | Offline Pando: stop Pando (or set `pando_endpoint = "https://localhost:1"` and run `pal reload-config`) | Character turns grey/droopy (`offline`). A question → "Pando no está disponible ahora mismo." Local intents ("qué hora es") still work. Starting Pando again → back to normal within ~30 s. |
| 11 | "olvida esta conversación" | "Vale, empezamos una conversación nueva."; the next question starts a new Pando session. |
| 12 | Drag the character while it speaks | Dragging/falling poses win while moving; the speaking pose returns once it lands or perches. |
| 13 | Without workers (`PANDO_PAL_STT_WORKER=/nonexistent` and no `pando-stt` on `PATH`) | Daemon runs; `pal status` → `voice off: …`; a click gives the short surprised reaction; `pal ask --silent "qué hora es"` still answers. |
| 14 | Quit (tray, Ctrl-C or `kill`) while speaking | Speech stops, no `pando-stt`/`pando-tts` processes are left (`pgrep -a pando-`). |

Character merge rule (implemented in `Director::char_state`): `pal state` (forced) wins;
then motion poses that move the body (dragging, falling, surprised jump); otherwise the
conversation activity (listening / thinking / speaking / offline / sleeping) replaces the
resting or perched pose.

### Listening without clicking (2026-12-13)

Turn on "Start with a phrase" in Settings > Voice first.

| # | Action | Expected |
|---|---|---|
| W1 | Say "Hola Pips", wait for Pal to listen, ask something | It listens, then answers |
| W2 | Say "Hola Pando, ¿qué hora es?" in one breath | Answers the time |
| W3 | Talk normally near the microphone for some minutes | Pal does not react |
| W4 | Pause about 1 s in the middle of a question | It waits; the question is not cut |
| W5 | After an answer, reply within 5 s without clicking | It answers the reply |
| W6 | After an answer, say nothing | It goes idle after 5 s, without a reaction |
| W7 | After an answer, say "gracias" | It goes idle |
| W8 | Let Pal say "Hola Pips" through the speakers | It does not wake itself |

### Known limits (M2)

- `Unsure` matches from the fast memory go to Pando (System One refinement is pending).
- After a Pando approval/question notice the turn ends; the user answers in Pando, and the
  rest of that reply is not spoken. A new question cancels a run still waiting there.
- No voice barge-in (click/shortcut only): the wake phrase is not heard while Pal speaks.
- Pando's first sentence takes ~6 s on the local instance (asked to claude@pando, agentd #3622).

## Settings window

Added 2026-12-11. Run `pal daemon`, then `pal settings` (or tray → "Settings…"). Not yet
seen on a real monitor: in the agent environment there was no output, so only start-up and
IPC were verified.

| # | Action | Expected |
|---|---|---|
| 1 | `pal settings`; then tray → "Settings…" | A "Pando Pal Settings" window with a nav bar (Appearance, Voice, Pando, Context, Memory, Hotkey, About). The terminal returns at once (detached). Closing the window leaves no `pal-settings` process. |
| 2 | Appearance: pick each colour | The preview character changes colour at once. Save → the on-screen character changes colour without a restart; footer says `applied: colour`. Revert/Save are disabled when nothing changed. |
| 3 | Voice page | `pando-stt` / `pando-tts` show "found at … (config/environment/next to pal/PATH)" or why not; models dir shown; voices = `piper-*` / `kokoro*` dirs. Change voice, language or the pause slider and Save → footer says a daemon restart is needed for voice; after restarting `pal daemon` the new voice/pause is used. |
| 4 | Pando page | Status shows `online (vX)` (refreshes every 5 s). An endpoint without `http(s)://` is refused on Save. Empty endpoint = discovery, empty model = "Pando decides". Changing the endpoint and saving applies live (`applied: pando`). "Fast model for voice" lists Haiku, GPT-6 Luna and MAI Code 2 (those Pando has); the search finds any other Pando model; picking one and saving applies from the next question, without a restart. |
| 5 | Context page: turn off "Send the focused window title", add `org.mozilla.firefox` to excluded apps, Save | Applies live (no restart): asking "¿en qué app estoy?" from Firefox sends no context. Remove it again → context returns. |
| 6 | Memory page after "recuerda que mi proyecto principal es Pando" | The fact is listed; Delete removes it (`pal memory list` agrees). Export JSON writes `~/pando-pal-memory.json` (or the path typed). Shortcuts are listed read-only. |
| 7 | Memory: turn off "Learn from what I say", Save | Footer says `learning paused`; applies live. |
| 8 | Hotkey: "Copy command" | `pal talk` is on the clipboard (paste it in COSMIC's custom shortcut dialog). |
| 9 | With the daemon stopped, change something and Save | `config.toml` is written; footer says the daemon was not notified and the change applies at the next start. Memory page says memory is unavailable. |
| 10 | About | Version, licence, config path, daemon pid/uptime and voice/memory/overlay/tray status. |
| 11 | Pando page: Browse… and pick a folder; add another by path; choose the first and Save | The chooser opens and the folder appears in both lists. Status goes `connecting` → `online (vX)` in a few seconds; `pal status` shows `folder`. |
| 12 | Choose the other folder and Save; then switch back from the tray ("Pando folder") | One `pando serve` of Pal at a time (`pgrep -af "pando serve"`), in the new folder; each folder remembers its own conversation. |
| 13 | Remove the active folder (or choose None) and Save; quit Pal with a folder active | Pal's server ends; any other Pando keeps running. |

### Known limits (settings)

- No file chooser for the export (a path field, default `~/pando-pal-memory.json`); no
  import yet.
- Shortcuts cannot be deleted from the window yet (IPC `forget` only removes facts).
- Saving keeps comments and formatting of `config.toml` (M4, `toml_edit`); values that change
  are rewritten in place.

## Install from package (M4)

Build with `scripts/package.sh`. Steps 1–3 need no installation; 4–9 on a test machine or
user session where installing is acceptable (`sudo apt install ./…deb`, done by José).

| # | Action | Expected |
|---|---|---|
| 1 | `dpkg-deb -I target/packages/pando-pal_0.1.0_amd64.deb` | `Package: pando-pal`, `Depends` on libc6, libgcc-s1, libasound2(t64), libpipewire-0.3-0(t64), libxkbcommon0, libwayland-client0; `Recommends: pando-assistant (>= 0.1.0)`. |
| 2 | `dpkg-deb -c …deb` | `/usr/bin/{pal,pal-settings}`, `/usr/share/applications/{pando-pal,pando-pal-settings}.desktop`, hicolor `pando-pal` icons (32–512 + scalable), `/usr/share/pando-pal/autostart/pando-pal.desktop`, `/usr/lib/systemd/user/pando-pal.service`, `/usr/share/doc/pando-pal/{copyright,THIRD-PARTY.md,THIRD-PARTY-LICENSES.txt}`. No `pando-stt`/`pando-tts`, no models. |
| 3 | `dpkg-deb -x` into a scratch dir; run `usr/bin/pal --version` and `pal doctor` with `XDG_CONFIG_HOME`/`XDG_DATA_HOME`/`XDG_RUNTIME_DIR`/`PANDO_PAL_SOCKET` in the scratch dir; repeat with `PATH=/nonexistent` | Version `0.1.0 (<git rev>)`. Doctor lists workers found on `PATH`; with no `PATH`: `pando-stt … not found …: install pando-assistant (>= 0.1.0)`. |
| 4 | Install the `.deb` with pando-assistant installed | Menu has "Pando Pal" and "Pando Pal Settings" with the character icon. "Pando Pal" starts the daemon (character appears); "Pando Pal Settings" opens the window. |
| 5 | Install without pando-assistant (`apt install --no-install-recommends`) | `pal daemon` runs; `pal status` shows `voice off: … install pando-assistant (>= 0.1.0)`; settings Voice page says the same; `pal ask --silent "qué hora es"` answers. |
| 6 | `pal autostart enable`, log out and in | `~/.config/autostart/pando-pal.desktop` exists with `Exec=/usr/bin/pal daemon`; Pal starts at login. `pal autostart disable` removes it; next login Pal does not start. Nothing in `/etc/xdg/autostart`. |
| 7 | Alternative: `systemctl --user enable --now pando-pal.service` (autostart disabled) | Daemon running under systemd (`systemctl --user status pando-pal`); `pal status` works. Disable it again afterwards. |
| 8 | AppImage: `./pando-pal_0.1.0_x86_64.AppImage` then `./…AppImage status` and `./…AppImage autostart enable` | First starts the daemon; `status` prints the daemon state (not "unexpected argument"); the autostart entry's `Exec` is the AppImage path followed by `daemon`. |
| 9 | Settings → Save after hand-adding a `# comment` to `config.toml` | The comment is still there; changed values are updated in place. |

### Known limits (packaging)

- x86_64 only; no signing, no release workflow, no apt repository yet.
- No first-run model download in Pal: models come from pando-assistant's directory.
- The AppImage bundles only `libxkbcommon`; it relies on the host for audio, Wayland and the
  voice workers, and needs FUSE 2 (or `APPIMAGE_EXTRACT_AND_RUN=1`).
- `pal-settings` cannot be launched from the AppImage menu entry (one entry per AppImage);
  use `…AppImage settings` or the tray.
