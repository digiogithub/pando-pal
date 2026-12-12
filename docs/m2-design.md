# M2/M3 design — voice loop, Pando conversation, fast memory

Status: working design (2026-12-11). Scope: `docs/proposal.md` §3.4–3.6. Settings window
(libcosmic) and first-run model download UI stay for later.

## Worker binaries (A2 alternative)

Building `pando-stt` needs static libc++ 21 (not installed; pending José). Alternative found:
pando-assistant release **v0.1.0** (2026-10-24, `digiogithub/pando-desktop-assistant`) ships
`/usr/bin/pando-stt` and `/usr/bin/pando-tts` in `pando-assistant_0.1.0_amd64.deb` (SHA-256
verified against `SHA256SUMS`). `voice-proto` has no changes between v0.1.0 and 282797c and
`PROTOCOL_VERSION` is 2 in both, so those binaries speak our protocol. For development they
are extracted (not installed) with `dpkg-deb -x`. On José's machine the `pando-assistant`
0.1.0 package is already installed (`/usr/bin/pando-stt`, `/usr/bin/pando-tts`), so `pal`
finds the workers on `PATH` without building them. Models already exist in
`~/.local/share/pando-assistant/models` (whistle, silero-vad-v5, piper es_ES/es_MX).

Worker lookup order in `pal`: config `voice.stt_worker` / `voice.tts_worker` paths →
`PANDO_PAL_STT_WORKER` / `PANDO_PAL_TTS_WORKER` env → next to the `pal` executable → `PATH`.
Models dir: config `voice.models_dir` → `~/.local/share/pando-pal/models` → (dev fallback)
`~/.local/share/pando-assistant/models` read-only.

## Crates

```
crates/pal-voice   voice supervisor: worker processes (voice-proto), capture → STT, TTS → playback
crates/pal-memory  SQLite fast memory, normaliser, intent matcher, built-in intents, learning
crates/pal-pando   Pando conversation: discovery, chat SSE stream, prompt builder, cancel
crates/pal         conversation controller wiring the three + character states
```

The three library crates do not depend on each other.

### `pal-voice`

```rust
pub struct VoiceConfig { stt_worker: PathBuf, tts_worker: PathBuf, models_dir: PathBuf,
                         voice: String /* e.g. "piper-es_ES-davefx-medium" */, language: String }
pub fn spawn(cfg) -> Result<(VoiceHandle, tokio::sync::mpsc::Receiver<VoiceEvent>)>;
impl VoiceHandle {
    async fn start_listening(&self);   // open mic, stream 16 kHz f32 to STT
    async fn stop_listening(&self);    // flush → Final transcript
    async fn speak(&self, text: String, utterance: u64);   // queued sentence
    async fn stop_speaking(&self);     // barge-in: flush queue + stop playback
}
pub enum VoiceEvent { Ready, WorkerDown { role, reason }, Partial(String), Final(String),
                      EndOfSpeech /* VAD silence ≥ `end_of_speech_ms` (1200) while listening */,
                      MicLevel(f32), SpeechLevel(f32), SpeakingStarted(u64), SpeakingFinished(u64),
                      Error(String) }
```

Supervisor restarts crashed workers (backoff), refuses protocol mismatch. A **fake worker**
binary (`pal-voice/src/bin/fake-worker.rs`, speaks voice-proto: echoes canned transcripts,
emits sine-wave PCM for TTS) drives the integration tests.

### `pal-pando`

```rust
pub struct PandoConfig { endpoint: Option<Url>, model: Option<String> }
pub struct Conversation;  // connect(cfg) -> Result<Self>; session id persisted in data dir
impl Conversation {
    async fn ask(&self, req: Ask) -> Result<tokio::sync::mpsc::Receiver<ReplyEvent>>;
    async fn cancel(&self);   async fn reset(&self);   // new session
}
pub struct Ask { text: String, context: Option<AppContext>, facts: Vec<String> }
pub struct AppContext { app_id: String, title: Option<String> }
pub enum ReplyEvent { Delta(String), Sentence(String) /* via speech segmenter */,
                      NeedsApproval(String), Question(String), Done, Error(String) }
pub fn build_prompt(&Ask) -> String;   // voice persona prefix + facts + context + text (Q6)
```

Title is included only if config `context.send_title` and app_id not in `exclude_apps` (Q5).

### `pal-memory`

