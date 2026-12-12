# ADR 0002 — Packaging: native .deb + AppImage, voice workers from pando-assistant

- Status: accepted (2026-12-11)
- Deciders: José (decisions relayed in the M4 brief)
- Related: ADR 0001 (stack), `docs/proposal.md` §3.4 (licences), `docs/m2-design.md`
  ("Worker binaries")

## Context

Pal ships two MIT binaries, `pal` (daemon + CLI) and `pal-settings` (libcosmic window). Voice
needs the `pando-stt` / `pando-tts` worker processes and ~86 MB of models. `pando-tts` is
GPL-3 as a distributed binary (espeak-ng inside sherpa-onnx) and `pando-stt` links the closed
`libneedle`; both are built and released by pando-assistant, whose v0.1.0 `.deb` already
installs `/usr/bin/pando-stt` and `/usr/bin/pando-tts` speaking voice-proto v2 (the version
Pal uses). The target desktop is COSMIC on Wayland.

## Decision

1. **Formats: native `.deb` and AppImage only (x86_64).** No Flatpak: cosmic-comp hides
   `zcosmic_toplevel_info_v1` / `ext_foreign_toplevel_list_v1` and layer-shell from sandboxed
   clients, so a Flatpak Pal could neither overlay the desktop nor perch on windows.
2. **The voice workers and models are not bundled.** The `.deb` declares
   `Recommends: pando-assistant (>= 0.1.0)`, which provides `pando-stt` / `pando-tts`. Pal
   finds them on `PATH` (lookup: config → `$PANDO_PAL_STT_WORKER`/`$PANDO_PAL_TTS_WORKER` →
   next to `pal` → `PATH`). Without them Pal runs with voice off and says so: `pal status`
   (`voice off: pando-stt not found …: install pando-assistant (>= 0.1.0)`), `pal doctor` and
   the settings Voice page. This keeps the package MIT-only and avoids redistributing GPL-3
   and closed binaries (no corresponding-source obligations for Pal).
3. **Models** are read from `~/.local/share/pando-pal/models`, falling back read-only to
   pando-assistant's models dir (`~/.local/share/pando-assistant/models`), where pando-assistant
   downloads them. A first-run download UI in Pal is left for later (`pal models` is a stub).
4. **Binaries shipped:** `pal`, `pal-settings` (stripped copies of the release build).
5. **Tooling:** cargo-packager (`packaging/Packager.toml`, same approach as pando-assistant)
   driven by `scripts/package.sh`, which also:
   - fails if `pal` / `pal-settings` contain voice-engine symbols (`espeak_`, `needle_`,
     sherpa-onnx), before stripping;
   - generates `THIRD-PARTY.md` + `THIRD-PARTY-LICENSES.txt` with `scripts/third_party.py`
     (crates from `cargo tree -e normal` of both binaries, licences from `cargo metadata`,
     licence files from the crate sources) and fails on licences outside an allow-list
     (no GPL/AGPL/unknown unless an OR-alternative is permissive);
   - post-processes the `.deb` (cargo-packager has no field for these): adds `Recommends`,
     installs the menu entry as `pando-pal.desktop`, drops the duplicate `pal.png` icons,
     rebuilds `md5sums` / `Installed-Size` and names the file `pando-pal_<v>_amd64.deb`.
     The Debian package is `pando-pal` (Debian already has an unrelated `pal`).
6. **Login start is per-user opt-in.** The autostart entry is installed to
   `/usr/share/pando-pal/autostart/pando-pal.desktop`, not `/etc/xdg/autostart` (that would
   start Pal for every user). `pal autostart enable|disable|status` writes/removes
   `~/.config/autostart/pando-pal.desktop` from the same template, with `Exec` pointing at the
   running `pal` or, inside an AppImage, at `$APPIMAGE`. A systemd user unit
   (`/usr/lib/systemd/user/pando-pal.service`, `systemctl --user enable --now pando-pal`) is
   shipped as an alternative; use one or the other.
7. **Nothing is signed or published** by the local script. `.github/workflows/release.yml`
   (2026-12-12) runs it on a `v*` tag and creates a draft GitHub release; packages are unsigned
   and come with `SHA256SUMS`.

## Installed layout (.deb)

```
/usr/bin/pal, /usr/bin/pal-settings
/usr/share/applications/pando-pal.desktop           Exec=pal daemon
/usr/share/applications/pando-pal-settings.desktop  Exec=pal-settings
/usr/share/icons/hicolor/{32,64,128,256,512}x…/apps/pando-pal.png, scalable/apps/pando-pal.svg
/usr/share/pando-pal/autostart/pando-pal.desktop    template for `pal autostart enable`
/usr/lib/systemd/user/pando-pal.service             alternative to autostart
/usr/share/doc/pando-pal/{copyright,THIRD-PARTY.md,THIRD-PARTY-LICENSES.txt}
```

Icons are generated from `pal-character` (`cargo run -p pal-character --example export_icon
-- assets/icons`) and committed under `assets/icons/`.

## AppImage specifics

- cargo-packager assembles the AppDir from the binaries (not from the `.deb`), so
  `[appimage] files` repeats the icon, autostart template and legal files. Only one `.desktop`
  may sit in the AppDir: the AppImageKit `AppRun` runs the `Exec` of the first entry it finds.
- `AppRun` runs `Exec=pal daemon` and appends the user's arguments, so
  `pando-pal_0.1.0_x86_64.AppImage status` arrives as `pal daemon status`; `pal` drops the
  injected `daemon` when `$APPIMAGE` is set and more arguments follow. Without arguments the
  AppImage starts the daemon.
- `libasound`, `libpipewire-0.3` and `libwayland-client` are excluded (host libraries); the
  AppImage bundles `libxkbcommon`. It needs FUSE 2 on the host to mount, or
  `APPIMAGE_EXTRACT_AND_RUN=1`.
- The voice workers come from the host's `PATH` (pando-assistant), as with the `.deb`.

## Consequences

- One package to install for text-only use; voice needs pando-assistant as well (a
  `Recommends`, installed by default by apt).
- Pal's package carries only permissive/weak-copyleft (MPL-2.0 libcosmic) Rust code; the
  third-party notices are regenerated on every package build.
- If pando-assistant changes voice-proto (v3), Pal must follow before users upgrade both;
  the `Recommends` version bound should then be raised.
