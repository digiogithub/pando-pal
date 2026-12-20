//! Pando Pal character: a small parametric "soft ball with eyes", or one of the other
//! [`Form`]s (cell, wisp, bot, waves, constellation, lumen).
//!
//! Pure crate (no Wayland): states and critically damped springs ([`Character::step`]),
//! anti-aliased tiny-skia rendering ([`Character::render`]), an input-region approximation
//! ([`Character::hit_region`]) and SVG export ([`Character::to_svg`]).
//!
//! Coordinates are canvas logical pixels: the canvas is [`CANVAS`]×[`CANVAS`] and the
//! character's feet (bottom-centre anchor) sit at [`FEET`].

mod character;
mod form;
mod geom;
mod palette;
mod render;
mod rng;
mod spring;
mod state;
mod svg;

pub use character::Character;
pub use form::{Form, UnknownForm};
pub use palette::{BOSQUE, Colors, MARFIL, Palette, Rgb, UnknownPalette};
pub use spring::Spring;
pub use state::{CharState, Inputs, UnknownState};
pub use tiny_skia::Rect;

/// Logical canvas size (square), in logical pixels.
pub const CANVAS: f32 = 192.0;
/// Anchor point (feet, bottom-centre of the body) inside the canvas.
pub const FEET: (f32, f32) = (96.0, 176.0);

/// Pixel size of a square pixmap for `scale` (`ceil(CANVAS * scale)`).
pub fn pixmap_size(scale: f32) -> u32 {
    (CANVAS * scale).ceil().max(1.0) as u32
}
