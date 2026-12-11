# Spike: overlay layer surface, click-through and drag (COSMIC)

Timeboxed spike (2026-12-11) for Pando Pal `docs/proposal.md` §3.2 and ADR 0001.
Throwaway code. It is not part of the product.

## What it is meant to prove

1. A `zwlr_layer_shell_v1` surface on the `overlay` layer, anchored `TOP|LEFT`,
   `exclusive_zone = -1`, `keyboard_interactivity = none`, 192x192 logical, transparent
   background. A blob (body ellipse and two eyes) is drawn with tiny-skia into a `wl_shm`
   ARGB8888 buffer (premultiplied). It breathes and blinks at about 30 fps, paced by a
   33 ms timer and gated on `wl_surface.frame` callbacks.
2. The input region is only the body: 12 horizontal `wl_region` strips approximate the
   ellipse. Clicks elsewhere in the 192x192 square should reach the windows below.
3. Drag: a left press on the body creates a second layer surface, the "drag canvas".
   It sits on the `overlay` layer, anchored on all edges, with size 0x0 so it fills the
   output, `exclusive_zone = -1`, the default (infinite) input region, and a 1x1
   transparent buffer stretched with `wp_viewport`. Pointer motion moves the Pal with
   `set_margin` and `commit` on the small surface, without a new buffer. Release destroys
   the canvas. The log reports margin updates per second, and which surface delivered the
   motion events (`pal` or `canvas`).
4. Fractional scale: `wp_fractional_scale_v1` plus `wp_viewporter`. The buffer is
   `round(192 * scale)` pixels, `buffer_scale = 1`, and the viewport destination is
   192x192. If either global is missing, the fallback is the integer `buffer_scale` from
   `wl_surface.preferred_buffer_scale` (SCTK `scale_factor_changed`).
5. Logs: globals, outputs, scale, configure sizes and pointer events. `--seconds N` exits
   after N seconds. `--canvas-now` creates the drag canvas at startup without a press,
   which is useful for headless checks.

## Run

```sh
cd spikes/overlay-drag
~/.cargo/bin/cargo run --release -- --seconds 60
# from a shell that lacks the session environment:
WAYLAND_DISPLAY=wayland-1 XDG_RUNTIME_DIR=/run/user/$(id -u) ./target/release/overlay-drag
# protocol trace:
WAYLAND_DEBUG=1 ./target/release/overlay-drag --seconds 5 2>&1 | less
```

The Pal appears at margin (200, 200) from the top-left of the output. While dragging it
turns orange. Without `--seconds`, stop it with Ctrl+C.

## Manual checklist (José)

- [ ] **Transparency**: only the green blob is visible, with no black or grey square around it.
- [ ] **Click-through**: click inside the 192x192 square but outside the body (for
      example the corners, or above the head). The click should reach the window below.
      Clicking the body should log `press 0x110 on pal`.
- [ ] **Drag works at all**: press on the body, move, release. Look at the
      `drag stats` lines:
  - `canvas=N` with N > 0: the canvas takes pointer focus during the press. The design
    in the proposal works as written.
  - `pal=N` and `canvas=0`: the implicit grab keeps focus on the Pal surface (see the
    open issues). The drag then runs on the fallback path, which is surface-local
    coordinates plus the last committed margin.
- [ ] **Smoothness**: during a fast drag, check whether the Pal lags, jitters or
      oscillates, and whether it loses the pointer. Report the `margin updates/s`
      numbers. They should roughly match the mouse event rate (125 to 1000 Hz, coalesced
      per `wl_pointer.frame`).
- [ ] **Multi-monitor**: which output the Pal opens on, and what happens when you drag
      it to the edge of the output. With `TOP|LEFT` and margins it cannot cross to
      another output: moving there means destroying it and recreating it on the other
      `wl_output`. That is not implemented here.
- [ ] **Scale 125% / 150%**: the log should show `fractional preferred scale: 150/120`
      (or `180/120`) and `buffer 240x240` (or `288x288`). The edges should look sharp,
      not blurry. Change the scale while it runs: it should redraw at the new size.
- [ ] **Fullscreen apps**: test a fullscreen video or game. Note whether the Pal stays
      on top (the overlay layer normally does) or cosmic-comp hides it.
- [ ] **Maximized window under the panel**: the Pal can sit over the panel area
      because the exclusive zone is -1 and it is on the overlay layer. Check that it
      draws above the panel and that the panel stays clickable outside the body.

## Observed results (2026-12-11, headless)

