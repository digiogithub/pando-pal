//! Pure helpers for the overlay: geometry, gestures, input-region diffing, pixel format.
//!
//! Nothing here touches Wayland, so everything is unit-tested.

use std::time::Duration;

/// Pointer movement (logical px) after which a press becomes a drag.
pub(crate) const DRAG_THRESHOLD: f64 = 4.0;
/// Edge tolerance (logical px) below which a new input region is not sent.
pub(crate) const REGION_TOLERANCE: i32 = 2;
/// Frame rate while dragging or moving.
pub(crate) const MOVE_FPS: u32 = 60;

/// Layer-shell margins of the canvas (logical px, output-local).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Margin {
    pub left: i32,
    pub top: i32,
}

/// Lowest allowed feet y (output-local px): the feet stay at least this far below the top edge.
pub(crate) const MIN_FEET_Y: i32 = 24;

/// Margins that put the feet at `(x, y)`.
///
/// Horizontally the canvas stays inside the output. Vertically the *feet* are clamped to
/// `[MIN_FEET_Y, height]`, so the canvas may overflow the output (negative top margin, or
/// bottom past the edge): this lets the Pal sit on windows whose top edge is close to the
/// top of the screen (maximised windows) and rest right on the bottom edge.
/// `bounds` is the output logical size; `None` (unknown) only applies the lower limits.
pub(crate) fn margin_for_feet(
    x: f32,
    y: f32,
    feet: (f32, f32),
    canvas: f32,
    bounds: Option<(i32, i32)>,
) -> Margin {
    // `as` saturates and maps NaN to 0, which is an acceptable fallback here.
    let left = (x - feet.0).round() as i32;
    let top = (y - feet.1).round() as i32;
    let size = canvas.round() as i32;
    let feet_y = feet.1.round() as i32;
    let min_top = MIN_FEET_Y - feet_y;
    match bounds {
        Some((w, h)) => Margin {
            left: left.clamp(0, (w - size).max(0)),
            top: top.clamp(min_top, (h - feet_y).max(min_top)),
        },
        None => Margin {
            left: left.max(0),
            top: top.max(min_top),
        },
    }
}

/// Event produced by a [`Gesture`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum GestureEvent {
    /// Feet position (output-local logical px).
    DragStart(f32, f32),
    DragMove(f32, f32),
    Drop(f32, f32),
    Clicked,
}

/// A left-button press on the body, followed through the implicit pointer grab.
///
/// Positions are surface-local while the grab lasts; the global (output-local) pointer is
/// `margin + local`, using the last committed margin (racy by at most one frame, spike S2).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Gesture {
    /// Surface-local pointer position at press time.
    grab: (f64, f64),
    /// Output-local pointer position at press time.
    start: (f64, f64),
    /// Last output-local pointer position.
    last: (f64, f64),
    dragging: bool,
}

fn global(local: (f64, f64), margin: Margin) -> (f64, f64) {
    (
        local.0 + f64::from(margin.left),
        local.1 + f64::from(margin.top),
    )
}

