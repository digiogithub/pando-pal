# Spike S3 — reuse pando-assistant crates from outside their workspace

- Date: 2026-12-11
- Milestone: M0 (proposal §5, §6; ADR 0001)
- Result: **pass**. All six library crates compile, link and run from the `pal` workspace.


> Update 2026-12-12: the repository is public; the dependency now uses its HTTPS URL and
> `.cargo/config.toml` was removed. The SSH notes below are historical.

## Setup

- pando-assistant rev `282797ca40c4bc826d48936c0fdbf1cfe1a542f9` (same as `main` HEAD of the
  local clone on 2026-12-11), declared once in the root `Cargo.toml` `[workspace.dependencies]`.
- Resolution: **SSH git dependency** (no file fallback needed):
  `git = "ssh://git@github.com-josedigio/digiogithub/pando-desktop-assistant.git"`.
  `github.com-josedigio` is an SSH host alias from `~/.ssh/config`, which libgit2 does not read,
  so `.cargo/config.toml` sets `[net] git-fetch-with-cli = true`. CI will need the same alias
  (or a deploy key + URL rewrite) to fetch the private repo.
- Workspace inheritance (`version.workspace = true`, `reqwest.workspace = true` …) inside the
  git crates resolves against pando-assistant's own root manifest; nothing to mirror here.
- Toolchain: `rust-toolchain.toml` copied from pando-assistant (`1.98.1`); `rust-version = "1.90"`.

| Crate | Features used | Notes |
|---|---|---|
| `voice-proto` | default | postcard + serde only |
| `speech` | default | no dependencies |
| `models` | `default-features = false` (no `http`) | manifest + store only; enable `http` when `pal models` downloads (pulls reqwest `blocking`, reqwest is already in the tree via pando-client) |
| `pando-client` | `default-features = false` (no `keyring-store`) | no Secret Service / D-Bus dependency; `keyring` is absent from `cargo tree` |
| `decide` | default | serde_json only |
| `audio` | default (`pulseaudio` + `pipewire`) | see "System libraries" |

`pal doctor` exercises them: Pando discovery (registry `/tmp/pando-instances` + local CA via
`pando_client::auth::load_local_ca`; found `https://localhost:42555`, Pando v1.6.0), the
embedded models manifest with install state in Pal's own models dir, `speech::normalize`
(`"**Hola**, son las 10:30 y tengo 3 tareas."` -> `"Hola, son las diez treinta y tengo tres
tareas."`), `voice_proto::PROTOCOL_VERSION` (2), `decide::policy::FLOORS`, and cpal hosts /
default devices (`PipeWire, PulseAudio, Alsa`). Run time ~60 ms.

## Measurements (24 cores, Pop!_OS, `RUSTC_WRAPPER=` i.e. no sccache, clang + wild linker from the global cargo config)

| | Value |
|---|---|
| Cold `cargo build` (dev) | 25.0 s, peak RSS 0.87 GB |
| Cold `cargo build --release` (thin LTO) | 24.4 s |
| Release `pal` binary | 11.3 MB (debuginfo stripped); 11.2 MB without the PipeWire host |
| Dev `pal` binary | 19.1 MB |
| `target/` after dev + release | ~1.3 GB (598 MB debug, 641 MB release) |
| Packages in the normal dependency graph | 444 lines of `cargo tree -e normal` (~325 locked packages) |
| `espeak_` / `needle_` symbols in `pal` | 0 / 0 |

## System libraries

Build (Debian/Ubuntu names): `pkg-config`, `libasound2-dev` (cpal ALSA host, always on Linux),
`libpipewire-0.3-dev`, `libspa-0.2-dev` and `libclang-dev` (bindgen for `libspa-sys`; PipeWire
host only). Runtime (`ldd target/release/pal`): `libpipewire-0.3.so.0`, `libasound.so.2`,
`libgcc_s`, `libm`, `libc`. All present on this machine (PipeWire 1.6.8, ALSA 1.2.11,
libclang 18).

Fallback verified: `audio = { …, default-features = false, features = ["pulseaudio"] }` builds
(21 s release) with no bindgen/libclang and no `libpipewire` link; only `libasound2-dev` remains.
Kept the default (PipeWire preferred at runtime, same as pando-assistant); switch if a build
host lacks the PipeWire dev packages.

## Problems and notes

