# S4 — Key injection and desktop control on COSMIC

Date: 2026-12-17. Machine: José's COSMIC session (cosmic-comp, Wayland). Spike code:
`spikes/key-inject/`.

## Question

Can Pal send a closed set of named keys (Right, Left, Page Up/Down, F5, Escape, b) to the
focused window in presentation mode (ADR 0003, decision Q4 = b), without root, portals or
extra packages?

## Findings

- cosmic-comp offers **`zwp_virtual_keyboard_manager_v1` v1** to an ordinary client (61
  globals listed, run from an agent shell with `WAYLAND_DISPLAY=wayland-1`). Binding it
  succeeds. It is the same kind of privileged global as layer-shell and
  `zcosmic_toplevel_info_v1`, which cosmic-comp hides from sandboxed clients (ADR 0002: no
  Flatpak), so a `.deb` / AppImage Pal gets it.
- Also offered: `zwp_input_method_manager_v2`, `zwp_text_input_manager_v3`,
  `ext_image_copy_capture_manager_v1` with `ext_foreign_toplevel_image_capture_source` and
  output capture sources (screenshots without a portal), `zwp_keyboard_shortcuts_inhibit`.
  **Not** offered: `zwlr_virtual_pointer` (no pointer injection), libei / RemoteDesktop at
  the Wayland level (the portal is a separate D-Bus path).
- Delivery of a key to the focused window was **not** exercised from the agent: it would
  type into José's real session. `cargo run --release -- --send-right` does it (5 s delay,
  one Right press) for a manual check with LibreOffice Impress or a browser slideshow.

## Consequences for M3 step F

- Pal's key path: `zwp_virtual_keyboard_v1` with a fixed xkb keymap containing only the
  allowed keys (the spike's keymap), owned by a small module in `pal` (not in
  `pal-overlay`, which must not depend on input). No uinput, no portal, nothing to install.
- Keys go to the focused window: presentation mode must check the focused app id
  (the tracker knows it) before sending, so "siguiente" never lands in a terminal.
- Pando's `desktop_*` tools use the RemoteDesktop portal on Wayland (consent dialog) and
  AT-SPI; they remain Pando's concern and are not needed for slide navigation.

## Still open

- Manual check of `--send-right` with Impress and Chromium/Firefox slideshows (José).
- Whether cosmic-comp keeps offering the virtual keyboard to unsandboxed clients in future
  releases (it is under its "privileged" filter today).
