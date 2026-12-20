//! System tray (StatusNotifierItem via `ksni`): icon = a rendered character frame, menu =
//! Show/Hide, Talk, Colour (radio submenu), Pando folder (radio submenu), Settings…, Quit.
//!
//! The tray is optional. When no `org.kde.StatusNotifierWatcher` is on the session bus (the
//! COSMIC status-area applet is not running, or another desktop without SNI), registration is
//! retried with exponential backoff (2 s .. 60 s) for the daemon's whole life. Menu actions are
//! forwarded to the director through the `sink` callback; model changes come in through
//! [`TrayHandle::update`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ksni::TrayMethods as _;
use pal_character::{CharState, Character, Form, Palette};
use pal_config::{Colour, PandoFolder, Shape};
use pal_overlay::tiny_skia::Pixmap;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// What the tray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    pub visible: bool,
    pub colour: Colour,
    pub shape: Shape,
    pub listening: bool,
    /// Short notice shown in the tooltip (Pando approval pending, voice down, muted).
    pub notice: Option<String>,
    /// Folders Pal can run Pando in (the submenu is hidden when empty).
    pub folders: Vec<PandoFolder>,
    /// Path of the active one.
    pub folder: Option<PathBuf>,
}

/// Menu actions and status reports from the tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    ToggleVisible,
    Talk,
    Colour(Colour),
    /// Run Pando in this folder (`None` = use a running Pando).
    Folder(Option<PathBuf>),
    /// Open the settings window (`pal-settings`).
    Settings,
    Quit,
    /// Registration status (`registered`, `waiting: <reason>`, `off`).
    Status(String),
}

/// Receives tray events (called from ksni's D-Bus task: must not block).
pub type Sink = Arc<dyn Fn(TrayEvent) + Send + Sync>;

/// Icon sizes offered to the host.
const ICON_SIZES: [u32; 2] = [32, 64];
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Palette for a config colour.
pub fn palette_of(c: Colour) -> Palette {
    match c {
        Colour::Alamo => Palette::Alamo,
        Colour::Coral => Palette::Coral,
        Colour::Menta => Palette::Menta,
        Colour::Cielo => Palette::Cielo,
        Colour::Lila => Palette::Lila,
        Colour::Grafito => Palette::Grafito,
    }
}

/// The character form of a config shape (names are shared).
pub fn form_of(s: Shape) -> Form {
    s.as_str().parse().unwrap_or_default()
}

/// Display label of a colour.
pub fn colour_label(c: Colour) -> &'static str {
    match c {
        Colour::Alamo => "Álamo",
        Colour::Coral => "Coral",
        Colour::Menta => "Menta",
        Colour::Cielo => "Cielo",
        Colour::Lila => "Lila",
        Colour::Grafito => "Grafito",
    }
}

/// A `size`×`size` icon of the character, as SNI ARGB32 (network byte order, straight
/// alpha). The frame is cropped to the body so it fills the icon.
pub fn icon_argb(model: &TrayModel, size: u32) -> Vec<u8> {
    let mut ch = Character::new(palette_of(model.colour), 1);
    ch.set_form(form_of(model.shape));
    if model.listening {
        ch.set_state(CharState::Listening);
    }
    // Let the springs settle into the state's pose.
    for _ in 0..30 {
        ch.step(1.0 / 30.0);
    }
    // Body bounds (canvas coords) from the hit region, padded, made square.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for r in ch.hit_region() {
        x0 = x0.min(r.left());
        y0 = y0.min(r.top());
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    let side = ((x1 - x0).max(y1 - y0) * 1.12).max(1.0);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let scale = size as f32 / side;
    let full = pal_character::pixmap_size(scale);
    let mut out = vec![0u8; (size * size * 4) as usize];
    let Some(mut pm) = Pixmap::new(full, full) else {
        return out;
    };
    ch.render(&mut pm.as_mut(), scale);
    let ox = ((cx - side / 2.0) * scale).round() as i64;
    let oy = ((cy - side / 2.0) * scale).round() as i64;
    for y in 0..size {
        for x in 0..size {
            let (sx, sy) = (ox + i64::from(x), oy + i64::from(y));
            if sx < 0 || sy < 0 || sx >= i64::from(full) || sy >= i64::from(full) {
                continue;
            }
            let Some(p) = pm.pixel(sx as u32, sy as u32) else {
                continue;
            };
            let c = p.demultiply();
            let i = ((y * size + x) * 4) as usize;
            out[i] = c.alpha();
            out[i + 1] = c.red();
            out[i + 2] = c.green();
            out[i + 3] = c.blue();
        }
    }
    out
}