impl Gesture {
    pub(crate) fn press(local: (f64, f64), margin: Margin) -> Self {
        let g = global(local, margin);
        Self {
            grab: local,
            start: g,
            last: g,
            dragging: false,
        }
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// Feet position for the last pointer position: pointer − (grab − feet).
    pub(crate) fn feet(&self, feet: (f32, f32)) -> (f32, f32) {
        (
            (self.last.0 - self.grab.0 + f64::from(feet.0)) as f32,
            (self.last.1 - self.grab.1 + f64::from(feet.1)) as f32,
        )
    }

    pub(crate) fn motion(
        &mut self,
        local: (f64, f64),
        margin: Margin,
        feet: (f32, f32),
    ) -> Option<GestureEvent> {
        self.last = global(local, margin);
        if self.dragging {
            let (x, y) = self.feet(feet);
            return Some(GestureEvent::DragMove(x, y));
        }
        let (dx, dy) = (self.last.0 - self.start.0, self.last.1 - self.start.1);
        if dx.hypot(dy) > DRAG_THRESHOLD {
            self.dragging = true;
            let (x, y) = self.feet(feet);
            return Some(GestureEvent::DragStart(x, y));
        }
        None
    }

    pub(crate) fn release(self, feet: (f32, f32)) -> GestureEvent {
        if self.dragging {
            let (x, y) = self.feet(feet);
            GestureEvent::Drop(x, y)
        } else {
            GestureEvent::Clicked
        }
    }
}

/// Integer rectangle (logical px) of the input region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Scales hit rectangles (canvas coordinates) by the overlay's size factor.
pub(crate) fn scale_rects(rects: &[tiny_skia::Rect], k: f32) -> Vec<tiny_skia::Rect> {
    if (k - 1.0).abs() < f32::EPSILON {
        return rects.to_vec();
    }
    rects
        .iter()
        .filter_map(|r| {
            tiny_skia::Rect::from_xywh(r.x() * k, r.y() * k, r.width() * k, r.height() * k)
        })
        .collect()
}

/// Rounds hit rectangles outward to whole logical pixels, dropping empty ones.
pub(crate) fn quantize_region(rects: &[tiny_skia::Rect]) -> Vec<IRect> {
    rects
        .iter()
        .filter_map(|r| {
            let x0 = r.left().floor() as i32;
            let y0 = r.top().floor() as i32;
            let x1 = r.right().ceil() as i32;
            let y1 = r.bottom().ceil() as i32;
            (x1 > x0 && y1 > y0).then_some(IRect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            })
        })
        .collect()
}

/// True when `new` differs from `old` enough to send a new `wl_region`.
pub(crate) fn region_changed(old: Option<&[IRect]>, new: &[IRect], tol: i32) -> bool {
    let Some(old) = old else { return true };
    if old.len() != new.len() {
        return true;
    }
    old.iter().zip(new).any(|(a, b)| {
        (a.x - b.x).abs() > tol
            || (a.y - b.y).abs() > tol
            || ((a.x + a.w) - (b.x + b.w)).abs() > tol
            || ((a.y + a.h) - (b.y + b.h)).abs() > tol
    })
}

/// tiny-skia premultiplied RGBA bytes → `wl_shm` ARGB8888 (little-endian B, G, R, A), in place.
pub(crate) fn rgba_to_bgra_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

/// Buffer side in pixels for a logical size at a (possibly fractional) scale.
pub(crate) fn buffer_side(canvas: f32, scale: f64) -> u32 {
    (f64::from(canvas) * scale).round().max(1.0) as u32
}

/// Effective output scale: physical mode width over logical width when both are known
/// (gives fractional scales such as 1.25), else the integer `wl_output.scale`.
pub(crate) fn output_scale(
    logical_w: Option<i32>,
    mode: Option<(i32, i32)>,
    rotated: bool,
    int_scale: i32,
) -> f64 {
    if let (Some(lw), Some((mw, mh))) = (logical_w, mode) {
        let phys = if rotated { mh } else { mw };
        if lw > 0 && phys > 0 {
            return (f64::from(phys) / f64::from(lw) * 1000.0).round() / 1000.0;
        }
    }
    f64::from(int_scale.max(1))
}

/// Timer interval for a frame rate; `None` for 0 fps.
pub(crate) fn frame_interval(fps: u32) -> Option<Duration> {
    (fps > 0).then(|| Duration::from_secs_f64(1.0 / f64::from(fps)))
}

#[cfg(test)]
mod tests {

    #[test]
    fn hit_rects_follow_the_size() {
        let r = [
            tiny_skia::Rect::from_xywh(10.0, 20.0, 40.0, 80.0).unwrap_or_else(|| unreachable!())
        ];
        assert_eq!(scale_rects(&r, 1.0), r.to_vec());
        let half = scale_rects(&r, 0.5);
        assert_eq!(half.len(), 1);
        assert!((half[0].x() - 5.0).abs() < 1e-4 && (half[0].bottom() - 50.0).abs() < 1e-4);
    }

