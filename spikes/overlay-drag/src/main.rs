//! Spike: overlay layer surface + click-through input region + drag canvas + fractional scale.
//!
//! See README.md for what this proves and how to run it.

use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_simple,
    globals::GlobalData,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            EventLoop,
            timer::{TimeoutAction, Timer},
        },
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState, SimpleGlobal},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::{self, WpFractionalScaleManagerV1},
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{
        wp_viewport::{self, WpViewport},
        wp_viewporter::WpViewporter,
    },
};

/// Logical size of the Pal surface.
const SIZE: u32 = 192;
/// Body ellipse in surface-local logical coordinates.
const BODY_CX: f32 = 96.0;
const BODY_CY: f32 = 112.0;
const BODY_RX: f32 = 72.0;
const BODY_RY: f32 = 62.0;
/// Idle animation period (~30 fps).
const TICK: Duration = Duration::from_millis(33);

fn log(start: Instant, msg: impl AsRef<str>) {
    println!("[{:8.3}] {}", start.elapsed().as_secs_f64(), msg.as_ref());
}

fn main() {
    let mut seconds: Option<u64> = None;
    let mut canvas_now = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--seconds" => seconds = args.next().and_then(|v| v.parse().ok()),
            "--canvas-now" => canvas_now = true,
            "-h" | "--help" => {
                println!("usage: overlay-drag [--seconds N] [--canvas-now]");
                return;
            }
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }
    let start = Instant::now();

    let conn = Connection::connect_to_env().unwrap_or_else(|e| {
        eprintln!(
            "cannot connect to Wayland ({e}); WAYLAND_DISPLAY={:?} XDG_RUNTIME_DIR={:?}",
            std::env::var("WAYLAND_DISPLAY").ok(),
            std::env::var("XDG_RUNTIME_DIR").ok()
        );
        std::process::exit(1);
    });
    let (globals, event_queue) = registry_queue_init::<App>(&conn).expect("registry init");
    let qh = event_queue.handle();

    globals.contents().with_list(|list| {
        for g in list {
            if matches!(
                g.interface.as_str(),
                "zwlr_layer_shell_v1"
                    | "wp_fractional_scale_manager_v1"
                    | "wp_viewporter"
                    | "wl_output"
                    | "wl_seat"
                    | "wl_compositor"
                    | "wl_shm"
            ) {
                log(start, format!("global {} v{} (name {})", g.interface, g.version, g.name));
            }
        }
    });

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor missing");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 missing");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm missing");
    let viewporter = SimpleGlobal::<WpViewporter, 1>::bind(&globals, &qh).ok();
    let frac_mgr: Option<WpFractionalScaleManagerV1> =
        globals.bind(&qh, 1..=1, GlobalData).ok();
    log(
        start,
        format!(
            "viewporter: {}, fractional_scale_manager: {}",
            viewporter.is_some(),
            frac_mgr.is_some()
        ),
    );

    // --- Pal surface ---------------------------------------------------------------------
    let surface = compositor.create_surface(&qh);
    let pal = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("pando-pal"), None);
    pal.set_anchor(Anchor::TOP | Anchor::LEFT);
    pal.set_exclusive_zone(-1);
    pal.set_keyboard_interactivity(KeyboardInteractivity::None);
    pal.set_size(SIZE, SIZE);
    let margin = (200, 200); // (left, top)
    pal.set_margin(margin.1, 0, 0, margin.0);

    // Input region: horizontal strips approximating the body ellipse.
    let region = Region::new(&compositor).expect("region");
    let strips = 12;
    for i in 0..strips {
        let y0 = BODY_CY - BODY_RY + (2.0 * BODY_RY) * i as f32 / strips as f32;
        let y1 = BODY_CY - BODY_RY + (2.0 * BODY_RY) * (i + 1) as f32 / strips as f32;
        // Width at the strip's centre line.
        let yc = (y0 + y1) / 2.0 - BODY_CY;
        let half = BODY_RX * (1.0 - (yc / BODY_RY).powi(2)).max(0.0).sqrt();
        // Round the edges, not the height, so adjacent strips never leave 1 px gaps.
        let (iy0, iy1) = (y0.round() as i32, y1.round() as i32);
        region.add(
            (BODY_CX - half).round() as i32,
            iy0,
            (2.0 * half).round() as i32,
            iy1 - iy0,
        );
    }
    pal.wl_surface().set_input_region(Some(region.wl_region()));
    drop(region); // the surface keeps a copy of the region state once committed

    let pal_viewport = viewporter
        .as_ref()
        .and_then(|v| v.get().ok())
        .map(|v| v.get_viewport(pal.wl_surface(), &qh, ()));
    let pal_frac = match (&frac_mgr, &pal_viewport) {
        (Some(m), Some(_)) => Some(m.get_fractional_scale(pal.wl_surface(), &qh, ())),
        _ => None,
    };
    pal.commit();

    let pool = SlotPool::new((SIZE * SIZE * 4 * 4) as usize, &shm).expect("shm pool");

    let mut app = App {
        start,
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        viewporter,
        pool,
        pal,
        pal_viewport,
        _pal_frac: pal_frac,
        pal_output: None,
        configured: false,
        frame_pending: false,
        scale120: 120,
        int_scale: 1,
        margin,
        pointer: None,
        drag: None,
        canvas: None,
        margin_updates: 0,
        motion_by_pal: 0,
        motion_by_canvas: 0,
        frames: 0,
        exit: false,
        qh: None,
    };

    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), event_queue)
        .insert(event_loop.handle())
        .expect("insert wayland source");

    // Idle animation tick (~30 fps): only draws when the previous frame callback came back.
    event_loop
        .handle()
        .insert_source(Timer::from_duration(TICK), |_, _, app| {
            app.tick();
            TimeoutAction::ToDuration(TICK)
        })
        .unwrap();
    // Stats once per second.
    event_loop
        .handle()
        .insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app| {
            app.stats();
            TimeoutAction::ToDuration(Duration::from_secs(1))
        })
        .unwrap();
    if let Some(n) = seconds {
        event_loop
            .handle()
            .insert_source(Timer::from_duration(Duration::from_secs(n)), |_, _, app| {
                log(app.start, "--seconds elapsed, exiting");
                app.exit = true;
                TimeoutAction::Drop
            })
            .unwrap();
    }

    app.qh = Some(qh);
    if canvas_now {
        // Headless check: create the drag canvas without a pointer press.
        app.start_drag((0.0, 0.0));
    }
    while !app.exit {
        event_loop.dispatch(Duration::from_millis(100), &mut app).expect("dispatch");
    }
    log(start, format!("exit: {} frames drawn", app.frames));
}

