//! Window tracker for Pando Pal.
//!
//! Two halves:
//!
//! - [`spawn`]: a thread with its own Wayland connection that binds
//!   `ext_foreign_toplevel_list_v1` + `zcosmic_toplevel_info_v1` (v2/v3), every `wl_output`
//!   and `ext_workspace_manager_v1`, and emits [`TrackerEvent`]s. COSMIC only; on any other
//!   compositor (or inside a sandbox) it emits [`TrackerEvent::Unavailable`] and exits.
//! - [`perch`]: pure logic (no Wayland) that keeps the toplevel table and answers "where can
//!   the Pal perch" and "where is its anchor now".
//!
//! Coordinates are output-local logical pixels plus the output name (`wl_output.name`), the
//! same space as the COSMIC `geometry` event and layer-shell margins.

pub mod perch;
mod wayland;

pub use wayland::spawn;

/// Rectangle in output-local logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// True when `(px, py)` lies inside the rectangle grown by `tolerance` on every side.
    pub fn contains_with_tolerance(&self, px: f32, py: f32, tolerance: f32) -> bool {
        let (x0, y0) = (self.x as f32 - tolerance, self.y as f32 - tolerance);
        let (x1, y1) = (
            (self.x + self.width) as f32 + tolerance,
            (self.y + self.height) as f32 + tolerance,
        );
        px >= x0 && px <= x1 && py >= y0 && py <= y1
    }

    /// Area of the intersection with `(0, 0, w, h)`.
    fn visible_area(&self, w: i32, h: i32) -> i64 {
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = (self.x + self.width).min(w);
        let y1 = (self.y + self.height).min(h);
        if x1 <= x0 || y1 <= y0 {
            0
        } else {
            i64::from(x1 - x0) * i64::from(y1 - y0)
        }
    }
}

/// Snapshot of one toplevel window.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Toplevel {
    /// Tracker-assigned id, unique for the lifetime of the tracker thread (never reused).
    pub id: u64,
    pub app_id: String,
    pub title: String,
    /// Output whose geometry is reported in `rect` (see [`choose_output`]).
    pub output: Option<String>,
    /// Window rectangle on `output`, output-local logical pixels, includes the SSD header.
    pub rect: Option<Rect>,
    pub activated: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub sticky: bool,
    /// Whether the window is on an active workspace. `true` when unknown.
    pub on_active_workspace: bool,
    /// Activation order: the value of a tracker-wide counter taken each time the window
    /// becomes activated. Higher = activated more recently = assumed on top (the protocol
    /// gives no stacking order). `0` = never seen activated since the tracker started.
    pub activation_seq: u64,
}

/// Events emitted by the tracker thread.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackerEvent {
    /// A toplevel appeared or changed (full snapshot).
    Upsert(Toplevel),
    /// A toplevel was closed.
    Closed(u64),
    /// Tracking is not possible (missing globals, no Wayland, connection lost). The tracker
    /// thread exits right after sending this.
    Unavailable(String),
}

/// Chooses the output for a window that intersects several outputs.
///
/// `geoms` holds one output-local rectangle per output (as sent by COSMIC);
/// `size_of(name)` returns the logical size of an output when known. Rules, in order:
/// 1. the output that contains the window's top-edge centre (`x + w/2`, `y`);
/// 2. the output with the largest visible area of the window;
/// 3. the first entry by output name.
///
/// With an unknown output size, rule 1 only requires the point to be non-negative.
pub fn choose_output<F>(geoms: &[(String, Rect)], size_of: F) -> Option<&(String, Rect)>
where
    F: Fn(&str) -> Option<(i32, i32)>,
{
    let contains_top_centre = |(name, r): &(String, Rect)| {
        let cx = r.x as f32 + r.width as f32 / 2.0;
        let y = r.y as f32;
        match size_of(name) {
            Some((w, h)) => cx >= 0.0 && cx < w as f32 && y >= 0.0 && y < h as f32,
            None => cx >= 0.0 && y >= 0.0,
        }
    };
    let mut sorted: Vec<&(String, Rect)> = geoms.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(g) = sorted.iter().find(|g| contains_top_centre(g)) {
        return Some(g);
    }
    let best_area = sorted
        .iter()
        .filter_map(|g| size_of(&g.0).map(|(w, h)| (g, g.1.visible_area(w, h))))
        .filter(|(_, a)| *a > 0)
        // max_by_key keeps the last maximum; iterate reversed to keep the first by name.
        .rev()
        .max_by_key(|(_, a)| *a)
        .map(|(g, _)| *g);
    best_area.or_else(|| sorted.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(name: &str, r: Rect) -> (String, Rect) {
        (name.to_string(), r)
    }

    #[test]
    fn single_output_is_chosen() {
        let geoms = vec![g("DP-1", Rect::new(100, 100, 400, 300))];
        let c = choose_output(&geoms, |_| Some((1920, 1080)));
        assert_eq!(c.map(|c| c.0.as_str()), Some("DP-1"));
    }

    #[test]
    fn output_with_top_edge_centre_wins() {
        // Window spans DP-1 (1920 wide, left) and HDMI-A-1 (right). Centre x on DP-1 is
        // 1800 + 300 = 2100 -> outside DP-1; on HDMI-A-1 it is -120 + 300 = 180 -> inside.
        let geoms = vec![
            g("DP-1", Rect::new(1800, 200, 600, 400)),
            g("HDMI-A-1", Rect::new(-120, 200, 600, 400)),
        ];
        let c = choose_output(&geoms, |_| Some((1920, 1080)));
        assert_eq!(c.map(|c| c.0.as_str()), Some("HDMI-A-1"));

        // Mirror: centre lands on DP-1.
        let geoms = vec![
            g("HDMI-A-1", Rect::new(-500, 200, 600, 400)),
            g("DP-1", Rect::new(1420, 200, 600, 400)),
        ];
        let c = choose_output(&geoms, |_| Some((1920, 1080)));
        assert_eq!(c.map(|c| c.0.as_str()), Some("DP-1"));
    }

    #[test]
    fn falls_back_to_largest_visible_area() {
        // Top edge above both outputs (y < 0): no output contains the top-centre.
        let geoms = vec![
            g("A", Rect::new(1700, -50, 400, 300)), // 220 x 250 visible
            g("B", Rect::new(-220, -50, 400, 300)), // 180 x 250 visible
        ];
        let c = choose_output(&geoms, |_| Some((1920, 1080)));
        assert_eq!(c.map(|c| c.0.as_str()), Some("A"));
    }

    #[test]
    fn unknown_sizes_fall_back_to_name_order() {
        let geoms = vec![
            g("B", Rect::new(-10, -10, 4, 4)),
            g("A", Rect::new(-10, -10, 4, 4)),
        ];
        let c = choose_output(&geoms, |_| None);
        assert_eq!(c.map(|c| c.0.as_str()), Some("A"));
        assert!(choose_output(&[], |_| None).is_none());
    }

    #[test]
    fn rect_tolerance() {
        let r = Rect::new(10, 10, 100, 50);
        assert!(r.contains_with_tolerance(10.0, 10.0, 0.0));
        assert!(!r.contains_with_tolerance(7.0, 10.0, 0.0));
        assert!(r.contains_with_tolerance(7.0, 10.0, 4.0));
        assert!(!r.contains_with_tolerance(115.0, 30.0, 4.0));
    }
}
