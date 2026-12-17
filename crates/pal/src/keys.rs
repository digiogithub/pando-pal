//! Presentation keys (ADR 0003, decision Q4 = b; spike S4): a closed list of named keys sent
//! to the focused window through `zwp_virtual_keyboard_v1`, which cosmic-comp offers to
//! unsandboxed clients.
//!
//! Scope is fixed on purpose: [`Key`] has no "any key" or text variant, the keymap only
//! contains these keys, and nothing here reads key names from a model, memory or config.
//! The Wayland connection lives on its own thread, created on the first key.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd;
use std::sync::mpsc;
use std::time::Duration;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// The keys presentation mode may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Right,
    Left,
    PageDown,
    PageUp,
    F5,
    Escape,
    /// `b`: black screen in Impress and most slideshow viewers.
    B,
}

impl Key {
    /// Linux evdev code (xkb keycode − 8).
    fn evdev(self) -> u32 {
        match self {
            Key::Right => 106,
            Key::Left => 105,
            Key::PageDown => 109,
            Key::PageUp => 104,
            Key::F5 => 63,
            Key::Escape => 1,
            Key::B => 48,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Key::Right => "Right",
            Key::Left => "Left",
            Key::PageDown => "Page_Down",
            Key::PageUp => "Page_Up",
            Key::F5 => "F5",
            Key::Escape => "Escape",
            Key::B => "b",
        }
    }
}

/// The xkb keymap uploaded to the compositor: only the keys of [`Key`].
const KEYMAP: &str = "xkb_keymap {
 xkb_keycodes \"pal\" { minimum = 8; maximum = 255; <RGHT> = 114; <LEFT> = 113; <PGDN> = 117; \
<PGUP> = 112; <FK05> = 71; <ESC> = 9; <AB05> = 56; };
 xkb_types \"pal\" { include \"complete\" };
 xkb_compatibility \"pal\" { include \"complete\" };
 xkb_symbols \"pal\" { key <RGHT> {[Right]}; key <LEFT> {[Left]}; key <PGDN> {[Next]}; \
key <PGUP> {[Prior]}; key <FK05> {[F5]}; key <ESC> {[Escape]}; key <AB05> {[b]}; };
};
";

/// Sends [`Key`]s from its own thread. Cheap to clone.
#[derive(Debug, Clone)]
pub struct KeySender {
    tx: mpsc::Sender<Key>,
}

impl KeySender {
    /// Connects to the compositor and checks for the virtual keyboard. Errors when there is
    /// no Wayland display or the compositor does not offer `zwp_virtual_keyboard_v1`.
    pub fn start() -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<Key>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("pal-keys".to_owned())
            .spawn(move || match Keyboard::connect() {
                Ok(mut kb) => {
                    let _ = ready_tx.send(Ok(()));
                    for key in rx {
                        if let Err(e) = kb.press(key) {
                            tracing::warn!(key = key.name(), "presentation key failed: {e}");
                        }
                    }
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        ready_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "virtual keyboard did not start".to_owned())??;
        Ok(Self { tx })
    }

    /// Queues `key`; `false` when the key thread is gone.
    pub fn send(&self, key: Key) -> bool {
        self.tx.send(key).is_ok()
    }
}

struct State;

struct Keyboard {
    queue: wayland_client::EventQueue<State>,
    kb: ZwpVirtualKeyboardV1,
    time: u32,
}

impl Keyboard {
    fn connect() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|e| format!("wayland: {e}"))?;
        let qh = queue.handle();
        let mgr: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor does not offer zwp_virtual_keyboard_v1".to_owned())?;
        let seat: wl_seat::WlSeat = globals
            .bind(&qh, 1..=7, ())
            .map_err(|e| format!("no seat: {e}"))?;
        let kb = mgr.create_virtual_keyboard(&seat, &qh, ());
        let mut file = tempfile_keymap()?;
        let mut bytes = KEYMAP.as_bytes().to_vec();
        bytes.push(0);
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        let size = u32::try_from(bytes.len()).map_err(|e| e.to_string())?;
        // 1 = XKB_V1.
        kb.keymap(1, file.as_fd(), size);
        queue
            .roundtrip(&mut State)
            .map_err(|e| format!("wayland: {e}"))?;
        Ok(Self { queue, kb, time: 0 })
    }

    fn press(&mut self, key: Key) -> Result<(), String> {
        self.time = self.time.wrapping_add(100);
        self.kb.key(self.time, key.evdev(), 1);
        self.kb.key(self.time.wrapping_add(20), key.evdev(), 0);
        self.queue
            .roundtrip(&mut State)
            .map(|_| ())
            .map_err(|e| format!("wayland: {e}"))
    }
}

/// An unlinked file for the keymap (the fd is passed to the compositor).
fn tempfile_keymap() -> Result<File, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let path = dir.join(format!("pal-keymap-{}", std::process::id()));
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let _ = std::fs::remove_file(&path);
    Ok(file)
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_names_every_key() {
        for (k, sym) in [
            (Key::Right, "[Right]"),
            (Key::Left, "[Left]"),
            (Key::PageDown, "[Next]"),
            (Key::PageUp, "[Prior]"),
            (Key::F5, "[F5]"),
            (Key::Escape, "[Escape]"),
            (Key::B, "[b]"),
        ] {
            assert!(KEYMAP.contains(sym), "{k:?}");
            assert!(k.evdev() > 0);
        }
    }
}