struct Drag {
    /// Pointer offset inside the Pal surface at press time (logical px).
    grab: (f64, f64),
}

struct Canvas {
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    size: (u32, u32),
    configured: bool,
}

struct App {
    start: Instant,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    viewporter: Option<SimpleGlobal<WpViewporter, 1>>,
    pool: SlotPool,

    pal: LayerSurface,
    pal_viewport: Option<WpViewport>,
    _pal_frac: Option<WpFractionalScaleV1>,
    pal_output: Option<wl_output::WlOutput>,
    configured: bool,
    frame_pending: bool,
    /// Preferred fractional scale * 120 (wp_fractional_scale_v1).
    scale120: u32,
    /// Integer fallback scale (wl_surface.preferred_buffer_scale / output scale).
    int_scale: i32,
    /// (left, top) margin of the Pal.
    margin: (i32, i32),

    pointer: Option<wl_pointer::WlPointer>,
    drag: Option<Drag>,
    canvas: Option<Canvas>,

    margin_updates: u32,
    motion_by_pal: u32,
    motion_by_canvas: u32,
    frames: u64,
    exit: bool,
    qh: Option<QueueHandle<App>>,
}


impl App {
    fn qh(&self) -> QueueHandle<App> {
        self.qh.clone().expect("qh set")
    }

    fn scale(&self) -> f64 {
        if self.pal_viewport.is_some() && self._pal_frac.is_some() {
            self.scale120 as f64 / 120.0
        } else {
            self.int_scale as f64
        }
    }

    fn tick(&mut self) {
        if self.configured && !self.frame_pending {
            self.draw_pal();
        }
    }

    fn stats(&mut self) {
        if self.drag.is_some() || self.margin_updates > 0 {
            log(
                self.start,
                format!(
                    "drag stats: {} margin updates/s (motion events: pal={} canvas={}), margin=({}, {})",
                    self.margin_updates,
                    self.motion_by_pal,
                    self.motion_by_canvas,
                    self.margin.0,
                    self.margin.1
                ),
            );
        }
        self.margin_updates = 0;
        self.motion_by_pal = 0;
        self.motion_by_canvas = 0;
    }

