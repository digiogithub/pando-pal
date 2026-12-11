//! Tracker thread: own Wayland connection, COSMIC toplevel info.
//!
//! Binds `ext_foreign_toplevel_list_v1` (v1), `zcosmic_toplevel_info_v1` (v2..=3), every
//! `wl_output` (v4, including hotplugged ones: `geometry` events reference a `wl_output`, so
//! nothing arrives without one), `zxdg_output_manager_v1` (output logical size, for the
//! multi-output choice) and `ext_workspace_manager_v1` (workspace activity, needed for
//! `ext_workspace_enter/leave` which reference `ext_workspace_handle_v1` objects).
//!
//! After every dispatched batch the thread recomputes each window's [`Toplevel`] snapshot
//! and sends an `Upsert` only when it changed, so bursts are coalesced.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use cosmic_protocols::toplevel_info::v1::client::{
    zcosmic_toplevel_handle_v1::{self, ZcosmicToplevelHandleV1},
    zcosmic_toplevel_info_v1::{self, ZcosmicToplevelInfoV1},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    event_created_child,
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

use crate::{Rect, Toplevel, TrackerEvent, choose_output};

/// Starts the tracker thread and returns its event stream.
///
/// The thread connects to the compositor from the environment (`WAYLAND_DISPLAY`). When the
/// connection fails, the required globals are missing (GNOME, KDE, Flatpak sandbox...) or the
/// connection is lost later, it sends [`TrackerEvent::Unavailable`] and exits. It also exits
/// (silently) when the receiver is dropped, detected on the next send.
pub fn spawn() -> std::io::Result<Receiver<TrackerEvent>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("pal-tracker".into())
        .spawn(move || {
            if let Err(reason) = run(&tx) {
                tracing::warn!(%reason, "window tracking unavailable");
                let _ = tx.send(TrackerEvent::Unavailable(reason));
            }
        })?;
    Ok(rx)
}

/// `Ok(())` = receiver dropped; `Err(reason)` = tracking unavailable.
fn run(tx: &Sender<TrackerEvent>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland connection: {e}"))?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut st = State::new(tx.clone());
    queue
        .roundtrip(&mut st)
        .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;
    if st.ext_list.is_none() {
        return Err("compositor does not advertise ext_foreign_toplevel_list_v1".into());
    }
    if st.cosmic_info.is_none() {
        return Err(
            "compositor does not advertise zcosmic_toplevel_info_v1 >= 2 (not COSMIC, or sandboxed client)"
                .into(),
        );
    }
    tracing::debug!(
        cosmic_info_version = st.cosmic_info.as_ref().map(Proxy::version),
        workspaces = st.ws_mgr.is_some(),
        "window tracker bound"
    );

    loop {
        st.flush();
        if st.receiver_gone {
            return Ok(());
        }
        queue
            .blocking_dispatch(&mut st)
            .map_err(|e| format!("Wayland connection lost: {e}"))?;
    }
}

#[derive(Debug)]
struct OutputEntry {
    global: u32,
    output: WlOutput,
    xdg: Option<ZxdgOutputV1>,
    name: Option<String>,
    xdg_name: Option<String>,
    logical_size: Option<(i32, i32)>,
}

impl OutputEntry {
    fn name(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.xdg_name.clone())
            .unwrap_or_else(|| format!("wl_output@{}", self.output.id().protocol_id()))
    }
}

#[derive(Debug)]
struct Window {
    ext: ExtForeignToplevelHandleV1,
    cosmic: Option<ZcosmicToplevelHandleV1>,
    /// Set by the first ext `done`: before it app_id/title may be incomplete.
    ext_done: bool,
    /// Set by the first cosmic `state` (or the cosmic info `done`): avoids a first `Upsert`
    /// with default state/workspace values that is corrected ~150 ms later.
    cosmic_seen: bool,
    app_id: String,
    title: String,
    activated: bool,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
    sticky: bool,
    activation_seq: u64,
    /// Output-local geometry per `wl_output`.
    geoms: HashMap<ObjectId, Rect>,
    /// `ext_workspace_handle_v1` ids the window is on.
    workspaces: HashSet<ObjectId>,
    last_sent: Option<Toplevel>,
}

