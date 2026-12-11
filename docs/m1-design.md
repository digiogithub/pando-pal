# M1 design — Pal on screen

Status: working design for milestone M1 (2026-12-11). Scope: `docs/proposal.md` §3.2, §3.3,
§4 and the M1 row of §6. No voice, no Pando requests in M1.

## Crates

```
crates/pal-character  pure: parametric character, states, springs, tiny-skia render, SVG export
crates/pal-overlay    SCTK layer-shell surface on its own thread; renders a `Scene`; pointer input
crates/pal-tracker    COSMIC toplevel tracker thread + pure perch logic
crates/pal            daemon: wires overlay + tracker + character, director (motion), tray, IPC
```

Dependency rule: `pal-character`, `pal-overlay` and `pal-tracker` do not depend on each other.
Only `pal` depends on all three. Shared coordinates are plain numbers (logical pixels).

## Coordinates

- All positions are **output-local logical pixels** (same space as `zcosmic_toplevel_info_v1`
  `geometry` and layer-shell margins), plus the output **name** (`wl_output.name`, e.g. `DP-1`).
- The character's **anchor** is its bottom-centre ("feet") point. Perching on a window means
  anchor.y = window top edge y, anchor.x = window.x + ratio × window.width.

## `pal-character` API

```rust
pub enum CharState { Idle, Perched, Dragging, Falling, Listening, Thinking, Speaking,
                     Sleeping, Offline, Surprised }
pub enum Palette { Alamo, Coral, Menta, Cielo, Lila, Grafito }   // FromStr from config names
pub struct Inputs { pub mic_level: f32, pub speech_level: f32,      // 0..1
                    pub look_at: Option<(f32, f32)>,                // canvas coords
                    pub velocity: (f32, f32) }                      // logical px/s (drag/fall)
pub struct Character;   // new(palette, seed), set_state, set_palette, set_inputs, step(dt),
                        // state(), is_animating(), render(&mut PixmapMut, scale),
                        // hit_region() -> Vec<Rect> (canvas logical coords), to_svg() -> String
pub const CANVAS: f32 = 192.0;          // logical canvas size (square)
pub const FEET: (f32, f32) = (96.0, 176.0); // anchor point inside the canvas
```

## `pal-overlay` API

```rust
pub trait Scene: Send + 'static {
    fn step(&mut self, dt: f32) -> bool;                // true = needs another frame
    fn render(&self, pixmap: &mut tiny_skia::PixmapMut, scale: f32);
    fn hit_region(&self) -> Vec<Rect>;                  // canvas logical coords
}
pub struct OverlayConfig { pub canvas: f32, pub feet: (f32, f32), pub idle_fps: u32 }
pub fn spawn(cfg, scene: Box<dyn Scene>) -> Result<(OverlayHandle, Receiver<OverlayEvent>)>;
impl OverlayHandle { fn send(&self, OverlayCommand) }  // calloop channel, cheap, thread-safe
pub enum OverlayCommand { Show, Hide, MoveFeetTo { output: String, x: f32, y: f32 },
                          WithScene(Box<dyn FnOnce(&mut dyn Scene) + Send>), Redraw, Quit }
pub enum OverlayEvent { Outputs(Vec<OutputInfo>), Clicked, DragStart { output, x, y },
                        DragMove { output, x, y }, Drop { output, x, y }, Closed }
pub struct OutputInfo { name, x, y, width, height /* logical */, scale: f64 }
```

Drag uses the implicit pointer grab (spike S2): feet position = margin + local pointer
position; a press that moves less than 4 px before release is a `Clicked`.
Moving to another output recreates the surface on that `wl_output`.

## `pal-tracker` API

```rust
pub struct Toplevel { id: u64, app_id, title, output: Option<String>, rect: Option<Rect>,
                      activated, minimized, maximized, fullscreen, on_active_workspace: bool }
pub enum TrackerEvent { Upsert(Toplevel), Closed(u64), Unavailable(String) }
pub fn spawn() -> Result<Receiver<TrackerEvent>>;   // own Wayland connection, own thread
pub mod perch;   // pure logic, fully unit-tested
```

`perch::Perch` keeps the toplevel table and answers: `drop_target(output, x, y)` (window whose
top edge is within 24 px, topmost by activation order), `anchor()` for the perched window
(hidden when minimised / other workspace / another app fullscreen / occluded by a more
recently activated window covering the anchor), and reports `WindowClosed` so the director
can play Surprised + Falling.

## Director (in `pal`)

60 Hz tick while moving: spring-follows the perch anchor, gravity fall to the screen bottom
(resting rest point = output bottom edge − 8 px) when not perched or when the window closes,
sends `MoveFeetTo` + character state. Tray (`ksni`): Show/Hide, Colour submenu, Quit; retries
when no SNI watcher. IPC adds `pal state <name>` (debug: force a character state) and
`pal colour <name>`.

## Manual checklist

`docs/m1-checklist.md` — for José with a monitor (visual checks cannot run headless).
