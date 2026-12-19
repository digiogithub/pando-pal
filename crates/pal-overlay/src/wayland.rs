//! The overlay thread: SCTK state, the layer surface, rendering and pointer input.
//!
//! Built on spike S2 (`spikes/overlay-drag`). Wayland types never leave this module.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm,
    globals::GlobalData,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            EventLoop, LoopHandle, RegistrationToken,
            channel::{self as cchannel, Channel},
            timer::{TimeoutAction, Timer},
        },
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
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
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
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
        wp_viewporter::{self, WpViewporter},
    },
};

use crate::logic::{
    self, Gesture, GestureEvent, IRect, MOVE_FPS, Margin, REGION_TOLERANCE, buffer_side,
    frame_interval, margin_for_feet, quantize_region, region_changed, rgba_to_bgra_in_place,
    scale_rects,
};
use crate::{OutputInfo, OverlayCommand, OverlayConfig, OverlayError, OverlayEvent, Scene};

/// A commit without a frame callback for this long is treated as presented anyway: without
/// a monitor, cosmic-comp never sends frame callbacks (spike S2).
const FRAME_TIMEOUT: Duration = Duration::from_millis(100);
/// After a `MoveFeetTo`, pace at `MOVE_FPS` for this long.
const MOVE_WINDOW: Duration = Duration::from_millis(250);
/// Number of shm buffers per surface (double buffering).
const BUFFERS: usize = 2;
/// Upper bound for `dt` handed to `Scene::step`.
const MAX_DT: f32 = 0.1;

/// The mapped Pal surface. Dropping it destroys the protocol objects, children first.
struct PalSurface {
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    frac: Option<WpFractionalScaleV1>,
    /// Output name: the one the surface was bound to, else the last one it entered.
    output: Option<String>,
    configured: bool,
    frame_pending_since: Option<Instant>,
    /// `wp_fractional_scale_v1` preferred scale × 120.
    scale120: Option<u32>,
    /// Integer fallback (`wl_surface.preferred_buffer_scale` / output scale).
    int_scale: i32,
    region: Option<Vec<IRect>>,
    buffers: Vec<Buffer>,
}

impl PalSurface {
    /// (scale, fractional): fractional uses the viewport, integer uses `buffer_scale`.
    fn scale(&self) -> (f64, bool) {
        if self.frac.is_some() && self.viewport.is_some() {
            (f64::from(self.scale120.unwrap_or(120)) / 120.0, true)
        } else {
            (f64::from(self.int_scale.max(1)), false)
        }
    }
}

impl Drop for PalSurface {
    fn drop(&mut self) {
        if let Some(f) = self.frac.take() {
            f.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        // `layer` drops after this: zwlr_layer_surface_v1, then wl_surface.
    }
}

struct App {
    cfg: OverlayConfig,
    /// Integer logical side of the surface.
    side: u32,
    scene: Box<dyn Scene>,
    events: mpsc::Sender<OverlayEvent>,
    qh: QueueHandle<App>,
    loop_handle: LoopHandle<'static, App>,

    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    viewporter: Option<WpViewporter>,
    frac_mgr: Option<WpFractionalScaleManagerV1>,
    pool: SlotPool,

    surface: Option<PalSurface>,
    target_output: Option<String>,
    margin: Margin,
    /// Last requested feet position (output, x, y), to keep it across a size change.
    feet_at: Option<(String, f32, f32)>,

    pointer: Option<wl_pointer::WlPointer>,
    gesture: Option<Gesture>,