```rust
pub struct Memory;   // open(path) / open_with(path, MemoryOptions) / open_in_memory(opts)
                     // rusqlite bundled; migrations via user_version; Send, not Sync (wrap in a Mutex)
pub struct MemoryOptions { lang: Lang /* numbers */, log_utterances: bool, retention_days: u32 /* 30 */,
                           thresholds: Thresholds { high: 0.85, low: 0.6 } /* clamped to floors 0.75/0.5 */ }
impl Memory {
    fn resolve(&self, utterance: &str) -> Resolution;           // ≤ 30 ms, local only, no I/O
    fn set_known_apps(&mut self, names);                        // optional: unknown LaunchApp → Unsure
    fn remember_fact(&mut self, text) -> Result<Fact>;          // "me llamo X" → kind Name (single)
    fn forget(&mut self, text) -> Result<ForgetOutcome>;        // Removed | Ambiguous (nothing removed) | NotFound
    fn add_alias(&mut self, from, to) -> Result<Fact>;
    fn add_shortcut(&mut self, phrase, ShortcutAction) -> Result<Shortcut>;  // refuses built-in phrases
    fn apply_learning(&mut self, &Intent) -> Result<bool>;      // RememberFact/ForgetFact/Alias/Shortcut
    fn relevant_facts(&self, utterance: &str, k: usize) -> Vec<String>;  // + relevant_fact_records_at, touch_fact
    fn log_utterance(&mut self, utterance, &Resolution) -> Result<()>;   // counts shortcut uses
    fn suggest_shortcuts(&self, min_count: u32) -> Result<Vec<ShortcutSuggestion>>;
    fn list_facts / list_shortcuts / add_fact / update_fact / delete_fact /
       set_shortcut_enabled / update_shortcut_action / delete_shortcut /
       export_json / import_json / clear(ClearScope);
}
pub enum Resolution { Intent { intent: Intent, confidence: f32 }, Unsure { best: Intent, confidence: f32 }, None }
pub enum Intent { Show, Hide, Sleep, SetColour(String), StopTalking, Repeat, Mute(bool), Time,
                  RememberFact(String), ForgetFact(String), Alias{from,to},
                  Shortcut{phrase, action: ShortcutAction}, LaunchApp(String), NewConversation,
                  CannedPrompt(String) }
pub enum ShortcutAction { CannedPrompt(String), LaunchApp(String), Builtin(Box<Intent>) }
pub fn find_desktop_entry(name) -> Option<DesktopEntry { id, name, exec, path }>;  // XDG dirs, parse only
```

`SetColour` carries the palette name (`alamo|coral|menta|cielo|lila|grafito`, with es/en
synonyms) or, for "ponte de color X" with an unknown X, the spoken words. Slot values
(facts, apps, alias targets) keep the user's original spelling. Fuzzy template matches
(STT typos in the command word) and question-shaped utterances never exceed `Unsure`.
`LaunchApp` only carries a name: `pal` resolves it with `find_desktop_entry` and launches
`gtk-launch <id>` as argv, never via a shell.

Spanish first, English second. No shell commands (Q8). `Unsure` may be refined by System One
(`decide`) in `pal`; fail-closed → send to Pando (see "System One fast path").

## System One fast path (in `pal`, `crates/pal/src/decision.rs`, 2026-12-11)

`Resolution::Unsure { best, confidence }` → controller emits `Effect::Decide { turn, req }`
(phase `Thinking`) → the Pando task runs `Decider::decide` in its own tokio task →
`Event::Decided { turn, result }` → run the confirmed intent locally, otherwise ask Pando with
the original text. Stale turns are ignored; a 3 s controller watchdog (`DECIDE_WATCHDOG`) also
falls back to Pando.

- Endpoint: `GET /api/v1/config/decision-model` through `pal-pando`
  (`Conversation::decision_model_config`, no reconnect wait), cached 60 s (failures 10 s).
  URL `{effectiveBaseURL}/v1/systemone`, model from Pando. Pando never returns the API key
  (`apiKeySet` + masked form only): a remote provider (`custom`/`typesafe`) with a key set
  works only if the key is also in `PANDO_DECISION_API_KEY` (or
  `PANDO_DECISION_MODEL_API_KEY`); otherwise status `unavailable: … key is only stored in
  Pando`. Pal override for that case: `[decision] base_url` (+ `model`) pointing at a local
  Ollama (≥ 0.35, e.g. `http://127.0.0.1:11434`, `tev1:0.8b`); with both set Pando is not
  consulted (works with Pando offline). Ollama `keep_alive` (30m) only for local endpoints;
  one warm-up call at daemon start.
- Wire format and validation: `decide::protocol` / `SystemOneClient` (pinned git dep), HTTP
  via a small `reqwest` transport (no redirects, no retries, 1 MiB response cap, key never
  logged). `state` = `{"utterance": …, "language": "es"}`.