1. `audio::available_hosts` is not re-exported at the crate root; use
   `audio::device::available_hosts`. `decide::FLOORS` likewise lives at `decide::policy::FLOORS`.
2. Pando's `serve` mode is https with a local CA; `Discovery::default()` alone reports
   "not found". Pal must set `root_certificate_pem` from `pando_client::auth::default_ca_path()`
   like pando-assistant's `connection.rs` does.
3. Cargo does not use the git dependency's `Cargo.lock`: transitive versions are resolved
   fresh in Pal's lock (e.g. tokio 1.54.1 vs 1.53.2, rustls 0.23.49 vs 0.23.45 in
   pando-assistant). Exact `=` pins inside their crates (cpal, rubato, sonora, sherpa-onnx)
   still apply. Acceptable; revisit if a behavioural difference shows up.
4. `ModelStore::open()` uses pando-assistant's directory (`~/.local/share/pando-assistant/models`,
   env `PANDO_ASSISTANT_MODELS_DIR`). Pal currently uses `ModelStore::at(~/.local/share/pando-pal/models)`.
   Open point: share pando-assistant's directory to avoid downloading ~1 GB twice when both are
   installed, or keep Pal's own.
5. The models manifest is embedded at the pinned rev; Pal inherits pando-assistant's model
   list (Whistle, Silero VAD, Piper es_ES/es_MX, Kokoro, Parakeet). A Pal-specific manifest
   can be passed with `Manifest::parse` if needed.

## Workers (`pando-stt`, `pando-tts`) — not built in this spike

They are never Cargo dependencies of `pal` (ADR 0001 here, ADR 0007 in pando-assistant). Plan:

- Build them from the **same pinned rev** as sidecar binaries, e.g. a Pal `xtask workers`
  that runs `cargo install --git <url> --rev <rev> pando-stt pando-tts --root target/workers`
  (or a checkout + `cargo build --release -p pando-stt -p pando-tts`), so the rev bump stays a
  one-line change.
- `pando-stt` (permissive): links the closed `libneedle.a` through `needle-sys`. Needs
  `scripts/fetch-needle.sh` (pinned Hugging Face commit + SHA-256, into `vendor/needle/<platform>`;
  `NEEDLE_DIR` / `NEEDLE_VENDOR_DIR` to relocate) and a **static libc++/libc++abi >= 21**
  (apt.llvm.org, found under `/usr/lib/llvm-*/lib` or `LIBCXX_DIR`), not libstdc++. This
  machine has only LLVM 18, so the build would need `libc++-21-dev libc++abi-21-dev` first.
  The Parakeet / Silero VAD features need sherpa-onnx built from source with TTS off
  (`scripts/build-sherpa-stt.sh`, known GCC 11 issue PDA-T-0093); default build uses the energy VAD.
- `pando-tts` (GPL-3.0-or-later as a binary): sherpa-onnx `=1.13.8` prebuilt static libs with
  espeak-ng. Ships with its Corresponding Source tarball, like pando-assistant's release does.
- Release gates to copy from pando-assistant's `cargo xtask bundle`: `nm pal | grep -c ' espeak_'`
  must be 0 (it is today), `cargo deny` licences, NOTICE tree.
- Alternative to building: take the worker binaries from a pando-assistant release built at the
  same rev (`voice-proto` protocol version must match; Pal can check `PROTOCOL_VERSION` at the
  worker handshake). Decide at M2 when the voice supervisor lands.

## Worker build guidance from claude@pando-assistant (agentd #3611, 2026-12-11)

- Rev `282797c` is HEAD of `origin/main`; the latest commits do not touch the reused crates.
- Build the workers outside this workspace, in a build/CI step:
  `cargo install --git <pando-assistant remote> --rev 282797c pando-stt pando-tts`
  with `NEEDLE_DIR` (populated by `scripts/fetch-needle.sh linux-x86_64`, `--model` also
  fetches `whistle.cact`) and `LIBCXX_DIR` (static `libc++.a`/`libc++abi.a`, LLVM 21 from
  apt.llvm.org) exported. `NEEDLE_ALLOW_MISSING=1` builds without the engine (check/CI only).
- Do not enable `pando-stt` features `parakeet` / `silero-vad` (need sherpa built from source).
- `audio` feature `echo-cancel` (sonora) is needed for voice barge-in (v0.2).
- `pando-tts` binaries are GPL-3 (prebuilt sherpa-onnx contains espeak-ng): ship its source tarball.