    timer: Option<RegistrationToken>,
    last_step: Instant,
    last_move: Option<Instant>,
    dirty: bool,
    outputs_dirty: bool,
    exit: bool,
}

pub(crate) fn run(
    cfg: OverlayConfig,
    scene: Box<dyn Scene>,
    commands: Channel<OverlayCommand>,
    events: mpsc::Sender<OverlayEvent>,
    ready: mpsc::SyncSender<Result<(), OverlayError>>,
) {
    let (mut event_loop, mut app) = match setup(cfg, scene, commands, events) {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    tracing::info!("overlay running");

    app.after_dispatch();
    while !app.exit {
        if let Err(e) = event_loop.dispatch(None, &mut app) {
            tracing::error!("overlay event loop failed: {e}");
            break;
        }
        app.after_dispatch();
    }
    // Destroy the surface before the connection goes away.
    app.surface = None;
    tracing::info!("overlay stopped");
}

fn setup(
    cfg: OverlayConfig,
    scene: Box<dyn Scene>,
    commands: Channel<OverlayCommand>,
    events: mpsc::Sender<OverlayEvent>,
) -> Result<(EventLoop<'static, App>, App), OverlayError> {
    let conn = Connection::connect_to_env().map_err(|e| {
        OverlayError::Connect(format!(
            "{e} (WAYLAND_DISPLAY={:?}, XDG_RUNTIME_DIR={:?})",
            std::env::var("WAYLAND_DISPLAY").ok(),
            std::env::var("XDG_RUNTIME_DIR").ok()
        ))
    })?;
    let (globals, mut queue) =
        registry_queue_init::<App>(&conn).map_err(|e| OverlayError::Setup(e.to_string()))?;
    let qh = queue.handle();

    let compositor = CompositorState::bind(&globals, &qh)
        .map_err(|_| OverlayError::MissingGlobal("wl_compositor"))?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| OverlayError::MissingGlobal("zwlr_layer_shell_v1"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|_| OverlayError::MissingGlobal("wl_shm"))?;
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, GlobalData).ok();
    let frac_mgr: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, GlobalData).ok();
    tracing::info!(
        "globals: viewporter={}, fractional_scale={}",
        viewporter.is_some(),
        frac_mgr.is_some()
    );

    let side = cfg.side().round().max(1.0) as u32;
    let pool = SlotPool::new((side * side * 4) as usize * BUFFERS, &shm)
        .map_err(|e| OverlayError::Setup(format!("shm pool: {e}")))?;

    let event_loop: EventLoop<'static, App> =
        EventLoop::try_new().map_err(|e| OverlayError::Setup(e.to_string()))?;
    let loop_handle = event_loop.handle();

    let mut app = App {
        cfg,
        side,
        scene,
        events,
        qh: qh.clone(),
        loop_handle: loop_handle.clone(),
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        viewporter,
        frac_mgr,
        pool,
        surface: None,
        target_output: None,
        margin: Margin::default(),
        feet_at: None,
        pointer: None,
        gesture: None,
        timer: None,
        last_step: Instant::now(),
        last_move: None,
        dirty: false,
        outputs_dirty: true,
        exit: false,
    };

    // Two roundtrips: wl_output / xdg_output info arrives after the binds.
    for _ in 0..2 {
        queue
            .roundtrip(&mut app)
            .map_err(|e| OverlayError::Setup(e.to_string()))?;
    }

    WaylandSource::new(conn, queue)
        .insert(loop_handle.clone())
        .map_err(|e| OverlayError::Setup(e.error.to_string()))?;
    loop_handle
        .insert_source(commands, |ev, _, app: &mut App| match ev {
            cchannel::Event::Msg(cmd) => app.command(cmd),
            cchannel::Event::Closed => {
                tracing::debug!("all overlay handles dropped");
                app.exit = true;
            }
        })
        .map_err(|e| OverlayError::Setup(e.error.to_string()))?;

    Ok((event_loop, app))
}

impl App {
    fn emit(&self, ev: OverlayEvent) {
        // The receiver may be gone (daemon shutting down); nothing to do then.
        let _ = self.events.send(ev);
    }

    fn command(&mut self, cmd: OverlayCommand) {
        tracing::trace!("command {cmd:?}");
        match cmd {
            OverlayCommand::Show => {
                if self.surface.is_none() {
                    self.create_surface();
                }
            }
            OverlayCommand::Hide => {
                self.surface = None;
                self.gesture = None;
            }
            OverlayCommand::MoveFeetTo { output, x, y } => self.move_feet(output, x, y),
            OverlayCommand::SetSize(k) => self.set_size(k),
            OverlayCommand::WithScene(f) => {
                f(self.scene.as_mut());
                self.dirty = true;
            }
            OverlayCommand::Redraw => self.dirty = true,
            OverlayCommand::Quit => self.exit = true,
        }
        self.ensure_timer();
    }