#[derive(Debug)]
struct State {
    tx: Sender<TrackerEvent>,
    receiver_gone: bool,
    ext_list: Option<ExtForeignToplevelListV1>,
    cosmic_info: Option<ZcosmicToplevelInfoV1>,
    xdg_mgr: Option<ZxdgOutputManagerV1>,
    ws_mgr: Option<ExtWorkspaceManagerV1>,
    outputs: HashMap<ObjectId, OutputEntry>,
    windows: HashMap<u64, Window>,
    ext_to_id: HashMap<ObjectId, u64>,
    /// `ext_workspace_handle_v1` id -> active.
    workspaces: HashMap<ObjectId, bool>,
    next_id: u64,
    activation_counter: u64,
    pending_closed: Vec<u64>,
}

impl State {
    fn new(tx: Sender<TrackerEvent>) -> Self {
        Self {
            tx,
            receiver_gone: false,
            ext_list: None,
            cosmic_info: None,
            xdg_mgr: None,
            ws_mgr: None,
            outputs: HashMap::new(),
            windows: HashMap::new(),
            ext_to_id: HashMap::new(),
            workspaces: HashMap::new(),
            next_id: 1,
            activation_counter: 0,
            pending_closed: Vec::new(),
        }
    }

    fn send(&mut self, ev: TrackerEvent) {
        if self.tx.send(ev).is_err() {
            self.receiver_gone = true;
        }
    }

    fn snapshot(&self, id: u64, w: &Window) -> Toplevel {
        let geoms: Vec<(String, Rect)> = w
            .geoms
            .iter()
            .filter_map(|(oid, r)| self.outputs.get(oid).map(|o| (o.name(), *r)))
            .collect();
        let chosen = choose_output(&geoms, |name| {
            self.outputs
                .values()
                .find(|o| o.name() == name)
                .and_then(|o| o.logical_size)
        });
        // Unknown workspaces (no manager, or no enter event yet) count as active.
        let on_active_workspace = w.sticky
            || w.workspaces.is_empty()
            || w.workspaces
                .iter()
                .any(|ws| self.workspaces.get(ws).copied().unwrap_or(true));
        Toplevel {
            id,
            app_id: w.app_id.clone(),
            title: w.title.clone(),
            output: chosen.map(|c| c.0.clone()),
            rect: chosen.map(|c| c.1),
            activated: w.activated,
            minimized: w.minimized,
            maximized: w.maximized,
            fullscreen: w.fullscreen,
            sticky: w.sticky,
            on_active_workspace,
            activation_seq: w.activation_seq,
        }
    }

    /// Sends `Upsert` for every changed window, then pending `Closed` events.
    fn flush(&mut self) {
        let mut ids: Vec<u64> = self.windows.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(w) = self.windows.get(&id) else {
                continue;
            };
            if !(w.ext_done && w.cosmic_seen) {
                continue;
            }
            let snap = self.snapshot(id, w);
            if w.last_sent.as_ref() == Some(&snap) {
                continue;
            }
            if let Some(w) = self.windows.get_mut(&id) {
                w.last_sent = Some(snap.clone());
            }
            self.send(TrackerEvent::Upsert(snap));
        }
        for id in std::mem::take(&mut self.pending_closed) {
            self.send(TrackerEvent::Closed(id));
        }
    }

    fn close(&mut self, ext_id: &ObjectId) {
        if let Some(id) = self.ext_to_id.remove(ext_id)
            && let Some(w) = self.windows.remove(&id)
        {
            if let Some(c) = w.cosmic {
                c.destroy();
            }
            w.ext.destroy();
            if w.last_sent.is_some() {
                self.pending_closed.push(id);
            }
        }
    }

    fn add_xdg_output(&mut self, oid: &ObjectId, qh: &QueueHandle<Self>) {
        if let (Some(mgr), Some(entry)) = (&self.xdg_mgr, self.outputs.get_mut(oid))
            && entry.xdg.is_none()
        {
            entry.xdg = Some(mgr.get_xdg_output(&entry.output, qh, oid.clone()));
        }
    }
}