No monitor was connected: every `/sys/class/drm/*/status` read `disconnected`, and
cosmic-comp advertised **no `wl_output` global**. Visual checks were impossible. What was
observed through logs and `WAYLAND_DEBUG`:

- Globals: `zwlr_layer_shell_v1` v5, `wp_fractional_scale_manager_v1` v1,
  `wp_viewporter` v1, `wl_compositor` v5, `wl_shm` v2, `wl_seat` v9 (pointer, keyboard
  and touch capabilities).
- Pal surface: the configure is `(192, 192)` right after the initial commit. Preferred
  fractional scale is `120/120`. The first frame is a 192x192 buffer with viewport
  destination 192x192. There were no protocol errors.
- Input region: 12 strips were sent, and edge rounding leaves no gaps.
- Drag canvas (`--canvas-now`): the configure is `(3440, 1440)` even though there is no
  `wl_output`. cosmic-comp still has a virtual or last-known output space. The 1x1 buffer
  with viewport destination 3440x1440 was accepted without an error. Destroying it (role
  first, then the surface) was clean.
- **Frame callbacks never fire without an output.** Only one frame was drawn in 4 s.
  Animation gated on frame callbacks stops completely when the surface is not on any
  output. That is good for "0 fps when hidden", but the code must not assume callbacks
  arrive.
- Not observed: pointer events, drag, click-through, visual quality, real fractional
  scales, multi-monitor.

## Findings and open issues

1. **Implicit pointer grab vs. drag canvas (main risk).** In Wayland, while a button is
   held, `wl_pointer` focus stays on the surface that got the press, even if a new
   surface appears above it. The canvas therefore probably gets **no** events until
   release, which is when it gets destroyed. The spike handles both paths and logs which
   one is used. If only `pal` events arrive, the options are:
   - (a) Drop the canvas and use the grab itself. Global = surface-local + margin. This
     races, because events can be computed against a margin the compositor has not
     applied yet. Throttle margin commits to one per frame callback and use the margin
     of the last presented frame.
   - (b) Click-to-pick-up: a press-and-release without movement attaches the Pal to the
     cursor, the canvas receives the motion, and a second click drops it.
   - (c) Use the canvas only for hover-follow effects.
   My recommendation, pending José's run: (a), with (b) as the fallback.
2. **Without a monitor, frame callbacks never arrive.** Pace the animation with a timer
   and treat frame callbacks as "presented" acknowledgements, as this spike does.
   Never block on them.
3. **Moving across outputs** is not possible with margins alone. The surface is bound
   to one output, so crossing means recreating it with `output = Some(other)`. Drop
   resolution has to handle this.
4. The **input region is static** here (the rest pose). Breathing changes the shape by
   about 4%, which is acceptable. Stretch and squash during a drag would need a new
   region on each significant shape change.
5. Each frame allocates a new `Pixmap` and converts RGBA to BGRA. That is fine at
   192 px. Keep a reusable pixmap in production.

## SCTK gotchas

- `LayerShell::bind` requests version range `1..=4`, so on cosmic-comp (v5) it binds v4.
  Only `set_exclusive_edge` is lost, and Pal does not need it.
- `LayerSurface::set_margin(top, right, bottom, left)` follows the protocol order, not
  (x, y). The order is easy to swap by mistake.
- `compositor::Region` destroys the `wl_region` on drop. That is safe right after
  `set_input_region`, because the region state is copied when the request is sent.
- **Multiple layer surfaces** share one `LayerShellHandler::configure` and `closed`.
  Tell them apart with `layer == &self.pal`; `LayerSurface` equality is `Arc::ptr_eq`.
  `LayerSurface` is an `Arc`, so the role and the `wl_surface` are destroyed only when
  the last clone is dropped.
- Fractional scale has no SCTK wrapper in 0.20. Bind
  `wp_fractional_scale_manager_v1` with `globals.bind` and implement `Dispatch` by hand.
  The viewporter uses `SimpleGlobal` and `delegate_simple!`.
- A margin-only `commit()` with no new buffer is valid and cheap. It can run at the
  pointer event rate.

## Crate versions

| crate | version |
|---|---|
| smithay-client-toolkit | 0.20.0 (`default-features = false`, `calloop`) |
| wayland-client | 0.31.15 |
| wayland-protocols | 0.32.13 (`client`, `staging`) |
| tiny-skia | 0.11.4 |
| calloop | 0.14.5 (via SCTK) |

Rust edition 2024. Built with rustc from `~/.cargo/bin`.
