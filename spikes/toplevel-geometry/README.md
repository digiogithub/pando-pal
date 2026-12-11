# Spike: toplevel geometry on COSMIC

Timeboxed spike (2026-12-11). Question: can a regular (non-sandboxed) Wayland client on
Pop!_OS COSMIC learn the position and size of other applications' windows, so that Pando
Pal can perch on their top edge?

## What it does

`toplevel-geometry` is a minimal Rust CLI that:

1. binds `ext_foreign_toplevel_list_v1` (v1), `zcosmic_toplevel_info_v1` (v3),
   `zxdg_output_manager_v1` (v3) and every `wl_output` (v4);
2. for each toplevel calls `zcosmic_toplevel_info_v1.get_cosmic_toplevel(ext_handle)` and
   prints `app_id`, `title`, `identifier`, `state`, `output_enter/leave`, every `geometry`
   event (ms since start, output name, x, y, w, h) and `closed`;
3. with `--seconds N` exits after N seconds and prints a summary: number of toplevels,
   geometry events per toplevel, and the maximum number of geometry events observed in any
   sliding 1 s window for any toplevel.

Crates: `wayland-client 0.31.15`, `wayland-protocols 0.32.13` (features `client`,
`staging`, `unstable`), `cosmic-protocols 0.2.0` (git `pop-os/cosmic-protocols` at
`7410f60f`, feature `client`), `libc` (for `poll`).

## How to run

```sh
export WAYLAND_DISPLAY=wayland-1 XDG_RUNTIME_DIR=/run/user/$(id -u)   # if not set
cargo run --release -- --seconds 20
# then drag and resize a window for a few seconds
```

Without `--seconds` it runs until Ctrl+C (no summary).

## Observed output (2026-12-11, 5 s run, nobody at the machine)

Titles and identifiers removed; only app_ids kept.

```
[     0] bound zxdg_output_manager_v1 v3
[     0] bound zcosmic_toplevel_info_v1 v3
[     0] bound ext_foreign_toplevel_list_v1 v1
[    11] ext@4278190080 new toplevel
[    11] ext@4278190080 app_id=es.digio.bitacora
[    11] ext@4278190080 done
...  (8 toplevels in total)
[   153] ext@4278190080 state=[]
[   153] ext@4278190083 state=["fullscreen"]
[   153] ext@4278190087 state=["sticky"]
[  1782] cosmic_info done

=== summary after 5088 ms ===
toplevels seen: 8
  app_ids: es.digio.bitacora, Mailspring, agentd-desktop, microsoft-edge-beta,
           Cumonit, 3x chrome-<pwa-id>-Default
  geometry_events=0 for all
max geometry events/sec for any toplevel: 0
```

## Findings

- **Protocol access works.** Both globals are advertised to an unsandboxed client and bind at
  the requested versions (ext list v1, cosmic info v3). Toplevel enumeration with app_id,
  title, stable identifier and state (maximized/minimized/activated/fullscreen/sticky) works
  immediately (~11 ms for list, ~150 ms for cosmic state).
- **No geometry could be observed in this run, because the machine had no outputs.** All DRM
  connectors reported `disconnected` (monitors off/unplugged; `cosmic-randr list` was empty)
  and cosmic-comp advertised **zero `wl_output` globals**. The `geometry` and `output_enter`
  events carry a `wl_output` argument, so the compositor cannot send them to a client that
  has no bound `wl_output`. This is consistent with the protocol, not a failure of the
  approach, but it means geometry is still **unverified**. The binary prints a warning in
  this situation.
- Consequence for Pando Pal: the companion must bind every `wl_output` (including ones that
  appear later, e.g. after a monitor wakes up / hotplug) *before* geometry can flow, and must
  handle the "no outputs" state gracefully (nothing to perch on).
- `zcosmic_toplevel_info_v1.done` arrived ~1.6 s after the per-toplevel states; not
  investigated (possibly related to the headless state).

## Open questions (need a run with monitors on and someone dragging a window)

1. **Geometry rate during drag**: per protocol, `geometry` is not sent during interactive
   *resize*; is it sent continuously during an interactive *move* (per frame?) or only at the
   end? Run `--seconds 20`, drag, read `max_events_per_sec`.
2. **Coordinates**: confirm x/y are output-local logical coordinates including the SSD
   header, and how they relate to `zxdg_output_v1.logical_position` for a global layout.
3. **Multi-output**: a window spanning two outputs: one geometry event per output, or only
   for the primary one?
4. **Fractional scaling**: confirm geometry is in logical pixels at e.g. 125 %/150 % and
   that it matches the layer-shell surface coordinates Pal will use to position itself.
5. Behaviour for minimized windows, other workspaces, and fullscreen windows (geometry still
   sent? `output_leave`?).