- Questions: `intent` (choice, ordered): `show, hide, sleep, colour, stop, repeat, mute,
  unmute, time, new_conversation`, then the candidate's key when it carries a slot (`launch`,
  `remember`, `forget`, `alias`, `shortcut`, `canned_prompt`, described with its slot), then
  `pando` ("anything else"). When the candidate is a colour change, a second `colour`
  question over the six palettes + `other`.
- Slots never come from the model except the palette name: app names, fact text, aliases and
  shortcuts come from the matcher's candidate, so System One can only confirm those intents.
  Choosing a slot intent the candidate does not carry → `no_slot` → Pando.
- Policy (fail closed): `p` = minimum p(top) over the questions used (ADR 0009 of
  pando-assistant); invalid/missing probability = 0. Floors: 0.75 built-ins
  (`decide` `FLOORS.execute`), 0.85 app launch, **0.9 learning intents** (remember, forget,
  alias, shortcut: they write memory, so they need the matcher's exact pattern as candidate
  *and* a very confident model). Any error, `pando` choice, below floor, or the hard deadline
  (`[decision] timeout_ms`, default 600, clamped 100–2000, config lookup included) → Pando.
- Observability: `TurnReport.decision` (`outcome` = `accepted|below_floor|declined|no_slot|
  timeout|unavailable|error`, candidate, choice, p, ms, model, detail),
  `Latency.decision_ms`, `State.decision` (`ready (<model>)`, `off …`,
  `unavailable: <reason>`, plus `last: <outcome> <key> p=… <ms> ms`). `pal ask` prints a
  `decision` line; `pal status` a `decision` row.