    #[test]
    fn size_is_clamped() {
        assert!((crate::clamp_size(0.05) - crate::MIN_SIZE).abs() < f32::EPSILON);
        assert!((crate::clamp_size(3.0) - 1.0).abs() < f32::EPSILON);
        assert!((crate::clamp_size(f32::NAN) - 1.0).abs() < f32::EPSILON);
        let c = crate::OverlayConfig {
            size: 0.5,
            ..Default::default()
        };
        assert!((c.side() - 96.0).abs() < 1e-4);
        assert_eq!(c.scaled_feet(), (48.0, 88.0));
    }

    use super::*;

    const FEET: (f32, f32) = (96.0, 176.0);

    #[test]
    fn margin_puts_feet_at_point() {
        let m = margin_for_feet(500.0, 400.0, FEET, 192.0, Some((1920, 1080)));
        assert_eq!(
            m,
            Margin {
                left: 404,
                top: 224
            }
        );
    }

    #[test]
    fn margin_rounds() {
        let m = margin_for_feet(500.6, 400.4, FEET, 192.0, None);
        assert_eq!(
            m,
            Margin {
                left: 405,
                top: 224
            }
        );
    }

    #[test]
    fn margin_clamps_to_output() {
        // Feet near the top: canvas overflows upwards, feet kept at MIN_FEET_Y.
        let m = margin_for_feet(10.0, 5.0, FEET, 192.0, Some((1920, 1080)));
        assert_eq!(
            m,
            Margin {
                left: 0,
                top: MIN_FEET_Y - 176
            }
        );
        // Perched on a maximised window whose top edge is at y = 40.
        let m = margin_for_feet(960.0, 40.0, FEET, 192.0, Some((1920, 1080)));
        assert_eq!(m.top, 40 - 176);
        // Feet clamped to the bottom edge: canvas overflows downwards.
        let m = margin_for_feet(5000.0, 5000.0, FEET, 192.0, Some((1920, 1080)));
        assert_eq!(
            m,
            Margin {
                left: 1728,
                top: 1080 - 176
            }
        );
        // Resting 8 px above the bottom edge is exact.
        let m = margin_for_feet(500.0, 1072.0, FEET, 192.0, Some((1920, 1080)));
        assert_eq!(m.top, 1072 - 176);
        // Output smaller than the canvas.
        let m = margin_for_feet(500.0, 500.0, FEET, 192.0, Some((100, 100)));
        assert_eq!(
            m,
            Margin {
                left: 0,
                top: 100 - 176
            }
        );
    }

    #[test]
    fn margin_unknown_bounds_only_lower_limits() {
        let m = margin_for_feet(-50.0, 9000.0, FEET, 192.0, None);
        assert_eq!(m, Margin { left: 0, top: 8824 });
        let m = margin_for_feet(f32::NAN, 200.0, FEET, 192.0, None);
        assert_eq!(m.left, 0);
    }

    #[test]
    fn click_without_movement() {
        let mut g = Gesture::press((100.0, 120.0), Margin { left: 10, top: 20 });
        assert_eq!(
            g.motion((102.0, 122.0), Margin { left: 10, top: 20 }, FEET),
            None
        );
        assert!(!g.is_dragging());
        assert_eq!(g.release(FEET), GestureEvent::Clicked);
    }

    #[test]
    fn threshold_is_strict_euclidean() {
        let m = Margin::default();
        let mut g = Gesture::press((0.0, 0.0), m);
        assert_eq!(g.motion((4.0, 0.0), m, FEET), None);
        assert_eq!(g.motion((3.0, 3.0), m, FEET).map(|_| ()), Some(()));
        assert!(g.is_dragging());
    }

