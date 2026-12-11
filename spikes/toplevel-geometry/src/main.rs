//! Spike: observe other windows' geometry on COSMIC via
//! ext_foreign_toplevel_list_v1 + zcosmic_toplevel_info_v1 (v3).
//!
//! Usage: toplevel-geometry [--seconds N]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use cosmic_protocols::toplevel_info::v1::client::{
    zcosmic_toplevel_handle_v1::{self, ZcosmicToplevelHandleV1},
    zcosmic_toplevel_info_v1::{self, ZcosmicToplevelInfoV1},
};
use wayland_client::{
    event_created_child,
    protocol::{wl_output::{self, WlOutput}, wl_registry::{self, WlRegistry}},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

#[derive(Default)]
struct OutputInfo {
    name: Option<String>,
    scale: i32,
    mode: Option<(i32, i32)>,
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}

#[derive(Default)]
struct Toplevel {
    app_id: String,
    geometry_events: u64,
    window: VecDeque<Instant>,
    max_per_sec: usize,
    closed: bool,
}

struct State {
    start: Instant,
    ext_list: Option<ExtForeignToplevelListV1>,
    cosmic_info: Option<ZcosmicToplevelInfoV1>,
    xdg_mgr: Option<ZxdgOutputManagerV1>,
    outputs: HashMap<u32, (WlOutput, OutputInfo)>, // keyed by wl_output protocol id
    // ext handle protocol id -> toplevel
    toplevels: BTreeMap<u32, Toplevel>,
    // cosmic handle protocol id -> ext handle protocol id
    cosmic_to_ext: HashMap<u32, u32>,
    versions: Vec<(String, u32)>,
}

impl State {
    fn ms(&self) -> u128 {
        self.start.elapsed().as_millis()
    }
    fn output_name(&self, o: &WlOutput) -> String {
        self.outputs
            .get(&o.id().protocol_id())
            .and_then(|(_, i)| i.name.clone())
            .unwrap_or_else(|| format!("wl_output@{}", o.id().protocol_id()))
    }
}

fn main() {
    let mut seconds: Option<u64> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--seconds" {
            seconds = args.next().and_then(|s| s.parse().ok());
        }
    }

    let conn = Connection::connect_to_env().expect("cannot connect to Wayland compositor (set WAYLAND_DISPLAY)");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut st = State {
        start: Instant::now(),
        ext_list: None,
        cosmic_info: None,
        xdg_mgr: None,
        outputs: HashMap::new(),
        toplevels: BTreeMap::new(),
        cosmic_to_ext: HashMap::new(),
        versions: Vec::new(),
    };

    // Two roundtrips: globals, then output info / initial toplevels.
    queue.roundtrip(&mut st).unwrap();
    for (name, v) in &st.versions {
        println!("[{:>6}] bound {name} v{v}", st.ms());
    }
    if st.ext_list.is_none() || st.cosmic_info.is_none() {
        eprintln!("missing required globals (ext_foreign_toplevel_list_v1 / zcosmic_toplevel_info_v1 >= 2)");
        std::process::exit(1);
    }
    queue.roundtrip(&mut st).unwrap();
    if st.outputs.is_empty() {
        println!(
            "[{:>6}] WARNING: compositor advertises no wl_output (all monitors off/disconnected?); \
             geometry/output_enter events need a bound wl_output and will not arrive",
            st.ms()
        );
    }
    for (_, (o, i)) in &st.outputs {
        println!(
            "[{:>6}] output {} (wl_output@{}) mode={:?} scale={} logical_pos={:?} logical_size={:?}",
            st.ms(),
            i.name.as_deref().unwrap_or("?"),
            o.id().protocol_id(),
            i.mode,
            i.scale,
            i.logical_pos,
            i.logical_size
        );
    }

    let deadline = seconds.map(|s| st.start + Duration::from_secs(s));
    loop {
        if let Some(d) = deadline {
            if Instant::now() >= d {
                break;
            }
        }
        queue.dispatch_pending(&mut st).unwrap();
        queue.flush().unwrap();
        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, 100) };
            if r > 0 {
                let _ = guard.read();
            }
        }
        queue.dispatch_pending(&mut st).unwrap();
    }

    println!("\n=== summary after {} ms ===", st.ms());
    println!("toplevels seen: {}", st.toplevels.len());
    let mut global_max = 0;
    for (id, t) in &st.toplevels {
        println!(
            "  ext@{id:<4} app_id={:<40} geometry_events={:<5} max_events_per_sec={:<4}{}",
            t.app_id,
            t.geometry_events,
            t.max_per_sec,
            if t.closed { " (closed)" } else { "" }
        );
        global_max = global_max.max(t.max_per_sec);
    }
    println!("max geometry events/sec for any toplevel: {global_max}");
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(st: &mut Self, reg: &WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "ext_foreign_toplevel_list_v1" => {
                    let v = version.min(1);
                    st.ext_list = Some(reg.bind(name, v, qh, ()));
                    st.versions.push((interface, v));
                }
                "zcosmic_toplevel_info_v1" if version >= 2 => {
                    let v = version.min(3);
                    st.cosmic_info = Some(reg.bind(name, v, qh, ()));
                    st.versions.push((interface, v));
                }
                "zxdg_output_manager_v1" => {
                    let v = version.min(3);
                    let mgr: ZxdgOutputManagerV1 = reg.bind(name, v, qh, ());
                    for (o, _) in st.outputs.values() {
                        mgr.get_xdg_output(o, qh, o.id().protocol_id());
                    }
                    st.xdg_mgr = Some(mgr);
                    st.versions.push((interface, v));
                }
                "wl_output" => {
                    let v = version.min(4);
                    let o: WlOutput = reg.bind(name, v, qh, ());
                    if let Some(mgr) = &st.xdg_mgr {
                        mgr.get_xdg_output(&o, qh, o.id().protocol_id());
                    }
                    st.outputs.insert(o.id().protocol_id(), (o, OutputInfo { scale: 1, ..Default::default() }));
                    st.versions.push((interface, v));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(st: &mut Self, o: &WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, info)) = st.outputs.get_mut(&o.id().protocol_id()) else { return };
        match ev {
            wl_output::Event::Name { name } => info.name = Some(name),
            wl_output::Event::Scale { factor } => info.scale = factor,
            wl_output::Event::Mode { flags, width, height, .. } => {
                if let wayland_client::WEnum::Value(f) = flags {
                    if f.contains(wl_output::Mode::Current) {
                        info.mode = Some((width, height));
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn event(_: &mut Self, _: &ZxdgOutputManagerV1, _: <ZxdgOutputManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(st: &mut Self, _: &ZxdgOutputV1, ev: zxdg_output_v1::Event, out_id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, info)) = st.outputs.get_mut(out_id) else { return };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => info.logical_pos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => info.logical_size = Some((width, height)),
            zxdg_output_v1::Event::Name { name } if info.name.is_none() => info.name = Some(name),
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(st: &mut Self, _: &ExtForeignToplevelListV1, ev: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                let ext_id = toplevel.id().protocol_id();
                println!("[{:>6}] ext@{ext_id} new toplevel", st.ms());
                st.toplevels.insert(ext_id, Toplevel::default());
                if let Some(info) = &st.cosmic_info {
                    let ch: ZcosmicToplevelHandleV1 = info.get_cosmic_toplevel(&toplevel, qh, ext_id);
                    st.cosmic_to_ext.insert(ch.id().protocol_id(), ext_id);
                }
            }
            ext_foreign_toplevel_list_v1::Event::Finished => println!("[{:>6}] ext list finished", st.ms()),
            _ => {}
        }
    }
    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(st: &mut Self, h: &ExtForeignToplevelHandleV1, ev: ext_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let id = h.id().protocol_id();
        let ms = st.ms();
        match ev {
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                println!("[{ms:>6}] ext@{id} app_id={app_id}");
                if let Some(t) = st.toplevels.get_mut(&id) {
                    t.app_id = app_id;
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => println!("[{ms:>6}] ext@{id} title={title:?}"),
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => println!("[{ms:>6}] ext@{id} identifier={identifier}"),
            ext_foreign_toplevel_handle_v1::Event::Done => println!("[{ms:>6}] ext@{id} done"),
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                println!("[{ms:>6}] ext@{id} closed");
                if let Some(t) = st.toplevels.get_mut(&id) {
                    t.closed = true;
                }
                h.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZcosmicToplevelInfoV1, ()> for State {
    fn event(st: &mut Self, _: &ZcosmicToplevelInfoV1, ev: zcosmic_toplevel_info_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zcosmic_toplevel_info_v1::Event::Done = ev {
            println!("[{:>6}] cosmic_info done", st.ms());
        }
    }
    event_created_child!(State, ZcosmicToplevelInfoV1, [
        zcosmic_toplevel_info_v1::EVT_TOPLEVEL_OPCODE => (ZcosmicToplevelHandleV1, 0),
    ]);
}

fn decode_states(raw: &[u8]) -> Vec<&'static str> {
    raw.chunks_exact(4)
        .map(|c| match u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) {
            0 => "maximized",
            1 => "minimized",
            2 => "activated",
            3 => "fullscreen",
            4 => "sticky",
            _ => "unknown",
        })
        .collect()
}

impl Dispatch<ZcosmicToplevelHandleV1, u32> for State {
    fn event(st: &mut Self, _: &ZcosmicToplevelHandleV1, ev: zcosmic_toplevel_handle_v1::Event, ext_id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let ms = st.ms();
        let ext_id = *ext_id;
        match ev {
            zcosmic_toplevel_handle_v1::Event::State { state } => {
                println!("[{ms:>6}] ext@{ext_id} state={:?}", decode_states(&state));
            }
            zcosmic_toplevel_handle_v1::Event::OutputEnter { output } => {
                println!("[{ms:>6}] ext@{ext_id} output_enter {}", st.output_name(&output));
            }
            zcosmic_toplevel_handle_v1::Event::OutputLeave { output } => {
                println!("[{ms:>6}] ext@{ext_id} output_leave {}", st.output_name(&output));
            }
            zcosmic_toplevel_handle_v1::Event::Geometry { output, x, y, width, height } => {
                let oname = st.output_name(&output);
                println!("[{ms:>6}] ext@{ext_id} geometry output={oname} x={x} y={y} w={width} h={height}");
                if let Some(t) = st.toplevels.get_mut(&ext_id) {
                    let now = Instant::now();
                    t.geometry_events += 1;
                    t.window.push_back(now);
                    while let Some(f) = t.window.front() {
                        if now.duration_since(*f) > Duration::from_secs(1) {
                            t.window.pop_front();
                        } else {
                            break;
                        }
                    }
                    t.max_per_sec = t.max_per_sec.max(t.window.len());
                }
            }
            zcosmic_toplevel_handle_v1::Event::Closed => println!("[{ms:>6}] ext@{ext_id} cosmic closed"),
            _ => {}
        }
    }
}