fn decode_states(raw: &[u8]) -> Vec<u32> {
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_ne_bytes(*c))
        .collect()
}

// --- registry / outputs ---

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        st: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "ext_foreign_toplevel_list_v1" if st.ext_list.is_none() => {
                    st.ext_list = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zcosmic_toplevel_info_v1" if version >= 2 && st.cosmic_info.is_none() => {
                    st.cosmic_info = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "ext_workspace_manager_v1" if st.ws_mgr.is_none() => {
                    st.ws_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zxdg_output_manager_v1" if st.xdg_mgr.is_none() => {
                    st.xdg_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                    let ids: Vec<ObjectId> = st.outputs.keys().cloned().collect();
                    for oid in ids {
                        st.add_xdg_output(&oid, qh);
                    }
                }
                "wl_output" => {
                    let output: WlOutput = reg.bind(name, version.min(4), qh, ());
                    let oid = output.id();
                    st.outputs.insert(
                        oid.clone(),
                        OutputEntry {
                            global: name,
                            output,
                            xdg: None,
                            name: None,
                            xdg_name: None,
                            logical_size: None,
                        },
                    );
                    st.add_xdg_output(&oid, qh);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                let gone: Vec<ObjectId> = st
                    .outputs
                    .iter()
                    .filter(|(_, o)| o.global == name)
                    .map(|(k, _)| k.clone())
                    .collect();
                for oid in gone {
                    if let Some(entry) = st.outputs.remove(&oid) {
                        if let Some(x) = entry.xdg {
                            x.destroy();
                        }
                        if entry.output.version() >= 3 {
                            entry.output.release();
                        }
                    }
                    for w in st.windows.values_mut() {
                        w.geoms.remove(&oid);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        st: &mut Self,
        o: &WlOutput,
        ev: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = ev
            && let Some(entry) = st.outputs.get_mut(&o.id())
        {
            entry.name = Some(name);
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: <ZxdgOutputManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, ObjectId> for State {
    fn event(
        st: &mut Self,
        _: &ZxdgOutputV1,
        ev: zxdg_output_v1::Event,
        oid: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = st.outputs.get_mut(oid) else {
            return;
        };
        match ev {
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_size = Some((width, height));
            }
            zxdg_output_v1::Event::Name { name } => entry.xdg_name = Some(name),
            _ => {}
        }
    }
}

// --- toplevels ---

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            let id = st.next_id;
            st.next_id += 1;
            let cosmic = st
                .cosmic_info
                .as_ref()
                .map(|info| info.get_cosmic_toplevel(&toplevel, qh, id));
            st.ext_to_id.insert(toplevel.id(), id);
            st.windows.insert(
                id,
                Window {
                    ext: toplevel,
                    cosmic,
                    ext_done: false,
                    cosmic_seen: false,
                    app_id: String::new(),
                    title: String::new(),
                    activated: false,
                    minimized: false,
                    maximized: false,
                    fullscreen: false,
                    sticky: false,
                    activation_seq: 0,
                    geoms: HashMap::new(),
                    workspaces: HashSet::new(),
                    last_sent: None,
                },
            );
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        st: &mut Self,
        h: &ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let hid = h.id();
        if let ext_foreign_toplevel_handle_v1::Event::Closed = ev {
            st.close(&hid);
            return;
        }
        let Some(w) = st
            .ext_to_id
            .get(&hid)
            .copied()
            .and_then(|id| st.windows.get_mut(&id))
        else {
            return;
        };
        match ev {
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => w.app_id = app_id,
            ext_foreign_toplevel_handle_v1::Event::Title { title } => w.title = title,
            ext_foreign_toplevel_handle_v1::Event::Done => w.ext_done = true,
            _ => {}
        }
    }
}

impl Dispatch<ZcosmicToplevelInfoV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ZcosmicToplevelInfoV1,
        ev: zcosmic_toplevel_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // `done` follows the initial burst of per-toplevel info: release anything that got
        // no `state` event.
        if let zcosmic_toplevel_info_v1::Event::Done = ev {
            for w in st.windows.values_mut() {
                w.cosmic_seen = true;
            }
        }
    }

    // Deprecated v1 `toplevel` event; never sent at v2+, but the handler must exist.
    event_created_child!(State, ZcosmicToplevelInfoV1, [
        zcosmic_toplevel_info_v1::EVT_TOPLEVEL_OPCODE => (ZcosmicToplevelHandleV1, 0),
    ]);
}