    // --- outputs --------------------------------------------------------------------------

    fn output_infos(&self) -> Vec<OutputInfo> {
        self.output_state
            .outputs()
            .filter_map(|o| self.output_state.info(&o))
            .map(|i| {
                let mode = i.modes.iter().find(|m| m.current).map(|m| m.dimensions);
                let rotated = matches!(
                    i.transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                );
                let scale =
                    logic::output_scale(i.logical_size.map(|s| s.0), mode, rotated, i.scale_factor);
                let (x, y) = i.logical_position.unwrap_or(i.location);
                let (width, height) = i.logical_size.unwrap_or_else(|| {
                    let (w, h) = mode.unwrap_or((0, 0));
                    let (w, h) = if rotated { (h, w) } else { (w, h) };
                    let s = i.scale_factor.max(1);
                    (w / s, h / s)
                });
                OutputInfo {
                    name: i.name.clone().unwrap_or_else(|| format!("output-{}", i.id)),
                    x,
                    y,
                    width,
                    height,
                    scale,
                }
            })
            .collect()
    }

    fn find_output(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.output_state.outputs().find(|o| {
            self.output_state
                .info(o)
                .is_some_and(|i| i.name.as_deref() == Some(name))
        })
    }

    fn output_name(&self, output: &wl_output::WlOutput) -> Option<String> {
        self.output_state.info(output).and_then(|i| i.name)
    }

    fn output_bounds(&self, name: &str) -> Option<(i32, i32)> {
        self.output_infos()
            .into_iter()
            .find(|o| o.name == name)
            .filter(|o| o.width > 0 && o.height > 0)
            .map(|o| (o.width, o.height))
    }

    fn after_dispatch(&mut self) {
        if !self.outputs_dirty {
            return;
        }
        self.outputs_dirty = false;
        let list = self.output_infos();
        if list.is_empty() {
            tracing::warn!("no outputs; the compositor picks one if shown, waiting for hotplug");
        } else {
            tracing::info!("outputs: {list:?}");
        }
        self.emit(OverlayEvent::Outputs(list));
        // A target output that just appeared: move there.
        if let (Some(target), Some(s)) = (&self.target_output, &self.surface)
            && s.output.as_deref() != Some(target.as_str())
            && self.find_output(target).is_some()
        {
            tracing::info!("output {target} available; moving the surface there");
            self.recreate_surface();
        }
    }

    // --- surface lifecycle ----------------------------------------------------------------

    fn create_surface(&mut self) {
        let output = self
            .target_output
            .as_deref()
            .and_then(|n| self.find_output(n));
        match (&self.target_output, &output) {
            (Some(n), None) => tracing::warn!("output {n} not found; the compositor picks one"),
            (None, _) => tracing::debug!("no target output yet; the compositor picks one"),
            _ => {}
        }
        let qh = &self.qh;
        let wl = self.compositor.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            wl,
            Layer::Overlay,
            Some("pando-pal"),
            output.as_ref(),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(self.side, self.side);
        layer.set_margin(self.margin.top, 0, 0, self.margin.left);
        // Fractional scale needs the viewport to size the buffer; use both or neither.
        let (viewport, frac) = match (&self.viewporter, &self.frac_mgr) {
            (Some(vp), Some(fm)) => (
                Some(vp.get_viewport(layer.wl_surface(), qh, ())),
                Some(fm.get_fractional_scale(layer.wl_surface(), qh, ())),
            ),
            _ => (None, None),
        };
        layer.commit();
        self.surface = Some(PalSurface {
            layer,
            viewport,
            frac,
            output: output.as_ref().and_then(|o| self.output_name(o)),
            configured: false,
            frame_pending_since: None,
            scale120: None,
            int_scale: 1,
            region: None,
            buffers: Vec::with_capacity(BUFFERS),
        });
        self.dirty = true;
    }