- Real check (2026-12-11, local Pando v1.6.0): Pando's decision model is `custom` (remote
  gateway) with the key stored in Pando → `unavailable` by default. With the Ollama override
  (`tev1:0.8b`, warm-up 957 ms): "esconde te" → accepted hide p=0.92 in 93 ms (turn 99 ms);
  "muestra te" → accepted show p=0.88 in 78 ms; "que ora es" → declined (`pando` p=0.60) in
  79 ms → Pando. "ponte de colro menta" is `None` for the matcher (went to Pando without a
  decision) and "ponte de color mentta" is a confident `SetColour("mentta")` (spoken "No
  conozco el color mentta"), so the palette question never ran: see open issues in the
  matcher (non-palette colour should be `Unsure`).

## Conversation controller (in `pal`)

Click / `pal talk`: Idle → Listening (voice.start_listening, character Listening with mic
level) → Final transcript (on second click or EndOfSpeech) → memory.resolve → local intent
(execute, short spoken confirmation) or Pando ask (character Thinking until the first
sentence) → TTS per sentence (character Speaking with speech level) → Idle. Click while
Thinking/Speaking = barge-in: stop_speaking + cancel. Offline Pando → character Offline,
local intents still work.

## Wake phrase and follow-up (2026-12-13)

- **Wake phrase** (`wake_enabled`, `wake_phrases`; supersedes Q7). With it on the microphone
  stays open while idle or thinking. The energy VAD cuts utterances (300 ms gap, 500 ms
  pre-roll); the first 2.5 s at most go to `pando-stt` as a one-shot `Transcribe` with the
  phrases as keywords (about 40 ms), and `wake.rs` compares the start of the text: one
  wrong letter allowed in phrases of 6 letters or more, one extra word allowed before it.
  On a match the audio already captured opens a normal stream, so a request in the same
  breath is not lost, and the phrase is removed from its transcript. `VoiceEvent::Wake` tells
  the controller; alone, the phrase gives 6 s to speak.
- The worker's `HandsFree` mode is not used: its phrases are fixed ("oye pando" …).
- Not heard while Pal speaks, nor 300 ms after: there is no echo cancellation.
- **Follow-up** (`follow_up_secs`, 5). When an answer to a spoken turn finishes playing
  without interruption or error, the controller opens a new turn with
  `Effect::ListenFor`. Without speech the engine sends `NoSpeech` and Pal goes idle without
  reacting. Not after `pal ask`, nor when Pando waits for an approval or an answer (a new
  question would cancel that run). Short thanks and goodbyes close it locally.
- Checked with the real models and synthetic speech through `FakeAudio` (two Piper voices):
  5 of 6 phrases woke Pal and 4 other sentences did not. The miss was a bare "Hola Pips":
  the name is short, and Whistle reads it worse alone than followed by a request. Not yet
  measured with a real microphone and room.

## Implementation notes (2026-12-11, crate code is authoritative)

- `pal-voice`: workers start eagerly at `spawn` (models warm before the first click); models
  are passed by message (`LoadStt{model_path}`, `LoadTts{model_dir, voice}`); listening sends
  `StreamChunk` every 750 ms and `StreamStop` on stop; `EndOfSpeech` comes from our own energy
  VAD (workers only report speech start/end in hands-free mode); `WorkerDown{fatal}` for
  version mismatch / wrong role / model load errors (no restart). Measured with the v0.1.0
  workers: ready ≈ 400 ms, first TTS audio 64–71 ms after `speak()`, `Final` 4–30 ms after stop.
- `pal-pando`: `PandoConfig::new(session_file)`; `connect` never fails for an offline Pando and
  reports `PandoStatus::{Connecting, Online, Offline, Unauthorized, TooOld}`; extra
  `ReplyEvent::Offline`; every reply ends with exactly one of `Done`/`Error`/`Offline`; `cancel`
  drops the stream **and** calls `POST /sessions/{id}/cancel` (Pando keeps runs alive on
  disconnect), the next ask waits for the run to stop. Measured: first delta **6.2 s** on the
  local Pando — too slow for voice; asked claude@pando (agentd #3622) about a per-request fast
  path (no context enricher / auto-router).
- Voice profile (2026-12-12, José approved Q-L1 = A, Q-L2 = `copilot.claude-haiku-5.5`):
  every turn sends `"profile": "voice"` (config `pando_profile`, default `voice`; empty =
  off) **and** the configured `model`. Pando with the profile (claude@pando, `d21dfb878`,
  `docs/voice-profile.md` there) skips enricher, persona auto-select, auto-router, tool
  trimmer and memory search; Pando v1.10.0 and older ignore the field, so the explicit
  model is the fallback. `pando-client` has no `profile` parameter, so `pal-pando` builds
  the body itself and opens the SSE with `PandoClient::open_sse`. Measured 2026-12-12
  (first `content_delta`, medians, new session / same session): voice-profile build —
  auto 2.88 / 1.51 s, model only 2.58 / 0.94 s, profile 0.79 / 0.80 s, profile + model
  0.84 / 0.89 s; running Pando v1.6.0 (profile ignored) — auto 4.32 / 1.33 s, model 3.19 /
  1.20 s, profile + model 2.63 / 1.06 s. `pal ask --silent` against the voice build: first
  sentence 1.07–1.32 s (was 6.3 s). Pando v1.11.0 is the first release with the profile.
  Decision: keep sending the explicit model too. It fixes the model of Pal's own session
  (Pando's `voice.model` is then unused), which is harmless because that session is Pal's
  alone, and it keeps older Pando fast; to let Pando pick `voice.model`, remove `model`.
- Model picker (2026-12-12, José's request): IPC `pando_models` (`pal llm-models [words]`)
  returns Pando's `GET /api/v1/models`; the settings Pando page offers
  `pal_config::FAST_VOICE_MODELS` first and searches the rest. Pando's `fast` badge is ignored
  (nearly every model has it). `model` now applies live on `reload_config`. Measured with the
  voice profile, n = 3 + 3, medians new / same session: claude-haiku-5.5 1.13 / 1.01 s,
  gpt-6-luna 1.29 / 1.30 s, mai-code-2 2.37 / 2.02 s, deepseek-v4-flash-0731 2.11 / 2.11 s,
  gemini-4-hydrogen 2.40 / 2.67 s, qwen3.8-flash 3.72 / 2.86 s, gemini-4-neon 4.50 / 5.50 s.
- Pando folders (2026-12-12, José's request): `[pando_serve]` lists folders and names the active
  one; the daemon runs `pando serve --host 127.0.0.1 --port <free>` there. Facts checked with
  Pando v1.11.0: the configuration comes from the working directory; the process registers
  its pid, path and port in `/tmp/pando-instances`; first answer after about 4 s; SIGTERM ends
  it in well under a second when idle; it creates `.pando/` and `docs/` in the folder.
  Decisions: the old server stops before the new one starts (one at a time); the server is
  found through the registry, because Pando changes port when the requested one is taken; a
  question asked while it starts is held, one in flight during a switch is ended; a server that
  fails is retried after 2 s, doubling to 60 s; `PR_SET_PDEATHSIG` ends it when the daemon
  is killed; sessions are stored per folder (`pando-sessions/<name>-<hash>`), as each folder has
  its own database. No active folder = the previous behaviour (endpoint or discovery).