impl Dispatch<ZcosmicToplevelHandleV1, u64> for State {
    fn event(
        st: &mut Self,
        _: &ZcosmicToplevelHandleV1,
        ev: zcosmic_toplevel_handle_v1::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(w) = st.windows.get_mut(id) else {
            return;
        };
        match ev {
            zcosmic_toplevel_handle_v1::Event::State { state } => {
                let states = decode_states(&state);
                let has = |s: zcosmic_toplevel_handle_v1::State| states.contains(&(s as u32));
                let was_activated = w.activated;
                w.cosmic_seen = true;
                w.maximized = has(zcosmic_toplevel_handle_v1::State::Maximized);
                w.minimized = has(zcosmic_toplevel_handle_v1::State::Minimized);
                w.activated = has(zcosmic_toplevel_handle_v1::State::Activated);
                w.fullscreen = has(zcosmic_toplevel_handle_v1::State::Fullscreen);
                w.sticky = has(zcosmic_toplevel_handle_v1::State::Sticky);
                if w.activated && !was_activated {
                    st.activation_counter += 1;
                    w.activation_seq = st.activation_counter;
                }
            }
            zcosmic_toplevel_handle_v1::Event::Geometry {
                output,
                x,
                y,
                width,
                height,
            } => {
                w.geoms.insert(output.id(), Rect::new(x, y, width, height));
            }
            zcosmic_toplevel_handle_v1::Event::OutputLeave { output } => {
                w.geoms.remove(&output.id());
            }
            zcosmic_toplevel_handle_v1::Event::ExtWorkspaceEnter { workspace } => {
                w.workspaces.insert(workspace.id());
            }
            zcosmic_toplevel_handle_v1::Event::ExtWorkspaceLeave { workspace } => {
                w.workspaces.remove(&workspace.id());
            }
            _ => {}
        }
    }
}

// --- workspaces ---

impl Dispatch<ExtWorkspaceManagerV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ExtWorkspaceManagerV1,
        ev: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                st.workspaces.insert(workspace.id(), false);
            }
            ext_workspace_manager_v1::Event::Finished => {
                st.ws_mgr = None;
                st.workspaces.clear();
                for w in st.windows.values_mut() {
                    w.workspaces.clear();
                }
            }
            _ => {}
        }
    }

    event_created_child!(State, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for State {
    fn event(
        _: &mut Self,
        g: &ExtWorkspaceGroupHandleV1,
        ev: ext_workspace_group_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_workspace_group_handle_v1::Event::Removed = ev {
            g.destroy();
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for State {
    fn event(
        st: &mut Self,
        h: &ExtWorkspaceHandleV1,
        ev: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_workspace_handle_v1::Event::State { state } => {
                let active = match state {
                    WEnum::Value(s) => s.contains(ext_workspace_handle_v1::State::Active),
                    WEnum::Unknown(bits) => bits & 1 != 0,
                };
                st.workspaces.insert(h.id(), active);
            }
            ext_workspace_handle_v1::Event::Removed => {
                let wid = h.id();
                st.workspaces.remove(&wid);
                for w in st.windows.values_mut() {
                    w.workspaces.remove(&wid);
                }
                h.destroy();
            }
            _ => {}
        }
    }
}