    fn draw_pal(&mut self) {
        let qh = self.qh();
        let scale = self.scale();
        let use_viewport = self.pal_viewport.is_some() && self._pal_frac.is_some();
        // Buffer size per wp_fractional_scale_v1: round(logical * scale).
        let bw = (SIZE as f64 * scale).round() as u32;
        let bh = bw;

        let mut pixmap = Pixmap::new(bw, bh).expect("pixmap");
        let t = self.start.elapsed().as_secs_f32();
        let breath = (t * std::f32::consts::TAU / 3.0).sin();
        let ry = BODY_RY * (1.0 + 0.04 * breath);
        let rx = BODY_RX * (1.0 - 0.02 * breath);
        // Keep the bottom of the body fixed while breathing.
        let cy = BODY_CY + BODY_RY - ry;
        let tr = Transform::from_scale(scale as f32, scale as f32);

        let mut paint = Paint::default();
        paint.anti_alias = true;
        let dragging = self.drag.is_some();
        paint.set_color(if dragging {
            Color::from_rgba8(255, 170, 60, 235)
        } else {
            Color::from_rgba8(90, 190, 140, 235)
        });
        if let Some(path) = PathBuilder::from_oval(
            tiny_skia::Rect::from_xywh(BODY_CX - rx, cy - ry, 2.0 * rx, 2.0 * ry).unwrap(),
        ) {
            pixmap.fill_path(&path, &paint, FillRule::Winding, tr, None);
        }
        // Eyes, with a blink every ~4 s.
        let blink = (t % 4.0) > 3.85;
        let eye_h = if blink { 2.0 } else { 18.0 };
        paint.set_color(Color::from_rgba8(30, 30, 40, 255));
        for ex in [BODY_CX - 22.0, BODY_CX + 22.0] {
            let rect = tiny_skia::Rect::from_xywh(ex - 6.0, cy - 14.0 - eye_h / 2.0, 12.0, eye_h).unwrap();
            if let Some(path) = PathBuilder::from_oval(rect) {
                pixmap.fill_path(&path, &paint, FillRule::Winding, tr, None);
            }
        }

        let stride = bw as i32 * 4;
        let (buffer, canvas) = match self.pool.create_buffer(
            bw as i32,
            bh as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            Ok(b) => b,
            Err(e) => {
                log(self.start, format!("create_buffer failed: {e}"));
                return;
            }
        };
        // tiny-skia: premultiplied RGBA bytes. wl_shm ARGB8888 little-endian: B, G, R, A bytes.
        for (dst, src) in canvas.chunks_exact_mut(4).zip(pixmap.data().chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }

        let surface = self.pal.wl_surface();
        if use_viewport {
            surface.set_buffer_scale(1);
            self.pal_viewport.as_ref().unwrap().set_destination(SIZE as i32, SIZE as i32);
        } else {
            surface.set_buffer_scale(self.int_scale);
        }
        surface.damage_buffer(0, 0, bw as i32, bh as i32);
        surface.frame(&qh, surface.clone());
        buffer.attach_to(surface).expect("attach");
        self.pal.commit();
        self.frame_pending = true;
        self.frames += 1;
        if self.frames == 1 {
            log(self.start, format!("first frame: buffer {bw}x{bh} at scale {scale:.3} (viewport={use_viewport})"));
        }
    }

    fn start_drag(&mut self, grab: (f64, f64)) {
        let qh = self.qh();
        self.drag = Some(Drag { grab });
        let surface = self.compositor.create_surface(&qh);
        let layer = self.layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("pando-pal-drag"),
            self.pal_output.as_ref(),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(0, 0);
        // Default input region is infinite (whole surface); set explicitly for clarity.
        layer.wl_surface().set_input_region(None);
        let viewport = self
            .viewporter
            .as_ref()
            .and_then(|v| v.get().ok())
            .map(|v| v.get_viewport(layer.wl_surface(), &qh, ()));
        layer.commit();
        log(self.start, format!("drag start: grab offset ({:.1}, {:.1}); drag canvas created", grab.0, grab.1));
        self.canvas = Some(Canvas { layer, viewport, size: (0, 0), configured: false });
    }

    fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            log(self.start, format!("drag end at margin ({}, {}); canvas destroyed", self.margin.0, self.margin.1));
        }
        if let Some(c) = self.canvas.take() {
            if let Some(v) = c.viewport {
                v.destroy();
            }
            drop(c.layer); // destroys zwlr_layer_surface_v1 then wl_surface
        }
    }

    fn draw_canvas(&mut self) {
        let Some(c) = self.canvas.as_mut() else { return };
        if c.size.0 == 0 || c.size.1 == 0 {
            log(self.start, "canvas configured with a zero size (no output?); not mapping it");
            return;
        }
        // A fully transparent 1x1 buffer stretched with the viewport: cheapest way to map it.
        let (w, h) = if c.viewport.is_some() { (1, 1) } else { (c.size.0.max(1), c.size.1.max(1)) };
        let (buffer, data) = self
            .pool
            .create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888)
            .expect("canvas buffer");
        data.fill(0);
        if let Some(v) = &c.viewport {
            v.set_destination(c.size.0 as i32, c.size.1 as i32);
        }
        let s = c.layer.wl_surface();
        s.damage_buffer(0, 0, w as i32, h as i32);
        buffer.attach_to(s).expect("attach canvas");
        c.layer.commit();
    }

    fn move_to(&mut self, global: (f64, f64)) {
        let Some(d) = &self.drag else { return };
        let m = ((global.0 - d.grab.0).round() as i32, (global.1 - d.grab.1).round() as i32);
        let m = (m.0.max(0), m.1.max(0));
        if m != self.margin {
            self.margin = m;
            self.pal.set_margin(m.1, 0, 0, m.0);
            self.pal.commit();
            self.margin_updates += 1;
        }
    }

    fn log_output(&self, output: &wl_output::WlOutput, what: &str) {
        if let Some(i) = self.output_state.info(output) {
            log(
                self.start,
                format!(
                    "output {what}: name={:?} make={:?} model={:?} logical_pos={:?} logical_size={:?} scale={} modes={:?}",
                    i.name,
                    i.make,
                    i.model,
                    i.logical_position,
                    i.logical_size,
                    i.scale_factor,
                    i.modes.iter().filter(|m| m.current).map(|m| (m.dimensions, m.refresh_rate)).collect::<Vec<_>>()
                ),
            );
        } else {
            log(self.start, format!("output {what}: {:?} (no info)", output.id()));
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, f: i32) {
        if surface == self.pal.wl_surface() {
            log(self.start, format!("integer scale factor changed: {f}"));
            self.int_scale = f;
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if surface == self.pal.wl_surface() {
            self.frame_pending = false;
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if surface == self.pal.wl_surface() {
            self.pal_output = Some(output.clone());
            self.log_output(output, "entered by pal");
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if surface == self.pal.wl_surface() {
            self.log_output(output, "left by pal");
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.log_output(&output, "new");
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.log_output(&output, "updated");
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.log_output(&output, "destroyed");
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if layer == &self.pal {
            log(self.start, "pal layer surface closed by compositor, exiting");
            self.exit = true;
        } else {
            log(self.start, "drag canvas closed by compositor");
            self.canvas = None;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, serial: u32) {
        if layer == &self.pal {
            log(self.start, format!("pal configure #{serial}: {:?}", cfg.new_size));
            if !self.configured {
                self.configured = true;
                self.draw_pal();
            }
        } else if let Some(c) = self.canvas.as_mut() {
            log(self.start, format!("canvas configure #{serial}: {:?}", cfg.new_size));
            c.size = cfg.new_size;
            c.configured = true;
            self.draw_canvas();
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        log(self.start, format!("seat capability: {cap:?}"));
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let on_pal = &ev.surface == self.pal.wl_surface();
            let on_canvas = self.canvas.as_ref().is_some_and(|c| c.layer.wl_surface() == &ev.surface);
            let who = if on_pal { "pal" } else if on_canvas { "canvas" } else { "other" };
            match ev.kind {
                PointerEventKind::Enter { .. } => {
                    log(self.start, format!("pointer enter {who} @ ({:.1}, {:.1})", ev.position.0, ev.position.1))
                }
                PointerEventKind::Leave { .. } => log(self.start, format!("pointer leave {who}")),
                PointerEventKind::Press { button, .. } => {
                    log(self.start, format!("press {button:#x} on {who} @ ({:.1}, {:.1})", ev.position.0, ev.position.1));
                    if button == BTN_LEFT && on_pal && self.drag.is_none() {
                        self.start_drag(ev.position);
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    log(self.start, format!("release {button:#x} on {who}"));
                    if button == BTN_LEFT {
                        self.end_drag();
                    }
                }
                PointerEventKind::Motion { .. } if self.drag.is_some() => {
                    if on_canvas {
                        // Canvas covers the output from (0, 0): position is output-local.
                        self.motion_by_canvas += 1;
                        self.move_to(ev.position);
                    } else if on_pal {
                        // Implicit grab keeps focus on the pal: surface-local + last committed margin.
                        // Racy: the compositor may not have applied the last margin yet.
                        self.motion_by_pal += 1;
                        let g = (ev.position.0 + self.margin.0 as f64, ev.position.1 + self.margin.1 as f64);
                        self.move_to(g);
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<WpFractionalScaleManagerV1, GlobalData> for App {
    fn event(_: &mut Self, _: &WpFractionalScaleManagerV1, _: wp_fractional_scale_manager_v1::Event, _: &GlobalData, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpFractionalScaleV1, ()> for App {
    fn event(app: &mut Self, _: &WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            log(app.start, format!("fractional preferred scale: {scale}/120 = {:.3}", scale as f64 / 120.0));
            if scale != app.scale120 {
                app.scale120 = scale;
                if app.configured {
                    app.draw_pal();
                }
            }
        }
    }
}

impl Dispatch<WpViewport, ()> for App {
    fn event(_: &mut Self, _: &WpViewport, _: wp_viewport::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl AsMut<SimpleGlobal<WpViewporter, 1>> for App {
    fn as_mut(&mut self) -> &mut SimpleGlobal<WpViewporter, 1> {
        self.viewporter.as_mut().expect("viewporter")
    }
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_layer!(App);
delegate_registry!(App);
delegate_simple!(App, WpViewporter, 1);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