    #[test]
    fn drag_reports_feet_relative_to_grab() {
        let m = Margin {
            left: 300,
            top: 200,
        };
        // Grab 20 px left of and 40 px above the feet.
        let mut g = Gesture::press((76.0, 136.0), m);
        // Pointer moves +50, +10 in output space (surface-local, margin unchanged).
        let ev = g.motion((126.0, 146.0), m, FEET);
        assert_eq!(ev, Some(GestureEvent::DragStart(446.0, 386.0)));
        // The director moved the surface: local coords shrink, global stays consistent.
        let m2 = Margin {
            left: 350,
            top: 210,
        };
        let ev = g.motion((86.0, 146.0), m2, FEET);
        assert_eq!(ev, Some(GestureEvent::DragMove(456.0, 396.0)));
        assert_eq!(g.release(FEET), GestureEvent::Drop(456.0, 396.0));
    }

    #[test]
    fn region_quantizes_outward() {
        let r = tiny_skia::Rect::from_ltrb(10.2, 20.7, 30.1, 40.0);
        let q = quantize_region(&r.into_iter().collect::<Vec<_>>());
        assert_eq!(
            q,
            vec![IRect {
                x: 10,
                y: 20,
                w: 21,
                h: 20
            }]
        );
    }

    #[test]
    fn region_diffing() {
        let a = vec![IRect {
            x: 10,
            y: 10,
            w: 100,
            h: 100,
        }];
        assert!(region_changed(None, &a, 1));
        assert!(!region_changed(Some(&a), &a, 1));
        let b = vec![IRect {
            x: 11,
            y: 10,
            w: 100,
            h: 100,
        }];
        assert!(!region_changed(Some(&a), &b, 1));
        let c = vec![IRect {
            x: 10,
            y: 10,
            w: 103,
            h: 100,
        }];
        assert!(region_changed(Some(&a), &c, 1));
        assert!(region_changed(Some(&a), &[], 1));
        let d = vec![a[0], a[0]];
        assert!(region_changed(Some(&a), &d, 1));
    }

    #[test]
    fn rgba_becomes_bgra() {
        let mut buf = vec![1, 2, 3, 4, 10, 20, 30, 40];
        rgba_to_bgra_in_place(&mut buf);
        assert_eq!(buf, vec![3, 2, 1, 4, 30, 20, 10, 40]);
    }

    #[test]
    fn tiny_skia_output_is_premultiplied_argb8888() {
        // Half-transparent pure red, rendered by tiny-skia, must become B=0 G=0 R=128 A=128.
        let mut data = vec![0u8; 4];
        let Some(mut pm) = tiny_skia::PixmapMut::from_bytes(&mut data, 1, 1) else {
            panic!("pixmap");
        };
        pm.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 128));
        rgba_to_bgra_in_place(&mut data);
        assert_eq!(data, vec![0, 0, 128, 128]);
        // As a little-endian u32 this is 0xAARRGGBB, i.e. ARGB8888.
        assert_eq!(
            u32::from_le_bytes([data[0], data[1], data[2], data[3]]),
            0x8080_0000
        );
    }

    #[test]
    fn buffer_sizes() {
        assert_eq!(buffer_side(192.0, 1.0), 192);
        assert_eq!(buffer_side(192.0, 1.25), 240);
        assert_eq!(buffer_side(192.0, 1.5), 288);
        assert_eq!(buffer_side(192.0, 0.0), 1);
    }

    #[test]
    fn output_scales() {
        assert_eq!(output_scale(Some(2752), Some((3440, 1440)), false, 1), 1.25);
        assert_eq!(output_scale(Some(1440), Some((3440, 1440)), true, 1), 1.0);
        assert_eq!(output_scale(None, Some((3440, 1440)), false, 2), 2.0);
        assert_eq!(output_scale(Some(0), None, false, 0), 1.0);
    }

    #[test]
    fn intervals() {
        assert_eq!(frame_interval(0), None);
        assert_eq!(frame_interval(50), Some(Duration::from_millis(20)));
    }
}
