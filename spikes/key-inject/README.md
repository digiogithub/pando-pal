# Spike S4: key injection on COSMIC

Lists the Wayland globals COSMIC offers to an ordinary (unsandboxed) client and checks for
`zwp_virtual_keyboard_manager_v1`, the path Pal would use to send presentation keys
(ADR 0003, `docs/m3-design.md` §6). Report: `docs/spikes/S4-key-injection.md`.

```sh
~/.cargo/bin/cargo run --release                 # list globals, send nothing
~/.cargo/bin/cargo run --release -- --send-right # press Right once after 5 s (focus a test window)
```

Throwaway: not part of the workspace, never depended on by the app.
