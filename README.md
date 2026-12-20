# Pando Pal

A small animated desktop companion for [Pando](../../MCP/Pando/pando): a soft SVG "blob"
with eyes (optionally a mouth) that lives on top of your desktop, perches on the top edge
of windows or of the screen, and talks with you by voice. Click it (or a hotkey) to talk;
it transcribes locally, answers fast from a small local memory when it can, and otherwise
forwards the request to a running Pando instance using Pando's own LLM configuration.

> **Status:** 2026-12-11 — proposal accepted (`docs/proposal.md`, `docs/adr/0001-stack.md`).
> Stack: Rust (layer-shell overlay with smithay-client-toolkit + tiny-skia, voice workers
> and Pando client reused from pando-assistant). Milestones M0–M3 (daemon, character on
> screen, voice loop, Pando, fast memory, settings) implemented; M4 (packaging: `.deb` +
> AppImage) done. Changes: `CHANGELOG.md`.

## Goals

- Cross-platform desktop (Linux first, **Wayland** required; macOS/Windows later).
- Fluid, low-latency voice loop: fast local STT and TTS.
- Uses the LLM/model configuration of Pando (no separate LLM setup).
- Tray icon to show/hide the companion; simple settings window (colour, voice, hotkey, Pando endpoint).
- Small fast memory of user habits and phrases, resolved before reaching the LLM.

## Install