    fn recreate_surface(&mut self) {
        self.gesture = None;
        self.surface = None;
        self.create_surface();
        self.ensure_timer();
    }

    fn set_size(&mut self, size: f32) {
        let size = crate::clamp_size(size);
        if (size - crate::clamp_size(self.cfg.size)).abs() < f32::EPSILON {
            return;
        }
        tracing::debug!("size {size}");
        self.cfg.size = size;
        self.side = self.cfg.side().round().max(1.0) as u32;
        if let Some((output, x, y)) = self.feet_at.clone() {
            let bounds = self.output_bounds(&output);
            self.margin = margin_for_feet(x, y, self.cfg.scaled_feet(), self.cfg.side(), bounds);
        }
        if self.surface.is_some() {
            self.recreate_surface();
        }
    }

    fn move_feet(&mut self, output: String, x: f32, y: f32) {
        let bounds = self.output_bounds(&output);
        let margin = margin_for_feet(x, y, self.cfg.scaled_feet(), self.cfg.side(), bounds);
        self.feet_at = Some((output.clone(), x, y));
        self.margin = margin;
        self.last_move = Some(Instant::now());
        let switch = self
            .surface
            .as_ref()
            .is_some_and(|s| s.output.as_deref() != Some(output.as_str()))
            && self.find_output(&output).is_some();
        self.target_output = Some(output);
        if switch {
            self.recreate_surface();
        } else if let Some(s) = &self.surface {
            // Margin-only commit: valid without a new buffer, cheap (spike S2).
            s.layer.set_margin(margin.top, 0, 0, margin.left);
            s.layer.commit();
        }
    }

    // --- pacing ---------------------------------------------------------------------------

    fn moving(&self) -> bool {
        self.gesture.is_some_and(|g| g.is_dragging())
            || self.last_move.is_some_and(|t| t.elapsed() < MOVE_WINDOW)
    }

    /// Start the frame timer if the surface exists and it is not running. 0 fps when hidden.
    fn ensure_timer(&mut self) {
        if self.timer.is_some() || self.surface.is_none() || self.exit {
            return;
        }
        self.last_step = Instant::now();
        match self
            .loop_handle
            .insert_source(Timer::immediate(), |_, _, app: &mut App| match app.tick() {
                Some(d) => TimeoutAction::ToDuration(d),
                None => {
                    app.timer = None;
                    TimeoutAction::Drop
                }
            }) {
            Ok(t) => self.timer = Some(t),
            Err(e) => tracing::error!("cannot start frame timer: {}", e.error),
        }
    }

    /// One timer tick: step the scene, draw if needed; returns the next interval or `None`
    /// to stop the timer.
    fn tick(&mut self) -> Option<Duration> {
        if self.surface.is_none() || self.exit {
            return None;
        }
        let now = Instant::now();
        let dt = (now - self.last_step).as_secs_f32().min(MAX_DT);
        self.last_step = now;
        let animating = self.scene.step(dt);
        if animating || self.dirty {
            self.draw();
        }
        let moving = self.moving();
        let fps = if moving { MOVE_FPS } else { self.cfg.idle_fps };
        if animating || moving {
            // idle_fps = 0 means "no idle animation"; still finish a pending redraw.
            frame_interval(fps).or_else(|| self.dirty.then_some(FRAME_TIMEOUT))
        } else if self.dirty {
            // Not drawn yet (unconfigured, buffers busy or frame pending): retry soon.
            Some(frame_interval(MOVE_FPS).unwrap_or(FRAME_TIMEOUT))
        } else {
            None
        }
    }

    // --- rendering ------------------------------------------------------------------------

