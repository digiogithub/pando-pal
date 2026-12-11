//! Pure perch logic: no Wayland, no clocks, fully unit-tested.
//!
//! [`Perch`] is fed with [`TrackerEvent`]s and keeps the toplevel table. The director asks it
//! for a [`drop_target`](Perch::drop_target) when the user drops the Pal, stores the result
//! with [`set_perched`](Perch::set_perched), and follows [`anchor`](Perch::anchor) (or the
//! [`PerchEvent::AnchorMoved`] events returned by [`on_event`](Perch::on_event)).
//!
//! Stacking order is not part of the protocol: the window with the highest
//! [`Toplevel::activation_seq`] (ties: highest id, i.e. the newest window) is assumed on top.
//!
//! Anchor rules (`anchor.x = rect.x + ratio * rect.width`, `anchor.y = top edge`):
//! - perched window minimised → `Hidden(Minimized)`;
//! - not on an active workspace → `Hidden(OtherWorkspace)`;
//! - no geometry yet / any more (e.g. no outputs bound) → `Hidden(NoGeometry)`;
//! - another visible window on the same output is fullscreen → `Hidden(FullscreenOther)`;
//! - another visible window on the same output, activated more recently, whose rectangle
//!   (grown by [`OCCLUSION_TOLERANCE_PX`]) contains the anchor → `Hidden(Occluded)`;
//! - otherwise `Visible`.
//!
//! Maximised windows: the top edge is at or under the panel, so the anchor y is
//! `max(rect.y, MAXIMIZED_TOP_INSET_PX)` (output-local; output top = 0). With the current
//! inset of 0 the Pal stands on the maximised window's header, right under the top panel
//! when the panel is not exclusive, or on the window's first header pixel when it is (COSMIC
//! then reports y = panel height). The same top is used to pick drop targets.
//!
//! Interactive resize sends no geometry, so the anchor simply keeps its last value and jumps
//! when the resize ends; the director smooths that with a spring (no `Resizing` state).

use std::collections::HashMap;

use crate::{Rect, Toplevel, TrackerEvent};

/// Max vertical distance between the drop point and a window's top edge.
pub const DROP_TOLERANCE_PX: f32 = 24.0;
/// A more recently activated window occludes the anchor when its rectangle grown by this
/// many pixels contains the anchor point.
pub const OCCLUSION_TOLERANCE_PX: f32 = 4.0;
/// Minimum output-local y of the anchor on a maximised window.
pub const MAXIMIZED_TOP_INSET_PX: f32 = 0.0;

/// Which window the Pal is perched on and where along its top edge (0 = left, 1 = right).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerchTarget {
    pub id: u64,
    pub ratio: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HiddenReason {
    Minimized,
    OtherWorkspace,
    /// Another window on the same output is fullscreen.
    FullscreenOther,
    /// A more recently activated window covers the anchor point.
    Occluded,
    /// The perched window has no known geometry (e.g. no `wl_output` bound).
    NoGeometry,
}

/// Where the Pal's feet go.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum AnchorState {
    /// Output-local logical position of the feet.
    Visible { output: String, x: f32, y: f32 },
    /// Perched, but the perch point cannot be shown right now.
    Hidden(HiddenReason),
    /// Not perched (or the perched window is unknown).
    #[default]
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PerchEvent {
    /// The window the Pal was perched on was closed; the perch is cleared.
    PerchedWindowClosed { id: u64 },
    /// [`Perch::anchor`] changed; carries the new value.
    AnchorMoved(AnchorState),
    /// The tracker gave up; the table and the perch are cleared.
    TrackingUnavailable(String),
}

/// Context for requests: the most recently activated window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWindow {
    pub id: u64,
    pub app_id: String,
    pub title: String,
}

/// Toplevel table + perch state.
#[derive(Debug, Default)]
pub struct Perch {
    windows: HashMap<u64, Toplevel>,
    perched: Option<PerchTarget>,
    last_anchor: AnchorState,
}

fn z_key(t: &Toplevel) -> (u64, u64) {
    (t.activation_seq, t.id)
}

/// Shown on some output: not minimised, on an active workspace, with geometry.
fn is_visible(t: &Toplevel) -> bool {
    !t.minimized && t.on_active_workspace && t.rect.is_some() && t.output.is_some()
}

/// Effective top edge used for perching.
fn top_y(t: &Toplevel, r: &Rect) -> f32 {
    if t.maximized {
        (r.y as f32).max(MAXIMIZED_TOP_INSET_PX)
    } else {
        r.y as f32
    }
}