struct PalTray {
    model: TrayModel,
    sink: Sink,
}

impl ksni::Tray for PalTray {
    fn id(&self) -> String {
        "pando-pal".into()
    }

    fn title(&self) -> String {
        "Pando Pal".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let state = if self.model.listening {
            "listening"
        } else if self.model.visible {
            "shown"
        } else {
            "hidden"
        };
        ksni::ToolTip {
            title: format!("Pando Pal · {state}"),
            description: self.model.notice.clone().unwrap_or_default(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        ICON_SIZES
            .iter()
            .map(|&s| ksni::Icon {
                width: s as i32,
                height: s as i32,
                data: icon_argb(&self.model, s),
            })
            .collect()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.sink)(TrayEvent::ToggleVisible);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{RadioGroup, RadioItem, StandardItem, SubMenu};
        let selected = Colour::ALL
            .iter()
            .position(|c| *c == self.model.colour)
            .unwrap_or(0);
        let mut items = vec![
            StandardItem {
                label: if self.model.visible { "Hide" } else { "Show" }.into(),
                activate: Box::new(|t: &mut Self| (t.sink)(TrayEvent::ToggleVisible)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Talk".into(),
                activate: Box::new(|t: &mut Self| (t.sink)(TrayEvent::Talk)),
                ..Default::default()
            }
            .into(),
            SubMenu {
                label: "Colour".into(),
                submenu: vec![
                    RadioGroup {
                        selected,
                        select: Box::new(|t: &mut Self, i| {
                            if let Some(c) = Colour::ALL.get(i) {
                                (t.sink)(TrayEvent::Colour(*c));
                            }
                        }),
                        options: Colour::ALL
                            .iter()
                            .map(|c| RadioItem {
                                label: colour_label(*c).into(),
                                ..Default::default()
                            })
                            .collect(),
                    }
                    .into(),
                ],
                ..Default::default()
            }
            .into(),
        ];
        if !self.model.folders.is_empty() {
            items.push(self.folder_menu());
        }
        items.extend([
            StandardItem {
                label: "Settings…".into(),
                activate: Box::new(|t: &mut Self| (t.sink)(TrayEvent::Settings)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|t: &mut Self| (t.sink)(TrayEvent::Quit)),
                ..Default::default()
            }
            .into(),
        ]);
        items
    }
}

impl PalTray {
    /// "Pando folder": one radio entry per folder plus "use a running Pando".
    fn folder_menu(&self) -> ksni::MenuItem<Self> {
        use ksni::menu::{RadioGroup, RadioItem, SubMenu};
        let active = self.model.folder.as_ref();
        SubMenu {
            label: "Pando folder".into(),
            submenu: vec![
                RadioGroup {
                    selected: match active {
                        None => 0,
                        // An active folder missing from the list selects nothing.
                        Some(p) => self
                            .model
                            .folders
                            .iter()
                            .position(|f| f.path == *p)
                            .map_or(usize::MAX, |i| i + 1),
                    },
                    select: Box::new(|t: &mut Self, i| {
                        let folder = match i.checked_sub(1) {
                            None => None,
                            Some(i) => match t.model.folders.get(i) {
                                Some(f) => Some(f.path.clone()),
                                None => return,
                            },
                        };
                        (t.sink)(TrayEvent::Folder(folder));
                    }),
                    options: std::iter::once("None (use a running Pando)".to_owned())
                        // `_` marks a mnemonic in menu labels.
                        .chain(self.model.folders.iter().map(|f| f.name.replace('_', "__")))
                        .map(|label| RadioItem {
                            label,
                            ..Default::default()
                        })
                        .collect(),
                }
                .into(),
            ],
            ..Default::default()
        }
        .into()
    }
}

/// Running tray task. Dropping it without [`shutdown`](Self::shutdown) leaves the task to
/// end with the runtime.
#[derive(Debug)]
pub struct TrayHandle {
    tx: watch::Sender<TrayModel>,
    task: JoinHandle<()>,
}

impl TrayHandle {
    /// Pushes a new model (coalesced).
    pub fn update(&self, model: TrayModel) {
        self.tx.send_if_modified(|m| {
            let changed = *m != model;
            if changed {
                *m = model;
            }
            changed
        });
    }

    /// Unregisters the tray and waits (bounded) for the task to finish.
    pub async fn shutdown(self) {
        let Self { tx, task } = self;
        drop(tx);
        if tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .is_err()
        {
            tracing::warn!("tray did not shut down in time");
        }
    }
}

/// Starts the tray task on the current tokio runtime.
pub fn spawn(model: TrayModel, sink: Sink) -> TrayHandle {
    let (tx, rx) = watch::channel(model);
    let task = tokio::spawn(run(rx, sink));
    TrayHandle { tx, task }
}

async fn run(mut rx: watch::Receiver<TrayModel>, sink: Sink) {
    let mut delay = RETRY_MIN;
    let mut warned = false;
    let handle = loop {
        let model = rx.borrow_and_update().clone();
        let tray = PalTray {
            model,
            sink: sink.clone(),
        };
        match tray.spawn().await {
            Ok(h) => break h,
            Err(e) => {
                if warned {
                    tracing::debug!("tray registration failed: {e}; retrying in {delay:?}");
                } else {
                    tracing::info!(
                        "tray unavailable ({e}); retrying in the background (is the status area applet running?)"
                    );
                    warned = true;
                }
                sink(TrayEvent::Status(format!("waiting: {e}")));
                // Wait out the backoff; model changes only update what the next attempt
                // shows, they do not retry early. A closed channel means shutdown.
                let sleep = tokio::time::sleep(delay);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        _ = &mut sleep => break,
                        changed = rx.changed() => if changed.is_err() {
                            sink(TrayEvent::Status("off".into()));
                            return;
                        },
                    }
                }
                delay = (delay * 2).min(RETRY_MAX);
            }
        }
    };
    tracing::info!("tray registered");
    sink(TrayEvent::Status("registered".into()));
    while rx.changed().await.is_ok() {
        let m = rx.borrow_and_update().clone();
        if handle.update(|t| t.model = m).await.is_none() {
            break;
        }
    }
    handle.shutdown().await;
    sink(TrayEvent::Status("off".into()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_argb_pixels_and_follows_colour() {
        let m = TrayModel {
            visible: true,
            colour: Colour::Menta,
            shape: Shape::Classic,
            listening: false,
            notice: None,
            folders: Vec::new(),
            folder: None,
        };
        for size in ICON_SIZES {
            let px = icon_argb(&m, size);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let opaque = px.chunks(4).filter(|p| p[0] == 255).count();
            // The body fills a good part of the icon.
            assert!(opaque > (size * size / 4) as usize, "{opaque} opaque px");
        }
        // Centre pixel is the body colour, different per palette.
        let centre = |c| {
            let px = icon_argb(
                &TrayModel {
                    colour: c,
                    ..m.clone()
                },
                32,
            );
            let i = ((20 * 32 + 16) * 4) as usize;
            px[i..i + 4].to_vec()
        };
        assert_ne!(centre(Colour::Menta), centre(Colour::Coral));
    }

    #[test]
    fn every_shape_has_a_form_and_icon() {
        for s in Shape::ALL {
            assert_eq!(form_of(s).name(), s.as_str());
            let m = TrayModel {
                visible: true,
                colour: Colour::Alamo,
                shape: s,
                listening: false,
                notice: None,
                folders: Vec::new(),
                folder: None,
            };
            assert!(icon_argb(&m, 24).chunks(4).any(|p| p[0] > 0), "{s:?}");
        }
    }

    #[test]
    fn every_colour_has_a_palette_and_label() {
        for c in Colour::ALL {
            assert_eq!(palette_of(c).name(), c.as_str());
            assert!(!colour_label(c).is_empty());
        }
    }
}