Linux x86_64 on Wayland (COSMIC recommended). Download the `.deb` or the
AppImage from [Releases](https://github.com/digiogithub/pando-pal/releases) and check it with
`sha256sum -c --ignore-missing SHA256SUMS`. If there is no release yet, build the packages with
`scripts/package.sh` (see "Building packages").

**.deb (Debian/Ubuntu/Pop!_OS):**

```sh
sudo apt install ./pando-pal_0.3.0_amd64.deb   # also pulls the recommended pando-assistant if apt can find it
```

It installs `pal` and `pal-settings` in `/usr/bin`, menu entries "Pando Pal" (starts the
companion) and "Pando Pal Settings", icons, a per-user autostart template and an optional
systemd user unit. Voice needs **pando-assistant (>= 0.1.0)**, which provides the
`pando-stt` / `pando-tts` workers and downloads the voice models; Pal does not bundle them
(licences, see `docs/adr/0002-packaging.md`). Without it Pal works by text (`pal ask`) and the
character, with voice off.

**AppImage:**

```sh
chmod +x pando-pal_0.3.0_x86_64.AppImage
./pando-pal_0.3.0_x86_64.AppImage                 # starts the companion (pal daemon)
./pando-pal_0.3.0_x86_64.AppImage status          # any other pal command works the same way
./pando-pal_0.3.0_x86_64.AppImage autostart enable
```

It needs FUSE 2 (`libfuse2`); without it run it with `APPIMAGE_EXTRACT_AND_RUN=1`. Voice
workers still come from an installed pando-assistant.

**Flatpak is not supported:** COSMIC hides the window-tracking and layer-shell protocols from
sandboxed apps, so Pal could neither float over the desktop nor perch on windows.

### First run

1. Start it: the "Pando Pal" menu entry, or `pal daemon &` (one per session). The config is
   created at `~/.config/pando-pal/config.toml`.
2. `pal doctor` checks everything: workers, models, Pando, audio, autostart.
3. Start at login (per user): `pal autostart enable` (writes
   `~/.config/autostart/pando-pal.desktop`; `pal autostart disable` removes it). Alternative
   with systemd: `systemctl --user enable --now pando-pal.service` (use one or the other).
4. Talk hotkey: COSMIC Settings > Keyboard > Custom shortcuts > add a shortcut whose command
   is `pal talk` (e.g. Super+Space). Clicking the character works too.
5. Settings: "Pando Pal Settings" in the menu, `pal settings`, or the tray's "Settings…".

### Troubleshooting

- **No tray icon:** COSMIC shows tray icons through the "Status area" panel applet; add it in
  COSMIC Settings > Desktop > Panel > Configure panel applets. Pal keeps retrying until a tray host appears.
- **No voice** (`pal status` says `voice off: pando-stt not found … install pando-assistant`):
  install pando-assistant (>= 0.1.0), or point `[voice] stt_worker` / `tts_worker` in the
  config at the binaries; then restart `pal daemon`. If it says a model is missing, open
  pando-assistant once to download its models (Pal reuses
  `~/.local/share/pando-assistant/models`), or set `[voice] models_dir`.
- **Pando not found:** choose a folder in settings > Pando so Pal runs Pando itself, start Pando
  yourself, or set `pando_endpoint`. When Pal's own Pando fails, `pal status` says why and its
  output is in `~/.local/share/pando-pal/pando-serve.log`.
- **The character does not follow windows:** window tracking needs COSMIC; elsewhere Pal
  stays on the screen edge.
- **Verbose logs:** `PAL_LOG=debug pal daemon`.

## Usage

Pre-release (M2): the character lives on screen (overlay, perching on COSMIC windows,
drag & drop, tray) and talks: click it (or `pal talk`) to speak, click again or pause to
stop; local commands ("qué hora es", "recuerda que …", "abre Firefox", "escóndete") are
answered without Pando, everything else is asked to Pando and spoken sentence by sentence.
Manual test plan: `docs/m1-checklist.md` (M1 + "Voice (M2)").

Voice needs the `pando-stt` / `pando-tts` worker binaries from pando-assistant (found via
`[voice]` in the config, `$PANDO_PAL_STT_WORKER` / `$PANDO_PAL_TTS_WORKER`, next to `pal`,
or `PATH`) and the models in `~/.local/share/pando-pal/models` (if missing,
`~/.local/share/pando-assistant/models` is used read-only). `pal doctor` shows what it found.

From source:

```sh
# Debian/Ubuntu/Pop!_OS build dependencies
sudo apt install pkg-config libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libclang-dev
cargo build --release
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
again. The tray icon (COSMIC status area applet) has Show/Hide, Talk, Colour, Pando folder and Quit; its
tooltip says when Pando waits for your approval. Window tracking needs COSMIC; elsewhere
Pal stays on the screen edge.

To change the model that answers, open `pal settings` > Pando and pick a fast model or search
any other model of your Pando (`pal llm-models [words]` lists them too). It applies from the
next question.

### Talking without clicking

Turn on "Start with a phrase" in Settings > Voice and say "Hola Pips" or "Hola Pando". The
request can follow in the same sentence ("Hola Pips, ¿qué hora es?") or after a pause of up to
6 s. While this is on the microphone stays open: `pando-stt` checks the start of everything
it hears on this computer, and nothing is stored or sent unless it starts with a phrase. Pal
does not hear the phrase while it speaks (click or use the hotkey to interrupt it).

After a spoken answer to a spoken question, Pal listens 5 more seconds for a reply. Silence,
a click or "gracias" ends the conversation.

### Pando folders

Pando takes its configuration from the folder it runs in (`.pando.toml` there, on top of your
global one). Pal can run it for you: in `pal settings` > Pando, add one or more folders (type
the path or use Browse…), choose one and save. Pal starts `pando serve` in it, on a free local
port. Choosing another folder stops that server and starts a new one there, without restarting
Pal; it takes a few seconds, and a question asked meanwhile waits for it. Each folder keeps its
own conversation.

Once the folders are listed, switch from the tray ("Pando folder") or the command line:
`pal folder` (list), `pal folder use <name>`, `pal folder off`.

With no folder chosen (the default) Pal starts nothing and uses a Pando that is already
running. Pal only ever stops the server it started, also when Pal quits or crashes. Pando
creates `.pando/` and `docs/` in the folders it runs in.

Configuration lives in `~/.config/pando-pal/config.toml` (created with defaults on first
run): colour (`alamo`, `coral`, `menta`, `cielo`, `lila`, `grafito`), `shape` (`classic`,
`cell`, `wisp`, `bot`, `waves`, `constellation`, `lumen`), `size` (20 to 100, percent), Pando endpoint
override (`pando_endpoint`, not used while a folder is active), `[pando_serve]` (`active` =
path of the folder in use, `command` = `pando` binary when it is not on `PATH`, and one
`[[pando_serve.folders]]` with `name` and `path` per folder), `model` and `pando_profile` (`voice` by default: Pando skips its
slow pre-processing for Pal's turns; empty string = off), `[voice]` (`stt_worker`, `tts_worker`,
`models_dir`, `voice`, `language`, `end_of_speech_ms`,
`wake_enabled`, `wake_phrases`, `follow_up_secs`), `assistant_name`, `[memory]` (`enabled`,
`log_utterances`), `[decision]` (`enabled`, `timeout_ms`, optional `base_url`/`model`: the
System One fast path that classifies ambiguous commands with Pando's decision model, or a
local Ollama when Pando's model key is not available to Pal), `[context]` (`send_title`,
`exclude_apps`: what is sent to Pando about the focused window) and `[agent]` (`enabled`,
off by default; `click`; `confirm_phrase`: agent mode, see below). Fast memory lives in `~/.local/share/pando-pal/memory.db`. Bind the
talk hotkey in COSMIC Settings > Keyboard > Custom shortcuts to `pal talk`.

Agent mode (`docs/adr/0003-agent-mode.md`): with `[agent] enabled = true`, a click on the
character or `pal ask --agent "<text>"` is an agent turn. Pando's tools (shell, web, sub-agents,
desktop control when Pando enables it) run without asking for each call; Pando is told to ask
for «confirmo» before destructive or outward-facing actions, and actions Pando never
auto-approves are read out and allowed only when you say the confirm phrase. Every agent
turn, tool call and approval is logged to `~/.local/state/pando-pal/actions.log`. Turns
started by the wake phrase are chat turns: they refuse every permission request. Note: until
Pando can keep its dangerous-command check under auto-approve over its API, dangerous
commands are auto-approved in agent turns too.

Presentation mode: `pal presentation on` (`off` to stop). While it is on, Pal listens for a
few commands said on their own ("siguiente", "anterior", "página siguiente", "página
anterior", "empieza la presentación", "pantalla completa", "sal de la presentación",
"pantalla en negro") and sends the matching key to the focused window when its app is in
`[presentation] apps`; answers are not spoken. Keys use COSMIC's virtual keyboard
(`zwp_virtual_keyboard_v1`), so nothing extra is needed. Each key is logged in
`actions.log`.

Settings window: `pal settings` (or the tray's "Settings…") starts `pal-settings`, a
libcosmic window in its own process (the `pal-settings` binary must sit next to `pal` or be
on `PATH`). Pages: Appearance (shape, colour and size with a live preview), Voice (workers found, voice,
language, assistant name, wake phrase, end-of-speech pause, follow-up), Pando (folder, endpoint, model, connection status), Context (window
title toggle, excluded apps), Agent (agent mode, click, confirm phrase), Presentation
(on/off switch, apps that receive keys), Memory (facts, aliases, shortcuts; delete facts; export JSON;
pause learning), Hotkey (how to bind `pal talk`) and About. Save writes `config.toml` and
asks the daemon to reload it: shape, colour, size, how Pal listens, context, pause learning and everything about
Pando apply at once; voice, language and memory on/off apply after restarting `pal daemon` (the window says so).

## Building packages

```sh
scripts/package.sh                    # release build + .deb + AppImage into target/packages/
scripts/package.sh --no-build --formats deb
```

Needs `~/.cargo/bin/cargo-packager` (0.11), `dpkg-deb`, `python3`, `strip`/`nm`. cargo-packager
downloads `linuxdeploy` into `~/.cache/.cargo-packager` the first time it builds an AppImage.
The script refuses to package if a voice engine got linked into `pal` or if a dependency's
licence is not on the allow-list, and writes the third-party notices shipped in
`/usr/share/doc/pando-pal/`. Icons: `cargo run -p pal-character --example export_icon --
assets/icons`. Details: `docs/adr/0002-packaging.md`.

## Licence

MIT (`LICENSE`). Third-party crates: `/usr/share/doc/pando-pal/THIRD-PARTY.md` in the
packages (generated by `scripts/third_party.py`).
