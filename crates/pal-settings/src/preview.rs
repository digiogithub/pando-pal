//! Character preview for the Appearance page: one settled frame rendered with
//! `pal-character` (tiny-skia), converted to straight-alpha RGBA for an image handle.

use pal_character::{CANVAS, Character, Palette};
use pal_config::{Colour, Shape};
use tiny_skia::Pixmap;

/// Preview scale (the canvas is 192 logical px; 1.0 keeps the window small).
pub const SCALE: f32 = 1.0;

/// The palette of a config colour (names are shared).
pub fn palette_of(c: Colour) -> Palette {
    c.as_str().parse().unwrap_or(Palette::Alamo)
}

/// Straight-alpha RGBA frame of the idle character in colour `c`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Renders the idle character in colour `c` and shape `s` (springs settled for one second).
pub fn render(c: Colour, s: Shape) -> Frame {
    let mut ch = Character::new(palette_of(c), 7);
    ch.set_form(s.as_str().parse().unwrap_or_default());
    for _ in 0..30 {
        ch.step(1.0 / 30.0);
    }
    let side = pal_character::pixmap_size(SCALE);
    let Some(mut pm) = Pixmap::new(side, side) else {
        return Frame {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
    };
    ch.render(&mut pm.as_mut(), SCALE);
    // tiny-skia stores premultiplied RGBA; image handles want straight alpha.
    let rgba = pm
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Frame {
        width: side,
        height: side,
        rgba,
    }
}

/// Logical size of the preview, for layout.
pub fn logical_size() -> f32 {
    CANVAS * SCALE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_colour_renders_an_opaque_body() {
        let mut centres = Vec::new();
        for c in Colour::ALL {
            let f = render(c, Shape::Classic);
            assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
            let opaque = f
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] == 255)
                .count();
            assert!(opaque > 1000, "{c:?}: {opaque} opaque pixels");
            // Pixel at the body centre (a bit above the feet).
            let (x, y) = (f.width / 2, (f.height as f32 * 0.7) as u32);
            let i = ((y * f.width + x) * 4) as usize;
            centres.push(f.rgba[i..i + 3].to_vec());
        }
        // Different palettes give different body colours.
        centres.dedup();
        assert_eq!(centres.len(), Colour::ALL.len());
    }

    #[test]
    fn every_shape_renders_its_own_frame() {
        let mut frames: Vec<Vec<u8>> = Shape::ALL
            .into_iter()
            .map(|s| render(Colour::Alamo, s).rgba)
            .collect();
        assert!(frames.iter().all(|f| f.iter().any(|&b| b > 0)));
        frames.dedup();
        assert_eq!(frames.len(), Shape::ALL.len());
    }

    #[test]
    fn palette_names_match_config() {
        for c in Colour::ALL {
            assert_eq!(palette_of(c).name(), c.as_str());
        }
    }
}
