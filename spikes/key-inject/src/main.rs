//! Spike S4: lists the Wayland globals COSMIC offers to an ordinary (unsandboxed) client and
//! reports the key-injection paths Pal could use. It sends no input unless `--send-right` is
//! given, which presses and releases Right once through `zwp_virtual_keyboard_v1` after a
//! 5 s delay (focus a test window first).

use std::time::Duration;

use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, globals::GlobalListContents};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn event(_: &mut Self, _: &ZwpVirtualKeyboardManagerV1, _: <ZwpVirtualKeyboardManagerV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn event(_: &mut Self, _: &ZwpVirtualKeyboardV1, _: <ZwpVirtualKeyboardV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// Minimal US keymap (xkb text) with the keys presentation mode needs.
const KEYMAP: &str = "xkb_keymap {
 xkb_keycodes \"k\" { minimum = 8; maximum = 255; <RGHT> = 114; <LEFT> = 113; <ESC> = 9; <FK05> = 71; <PGUP> = 112; <PGDN> = 117; <AB05> = 56; };
 xkb_types \"t\" { include \"complete\" };
 xkb_compatibility \"c\" { include \"complete\" };
 xkb_symbols \"s\" { key <RGHT> {[Right]}; key <LEFT> {[Left]}; key <ESC> {[Escape]}; key <FK05> {[F5]}; key <PGUP> {[Prior]}; key <PGDN> {[Next]}; key <AB05> {[b]}; };
};\n";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let send = std::env::args().any(|a| a == "--send-right");
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = wayland_client::globals::registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let mut names: Vec<(String, u32)> = globals.contents().clone_list().into_iter().map(|g| (g.interface, g.version)).collect();
    names.sort();
    let interesting = ["virtual_keyboard", "input_method", "virtual_pointer", "ei", "remote", "screencopy", "image_copy", "keyboard_shortcuts_inhibit"];
    println!("globals offered ({}):", names.len());
    for (n, v) in &names {
        let mark = if interesting.iter().any(|k| n.contains(k)) { "  <--" } else { "" };
        println!("  {n} v{v}{mark}");
    }
    let vk = globals.bind::<ZwpVirtualKeyboardManagerV1, _, _>(&qh, 1..=1, ());
    println!("\nzwp_virtual_keyboard_manager_v1: {}", if vk.is_ok() { "available" } else { "NOT offered" });
    if let (true, Ok(mgr)) = (send, vk) {
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ())?;
        let kb = mgr.create_virtual_keyboard(&seat, &qh, ());
        let path = std::env::temp_dir().join(format!("key-inject-{}.xkb", std::process::id()));
        std::fs::write(&path, KEYMAP.as_bytes().iter().copied().chain([0]).collect::<Vec<u8>>())?;
        let file = std::fs::File::open(&path)?;
        let size = u32::try_from(std::fs::metadata(&path)?.len())?;
        use std::os::fd::AsFd;
        kb.keymap(1, file.as_fd(), size);
        queue.roundtrip(&mut State)?;
        println!("pressing Right in 5 s: focus the target window");
        std::thread::sleep(Duration::from_secs(5));
        // evdev code = xkb keycode - 8 (Right = 106).
        kb.key(0, 106, 1);
        kb.key(20, 106, 0);
        queue.roundtrip(&mut State)?;
        let _ = std::fs::remove_file(&path);
        println!("sent");
    }
    Ok(())
}