    /// Render and commit one frame. Returns false if it was skipped.
    fn draw(&mut self) -> bool {
        let canvas_logical = self.side as f32;
        let Some(s) = self.surface.as_mut() else {
            return false;
        };
        if !s.configured {
            return false;
        }
        if s.frame_pending_since
            .is_some_and(|t| t.elapsed() < FRAME_TIMEOUT)
        {
            return false;
        }
        let (scale, fractional) = s.scale();
        let px = if fractional {
            buffer_side(canvas_logical, scale)
        } else {
            // Integer scale: the buffer must be an exact multiple of the surface size.
            self.side * scale as u32
        };
        let (pw, stride) = (px as i32, px as i32 * 4);
        s.buffers
            .retain(|b| b.height() == pw && b.stride() == stride);
        let idx = match s
            .buffers
            .iter()
            .position(|b| b.canvas(&mut self.pool).is_some())
        {
            Some(i) => i,
            None if s.buffers.len() < BUFFERS => {
                match self
                    .pool
                    .create_buffer(pw, pw, stride, wl_shm::Format::Argb8888)
                {
                    Ok((b, _)) => {
                        s.buffers.push(b);
                        s.buffers.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!("create_buffer failed: {e}");
                        return false;
                    }
                }
            }
            None => {
                tracing::trace!("both buffers busy; frame skipped");
                return false;
            }
        };
        let Some(data) = s.buffers[idx].canvas(&mut self.pool) else {
            return false;
        };
        data.fill(0);
        {
            let Some(mut pixmap) = tiny_skia::PixmapMut::from_bytes(data, px, px) else {
                tracing::warn!("buffer size mismatch ({px}x{px})");
                return false;
            };
            let size = crate::clamp_size(self.cfg.size);
            self.scene
                .render(&mut pixmap, px as f32 / canvas_logical * size);
        }
        rgba_to_bgra_in_place(data);

        let surface = s.layer.wl_surface();
        match (&s.viewport, fractional) {
            (Some(vp), true) => {
                surface.set_buffer_scale(1);
                vp.set_destination(self.side as i32, self.side as i32);
            }
            _ => surface.set_buffer_scale(scale as i32),
        }

        let size = crate::clamp_size(self.cfg.size);
        let rects = quantize_region(&scale_rects(&self.scene.hit_region(), size));
        if region_changed(s.region.as_deref(), &rects, REGION_TOLERANCE) {
            match Region::new(&self.compositor) {
                Ok(region) => {
                    for r in &rects {
                        region.add(r.x, r.y, r.w, r.h);
                    }
                    // The region state is copied on the request; dropping it is safe.
                    surface.set_input_region(Some(region.wl_region()));
                    tracing::trace!("input region: {rects:?}");
                    s.region = Some(rects);
                }
                Err(e) => tracing::warn!("cannot create input region: {e}"),
            }
        }

        surface.damage_buffer(0, 0, pw, pw);
        surface.frame(&self.qh, surface.clone());
        if let Err(e) = s.buffers[idx].attach_to(surface) {
            tracing::warn!("attach failed: {e:?}");
            return false;
        }
        s.layer.commit();
        s.frame_pending_since = Some(Instant::now());
        self.dirty = false;
        true
    }

    fn is_pal(&self, surface: &wl_surface::WlSurface) -> bool {
        self.surface
            .as_ref()
            .is_some_and(|s| s.layer.wl_surface() == surface)
    }

    fn drag_output(&self) -> String {
        self.surface
            .as_ref()
            .and_then(|s| s.output.clone())
            .or_else(|| self.target_output.clone())
            .unwrap_or_default()
    }

    fn emit_gesture(&self, ev: GestureEvent) {
        let output = self.drag_output();
        self.emit(match ev {
            GestureEvent::DragStart(x, y) => OverlayEvent::DragStart { output, x, y },
            GestureEvent::DragMove(x, y) => OverlayEvent::DragMove { output, x, y },
            GestureEvent::Drop(x, y) => OverlayEvent::Drop { output, x, y },
            GestureEvent::Clicked => OverlayEvent::Clicked,
        });
    }
}