impl Perch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies a tracker event; returns what the director must react to, in order.
    pub fn on_event(&mut self, ev: TrackerEvent) -> Vec<PerchEvent> {
        let mut out = Vec::new();
        match ev {
            TrackerEvent::Upsert(t) => {
                self.windows.insert(t.id, t);
            }
            TrackerEvent::Closed(id) => {
                self.windows.remove(&id);
                if self.perched.is_some_and(|p| p.id == id) {
                    self.perched = None;
                    out.push(PerchEvent::PerchedWindowClosed { id });
                }
            }
            TrackerEvent::Unavailable(reason) => {
                self.windows.clear();
                self.perched = None;
                out.push(PerchEvent::TrackingUnavailable(reason));
            }
        }
        self.push_anchor_change(&mut out);
        out
    }

    /// Sets or clears the perch. Returns an `AnchorMoved` event when the anchor changed.
    pub fn set_perched(&mut self, target: Option<PerchTarget>) -> Vec<PerchEvent> {
        self.perched = target.map(|t| PerchTarget {
            id: t.id,
            ratio: t.ratio.clamp(0.0, 1.0),
        });
        let mut out = Vec::new();
        self.push_anchor_change(&mut out);
        out
    }

    pub fn perched(&self) -> Option<PerchTarget> {
        self.perched
    }

    pub fn window(&self, id: u64) -> Option<&Toplevel> {
        self.windows.get(&id)
    }

    pub fn windows(&self) -> impl Iterator<Item = &Toplevel> {
        self.windows.values()
    }

    /// Window the Pal would perch on when dropped with its feet at `(x, y)` on `output`:
    /// a visible window on that output whose top edge is within [`DROP_TOLERANCE_PX`]
    /// vertically and with `x` in `[rect.x, rect.x + width]`; the most recently activated
    /// one wins.
    pub fn drop_target(&self, output: &str, x: f32, y: f32) -> Option<PerchTarget> {
        self.windows
            .values()
            .filter(|t| is_visible(t) && t.output.as_deref() == Some(output))
            .filter_map(|t| {
                let r = t.rect?;
                if r.width <= 0 {
                    return None;
                }
                let (left, right) = (r.x as f32, (r.x + r.width) as f32);
                let near_top = (y - top_y(t, &r)).abs() <= DROP_TOLERANCE_PX;
                (near_top && x >= left && x <= right).then(|| (t, (x - left) / r.width as f32))
            })
            .max_by_key(|(t, _)| z_key(t))
            .map(|(t, ratio)| PerchTarget {
                id: t.id,
                ratio: ratio.clamp(0.0, 1.0),
            })
    }

    /// Current anchor of the perched window (see the module docs for the rules).
    pub fn anchor(&self) -> AnchorState {
        let Some(p) = self.perched else {
            return AnchorState::None;
        };
        let Some(t) = self.windows.get(&p.id) else {
            return AnchorState::None;
        };
        if t.minimized {
            return AnchorState::Hidden(HiddenReason::Minimized);
        }
        if !t.on_active_workspace {
            return AnchorState::Hidden(HiddenReason::OtherWorkspace);
        }
        let (Some(output), Some(r)) = (t.output.as_deref(), t.rect) else {
            return AnchorState::Hidden(HiddenReason::NoGeometry);
        };
        let x = r.x as f32 + p.ratio * r.width as f32;
        let y = top_y(t, &r);
        let others = || {
            self.windows
                .values()
                .filter(|o| o.id != t.id && is_visible(o) && o.output.as_deref() == Some(output))
        };
        if others().any(|o| o.fullscreen) {
            return AnchorState::Hidden(HiddenReason::FullscreenOther);
        }
        let occluded = others().any(|o| {
            z_key(o) > z_key(t)
                && o.rect
                    .is_some_and(|or| or.contains_with_tolerance(x, y, OCCLUSION_TOLERANCE_PX))
        });
        if occluded {
            return AnchorState::Hidden(HiddenReason::Occluded);
        }
        AnchorState::Visible {
            output: output.to_string(),
            x,
            y,
        }
    }

    /// The most recently activated window still open, for request context.
    pub fn active_window(&self) -> Option<ActiveWindow> {
        self.windows
            .values()
            .filter(|t| t.activation_seq > 0)
            .max_by_key(|t| z_key(t))
            .map(|t| ActiveWindow {
                id: t.id,
                app_id: t.app_id.clone(),
                title: t.title.clone(),
            })
    }

    fn push_anchor_change(&mut self, out: &mut Vec<PerchEvent>) {
        let now = self.anchor();
        if now != self.last_anchor {
            self.last_anchor = now.clone();
            out.push(PerchEvent::AnchorMoved(now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "DP-1";

    fn win(id: u64, seq: u64, rect: Rect) -> Toplevel {
        Toplevel {
            id,
            app_id: format!("app{id}"),
            title: format!("title {id}"),
            output: Some(OUT.to_string()),
            rect: Some(rect),
            on_active_workspace: true,
            activation_seq: seq,
            ..Default::default()
        }
    }

    fn perch_with(wins: Vec<Toplevel>) -> Perch {
        let mut p = Perch::new();
        for w in wins {
            p.on_event(TrackerEvent::Upsert(w));
        }
        p
    }

    fn visible(x: f32, y: f32) -> AnchorState {
        AnchorState::Visible {
            output: OUT.to_string(),
            x,
            y,
        }
    }

    // ---- drop_target ----

    #[test]
    fn drop_on_top_edge_gives_ratio() {
        let p = perch_with(vec![win(1, 0, Rect::new(100, 200, 400, 300))]);
        let t = p.drop_target(OUT, 200.0, 200.0);
        assert_eq!(t, Some(PerchTarget { id: 1, ratio: 0.25 }));
    }

    #[test]
    fn drop_vertical_tolerance() {
        let p = perch_with(vec![win(1, 0, Rect::new(100, 200, 400, 300))]);
        assert!(p.drop_target(OUT, 300.0, 176.0).is_some());
        assert!(p.drop_target(OUT, 300.0, 224.0).is_some());
        assert!(p.drop_target(OUT, 300.0, 175.0).is_none());
        assert!(p.drop_target(OUT, 300.0, 225.0).is_none());
    }

    #[test]
    fn drop_horizontal_bounds_inclusive() {
        let p = perch_with(vec![win(1, 0, Rect::new(100, 200, 400, 300))]);
        assert_eq!(p.drop_target(OUT, 100.0, 200.0).map(|t| t.ratio), Some(0.0));
        assert_eq!(p.drop_target(OUT, 500.0, 200.0).map(|t| t.ratio), Some(1.0));
        assert!(p.drop_target(OUT, 99.0, 200.0).is_none());
        assert!(p.drop_target(OUT, 501.0, 200.0).is_none());
    }

    #[test]
    fn drop_prefers_most_recently_activated() {
        // Two overlapping windows with nearly the same top edge.
        let p = perch_with(vec![
            win(1, 5, Rect::new(0, 200, 600, 300)),
            win(2, 9, Rect::new(300, 210, 600, 300)),
            win(3, 2, Rect::new(350, 195, 600, 300)),
        ]);
        assert_eq!(p.drop_target(OUT, 400.0, 205.0).map(|t| t.id), Some(2));
        // Only window 1 spans x = 100.
        assert_eq!(p.drop_target(OUT, 100.0, 205.0).map(|t| t.id), Some(1));
    }

    #[test]
    fn drop_ties_prefer_newest_window() {
        let p = perch_with(vec![
            win(1, 0, Rect::new(0, 200, 600, 300)),
            win(7, 0, Rect::new(0, 200, 600, 300)),
        ]);
        assert_eq!(p.drop_target(OUT, 100.0, 200.0).map(|t| t.id), Some(7));
    }

    #[test]
    fn drop_ignores_hidden_and_other_outputs() {
        let mut min = win(1, 9, Rect::new(0, 200, 600, 300));
        min.minimized = true;
        let mut other_ws = win(2, 8, Rect::new(0, 200, 600, 300));
        other_ws.on_active_workspace = false;
        let mut other_out = win(3, 7, Rect::new(0, 200, 600, 300));
        other_out.output = Some("HDMI-A-1".into());
        let mut no_geom = win(4, 6, Rect::new(0, 200, 600, 300));
        no_geom.rect = None;
        let p = perch_with(vec![min, other_ws, other_out, no_geom]);
        assert!(p.drop_target(OUT, 100.0, 200.0).is_none());
        assert_eq!(
            p.drop_target("HDMI-A-1", 100.0, 200.0).map(|t| t.id),
            Some(3)
        );
    }

    #[test]
    fn drop_on_maximized_uses_clamped_top() {
        let mut m = win(1, 1, Rect::new(0, -4, 1920, 1084));
        m.maximized = true;
        let p = perch_with(vec![m]);
        // Raw top is -4 (26 px from y = 22, outside tolerance); the clamped top 0 is 22 px
        // away, inside it.
        assert!(p.drop_target(OUT, 500.0, 22.0).is_some());
    }

    // ---- anchor ----

    #[test]
    fn anchor_follows_geometry() {
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300))]);
        let ev = p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(300.0, 200.0))]);
        let ev = p.on_event(TrackerEvent::Upsert(win(
            1,
            1,
            Rect::new(150, 250, 400, 300),
        )));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(350.0, 250.0))]);
        // Same geometry again: no event.
        let ev = p.on_event(TrackerEvent::Upsert(win(
            1,
            1,
            Rect::new(150, 250, 400, 300),
        )));
        assert!(ev.is_empty());
        // Resize keeps the ratio.
        let ev = p.on_event(TrackerEvent::Upsert(win(
            1,
            1,
            Rect::new(150, 250, 800, 300),
        )));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(550.0, 250.0))]);
    }

    #[test]
    fn anchor_none_when_not_perched_or_unknown() {
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300))]);
        assert_eq!(p.anchor(), AnchorState::None);
        let ev = p.set_perched(Some(PerchTarget { id: 99, ratio: 0.5 }));
        assert!(ev.is_empty());
        assert_eq!(p.anchor(), AnchorState::None);
    }

    #[test]
    fn set_perched_clamps_ratio() {
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300))]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 1.7 }));
        assert_eq!(p.perched().map(|t| t.ratio), Some(1.0));
        assert_eq!(p.anchor(), visible(500.0, 200.0));
        let ev = p.set_perched(None);
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(AnchorState::None)]);
    }

    #[test]
    fn hidden_minimized_and_back() {
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300))]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.0 }));
        let mut m = win(1, 1, Rect::new(100, 200, 400, 300));
        m.minimized = true;
        let ev = p.on_event(TrackerEvent::Upsert(m));
        assert_eq!(
            ev,
            vec![PerchEvent::AnchorMoved(AnchorState::Hidden(
                HiddenReason::Minimized
            ))]
        );
        let ev = p.on_event(TrackerEvent::Upsert(win(
            1,
            2,
            Rect::new(100, 200, 400, 300),
        )));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(100.0, 200.0))]);
    }

    #[test]
    fn hidden_other_workspace() {
        let mut w = win(1, 1, Rect::new(100, 200, 400, 300));
        w.on_active_workspace = false;
        let mut p = perch_with(vec![w]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(
            p.anchor(),
            AnchorState::Hidden(HiddenReason::OtherWorkspace)
        );
    }

    #[test]
    fn minimized_takes_precedence_over_workspace() {
        let mut w = win(1, 1, Rect::new(100, 200, 400, 300));
        w.on_active_workspace = false;
        w.minimized = true;
        let mut p = perch_with(vec![w]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), AnchorState::Hidden(HiddenReason::Minimized));
    }

    #[test]
    fn hidden_no_geometry() {
        let mut w = win(1, 1, Rect::new(100, 200, 400, 300));
        w.rect = None;
        w.output = None;
        let mut p = perch_with(vec![w]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), AnchorState::Hidden(HiddenReason::NoGeometry));
    }

    #[test]
    fn hidden_fullscreen_other_same_output_only() {
        let mut fs = win(2, 0, Rect::new(0, 0, 1920, 1080));
        fs.fullscreen = true;
        let mut p = perch_with(vec![win(1, 5, Rect::new(100, 200, 400, 300)), fs.clone()]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(
            p.anchor(),
            AnchorState::Hidden(HiddenReason::FullscreenOther)
        );
        // Fullscreen window minimised -> visible again.
        fs.minimized = true;
        p.on_event(TrackerEvent::Upsert(fs.clone()));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
        // Fullscreen on another output -> irrelevant.
        fs.minimized = false;
        fs.output = Some("HDMI-A-1".into());
        p.on_event(TrackerEvent::Upsert(fs));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
    }

    #[test]
    fn perched_window_itself_fullscreen_is_visible() {
        let mut w = win(1, 1, Rect::new(0, 0, 1920, 1080));
        w.fullscreen = true;
        let mut p = perch_with(vec![w]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), visible(960.0, 0.0));
    }

    #[test]
    fn occlusion_by_more_recent_window() {
        let mut p = perch_with(vec![
            win(1, 1, Rect::new(100, 200, 400, 300)),
            // Covers the anchor (300, 200) but was activated earlier: below, no occlusion.
            win(2, 0, Rect::new(250, 100, 200, 200)),
        ]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
        // Window 2 gets activated -> on top -> occludes.
        let ev = p.on_event(TrackerEvent::Upsert(win(
            2,
            2,
            Rect::new(250, 100, 200, 200),
        )));
        assert_eq!(
            ev,
            vec![PerchEvent::AnchorMoved(AnchorState::Hidden(
                HiddenReason::Occluded
            ))]
        );
        // Moved away beyond the tolerance -> visible again.
        let ev = p.on_event(TrackerEvent::Upsert(win(
            2,
            2,
            Rect::new(305, 100, 200, 200),
        )));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(300.0, 200.0))]);
    }

    #[test]
    fn occlusion_tolerance() {
        let mut p = perch_with(vec![
            win(1, 1, Rect::new(100, 200, 400, 300)),
            // Bottom edge 3 px above the anchor (y = 197): within 4 px tolerance.
            win(2, 2, Rect::new(200, 0, 300, 197)),
        ]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), AnchorState::Hidden(HiddenReason::Occluded));
        // 6 px above: outside tolerance.
        p.on_event(TrackerEvent::Upsert(win(2, 2, Rect::new(200, 0, 300, 194))));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
    }

    #[test]
    fn occluder_must_be_visible_and_same_output() {
        let mut occ = win(2, 9, Rect::new(0, 0, 1920, 1080));
        occ.minimized = true;
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300)), occ.clone()]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
        occ.minimized = false;
        occ.on_active_workspace = false;
        p.on_event(TrackerEvent::Upsert(occ.clone()));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
        occ.on_active_workspace = true;
        occ.output = Some("HDMI-A-1".into());
        p.on_event(TrackerEvent::Upsert(occ));
        assert_eq!(p.anchor(), visible(300.0, 200.0));
    }

    #[test]
    fn maximized_anchor_clamped_to_output_top() {
        let mut m = win(1, 1, Rect::new(0, -6, 1920, 1086));
        m.maximized = true;
        let mut p = perch_with(vec![m]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), visible(960.0, MAXIMIZED_TOP_INSET_PX));
        // Maximised under an exclusive 32 px panel: top edge used as is.
        let mut m = win(1, 1, Rect::new(0, 32, 1920, 1048));
        m.maximized = true;
        p.on_event(TrackerEvent::Upsert(m));
        assert_eq!(p.anchor(), visible(960.0, 32.0));
    }

    // ---- closed / unavailable ----

    #[test]
    fn closing_perched_window_reports_and_clears() {
        let mut p = perch_with(vec![
            win(1, 1, Rect::new(100, 200, 400, 300)),
            win(2, 2, Rect::new(900, 200, 400, 300)),
        ]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        let ev = p.on_event(TrackerEvent::Closed(1));
        assert_eq!(
            ev,
            vec![
                PerchEvent::PerchedWindowClosed { id: 1 },
                PerchEvent::AnchorMoved(AnchorState::None),
            ]
        );
        assert!(p.perched().is_none());
        assert!(p.window(1).is_none());
    }

    #[test]
    fn closing_other_window_is_silent_unless_it_occluded() {
        let mut p = perch_with(vec![
            win(1, 1, Rect::new(100, 200, 400, 300)),
            win(2, 2, Rect::new(900, 200, 400, 300)),
            win(3, 3, Rect::new(200, 100, 400, 300)),
        ]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        assert_eq!(p.anchor(), AnchorState::Hidden(HiddenReason::Occluded));
        assert!(p.on_event(TrackerEvent::Closed(2)).is_empty());
        let ev = p.on_event(TrackerEvent::Closed(3));
        assert_eq!(ev, vec![PerchEvent::AnchorMoved(visible(300.0, 200.0))]);
        assert_eq!(p.perched().map(|t| t.id), Some(1));
    }

    #[test]
    fn unavailable_clears_everything() {
        let mut p = perch_with(vec![win(1, 1, Rect::new(100, 200, 400, 300))]);
        p.set_perched(Some(PerchTarget { id: 1, ratio: 0.5 }));
        let ev = p.on_event(TrackerEvent::Unavailable("no globals".into()));
        assert_eq!(
            ev,
            vec![
                PerchEvent::TrackingUnavailable("no globals".into()),
                PerchEvent::AnchorMoved(AnchorState::None),
            ]
        );
        assert_eq!(p.windows().count(), 0);
        assert!(p.active_window().is_none());
    }

    // ---- active window ----

    #[test]
    fn active_window_is_most_recent_activation() {
        let mut p = perch_with(vec![
            win(1, 3, Rect::new(0, 0, 10, 10)),
            win(2, 7, Rect::new(0, 0, 10, 10)),
            win(3, 0, Rect::new(0, 0, 10, 10)),
        ]);
        let a = p.active_window();
        assert_eq!(a.as_ref().map(|a| a.id), Some(2));
        assert_eq!(a.map(|a| a.app_id), Some("app2".to_string()));
        p.on_event(TrackerEvent::Closed(2));
        assert_eq!(p.active_window().map(|a| a.id), Some(1));
        p.on_event(TrackerEvent::Closed(1));
        assert!(p.active_window().is_none());
    }
}