// --- SCTK handlers ------------------------------------------------------------------------

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        factor: i32,
    ) {
        if let Some(s) = self.surface.as_mut()
            && s.layer.wl_surface() == surface
            && s.int_scale != factor
        {
            tracing::debug!("integer scale {factor}");
            s.int_scale = factor;
            self.dirty = true;
            self.ensure_timer();
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(s) = self.surface.as_mut()
            && s.layer.wl_surface() == surface
        {
            s.frame_pending_since = None;
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if self.is_pal(surface) {
            let name = self.output_name(output);
            tracing::debug!("surface entered output {name:?}");
            if let Some(s) = self.surface.as_mut()
                && name.is_some()
            {
                s.output = name;
            }
        }
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_dirty = true;
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_dirty = true;
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_dirty = true;
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.surface.as_ref().is_some_and(|s| &s.layer == layer) {
            tracing::info!("layer surface closed by the compositor");
            self.surface = None;
            self.gesture = None;
            self.emit(OverlayEvent::Closed);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        cfg: LayerSurfaceConfigure,
        serial: u32,
    ) {
        let Some(s) = self.surface.as_mut().filter(|s| &s.layer == layer) else {
            return;
        };
        tracing::debug!("configure #{serial}: {:?}", cfg.new_size);
        s.configured = true;
        s.frame_pending_since = None;
        self.dirty = true;
        self.draw();
        self.ensure_timer();
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(qh, &seat) {
                Ok(p) => self.pointer = Some(p),
                Err(e) => tracing::warn!("cannot get pointer: {e}"),
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer
            && let Some(p) = self.pointer.take()
        {
            p.release();
            self.gesture = None;
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let feet = self.cfg.scaled_feet();
        // Motion is coalesced: only the last DragMove of a frame is emitted.
        let mut pending_move = None;
        for ev in events {
            let on_pal = self.is_pal(&ev.surface);
            match ev.kind {
                PointerEventKind::Press { button, .. }
                    if button == BTN_LEFT && on_pal && self.gesture.is_none() =>
                {
                    self.gesture = Some(Gesture::press(ev.position, self.margin));
                }
                PointerEventKind::Motion { .. } if on_pal => {
                    let margin = self.margin;
                    if let Some(g) = self.gesture.as_mut() {
                        match g.motion(ev.position, margin, feet) {
                            Some(m @ GestureEvent::DragMove(..)) => pending_move = Some(m),
                            Some(other) => self.emit_gesture(other),
                            None => {}
                        }
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    if let Some(g) = self.gesture.take() {
                        if let Some(m) = pending_move.take() {
                            self.emit_gesture(m);
                        }
                        self.emit_gesture(g.release(feet));
                    }
                }
                PointerEventKind::Leave { .. } if on_pal => {
                    // Under the implicit grab, leave only comes after release. If the
                    // compositor broke the grab, end the gesture: drop where it was.
                    if let Some(g) = self.gesture.take()
                        && g.is_dragging()
                    {
                        if let Some(m) = pending_move.take() {
                            self.emit_gesture(m);
                        }
                        self.emit_gesture(g.release(feet));
                    }
                }
                _ => {}
            }
        }
        if let Some(m) = pending_move {
            self.emit_gesture(m);
        }
        if self.gesture.is_some_and(|g| g.is_dragging()) {
            self.ensure_timer();
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<WpFractionalScaleManagerV1, GlobalData> for App {
    fn event(
        _: &mut Self,
        _: &WpFractionalScaleManagerV1,
        _: wp_fractional_scale_manager_v1::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for App {
    fn event(
        app: &mut Self,
        proxy: &WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev
            && let Some(s) = app.surface.as_mut()
            && s.frac.as_ref().is_some_and(|f| f.id() == proxy.id())
            && s.scale120 != Some(scale)
        {
            tracing::debug!("fractional scale {scale}/120");
            s.scale120 = Some(scale);
            app.dirty = true;
            app.ensure_timer();
        }
    }
}

impl Dispatch<WpViewporter, GlobalData> for App {
    fn event(
        _: &mut Self,
        _: &WpViewporter,
        _: wp_viewporter::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpViewport, ()> for App {
    fn event(
        _: &mut Self,
        _: &WpViewport,
        _: wp_viewport::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_layer!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
