//! Colour palettes (proposal §4.3).

use std::fmt;
use std::str::FromStr;

/// Linear-ish sRGB colour with components in `0..=1` (no alpha).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb {
    /// Red.
    pub r: f32,
    /// Green.
    pub g: f32,
    /// Blue.
    pub b: f32,
}

impl Rgb {
    /// Builds a colour from a `0xRRGGBB` literal.
    pub const fn hex(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xff) as f32 / 255.0,
            g: ((v >> 8) & 0xff) as f32 / 255.0,
            b: (v & 0xff) as f32 / 255.0,
        }
    }

    /// Linear interpolation towards `other` (`t = 0` → self).
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        Rgb {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
        }
    }

    /// Moves the colour towards its own luma grey by `amount` (0..1).
    pub fn desaturate(self, amount: f32) -> Rgb {
        let y = 0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b;
        self.mix(Rgb { r: y, g: y, b: y }, amount)
    }

    /// `#rrggbb` string.
    pub fn to_hex(self) -> String {
        format!(
            "#{:02x}{:02x}{:02x}",
            to_u8(self.r),
            to_u8(self.g),
            to_u8(self.b)
        )
    }

    /// tiny-skia colour with the given alpha.
    pub fn with_alpha(self, a: f32) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(to_u8(self.r), to_u8(self.g), to_u8(self.b), to_u8(a))
    }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Resolved colours of one palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors {
    /// Body base colour.
    pub base: Rgb,
    /// Lower shade.
    pub shade: Rgb,
    /// Gloss highlight.
    pub highlight: Rgb,
    /// Pupil / line ink.
    pub ink: Rgb,
    /// Eye white.
    pub sclera: Rgb,
}

/// Body colour palettes. `FromStr` accepts the config names (`alamo`, `coral`, `menta`,
/// `cielo`, `lila`, `grafito`), case-insensitive; `álamo` is accepted too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Palette {
    /// Pando gold (default).
    #[default]
    Alamo,
    /// Coral.
    Coral,
    /// Mint.
    Menta,
    /// Sky.
    Cielo,
    /// Lilac.
    Lila,
    /// Graphite (dark body, light eyes).
    Grafito,
}

/// Eye ink on light bodies (Pando `bosque`).
pub const BOSQUE: Rgb = Rgb::hex(0x0F2A20);
/// Highlights and eye ink on Grafito (Pando `marfil`).
pub const MARFIL: Rgb = Rgb::hex(0xF4F1E8);

impl Palette {
    /// Every palette, in config order.
    pub const ALL: [Palette; 6] = [
        Palette::Alamo,
        Palette::Coral,
        Palette::Menta,
        Palette::Cielo,
        Palette::Lila,
        Palette::Grafito,
    ];

    /// Config name.
    pub fn name(self) -> &'static str {
        match self {
            Palette::Alamo => "alamo",
            Palette::Coral => "coral",
            Palette::Menta => "menta",
            Palette::Cielo => "cielo",
            Palette::Lila => "lila",
            Palette::Grafito => "grafito",
        }
    }

    /// Resolved colours.
    pub fn colors(self) -> Colors {
        let (base, shade, highlight) = match self {
            Palette::Alamo => (0xE9B949, 0xC68A17, 0xF4F1E8),
            Palette::Coral => (0xFF7A6B, 0xD9503F, 0xFFE3DE),
            Palette::Menta => (0x3DDC97, 0x1FA870, 0xE0FFF1),
            Palette::Cielo => (0x8FB8DE, 0x5A88B5, 0xEEF5FC),
            Palette::Lila => (0xA78BFA, 0x7C5FE0, 0xEFEAFE),
            Palette::Grafito => (0x5B6270, 0x3B414C, 0xD7DBE2),
        };
        let (ink, sclera) = match self {
            // Dark body: light ink on a dark eye, so the eyes read as "glowing".
            Palette::Grafito => (MARFIL, Rgb::hex(0x23272F)),
            _ => (BOSQUE, Rgb::hex(0xFFFDF7)),
        };
        Colors {
            base: Rgb::hex(base),
            shade: Rgb::hex(shade),
            highlight: Rgb::hex(highlight),
            ink,
            sclera,
        }
    }
}

impl fmt::Display for Palette {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Error for an unknown palette name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownPalette(pub String);

impl fmt::Display for UnknownPalette {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown palette {:?} (expected alamo|coral|menta|cielo|lila|grafito)",
            self.0
        )
    }
}

impl std::error::Error for UnknownPalette {}

impl FromStr for Palette {
    type Err = UnknownPalette;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.trim().to_lowercase();
        let key = if lower == "álamo" { "alamo" } else { &lower };
        Palette::ALL
            .into_iter()
            .find(|p| p.name() == key)
            .ok_or_else(|| UnknownPalette(s.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_names() {
        for p in Palette::ALL {
            assert_eq!(p.name().parse::<Palette>(), Ok(p));
            assert_eq!(p.to_string().to_uppercase().parse::<Palette>(), Ok(p));
        }
        assert_eq!(" Álamo ".parse::<Palette>(), Ok(Palette::Alamo));
        assert!("gold".parse::<Palette>().is_err());
        assert!("".parse::<Palette>().is_err());
    }

    #[test]
    fn exact_hex_values() {
        let c = Palette::Alamo.colors();
        assert_eq!(c.base.to_hex(), "#e9b949");
        assert_eq!(c.shade.to_hex(), "#c68a17");
        assert_eq!(c.highlight.to_hex(), "#f4f1e8");
        assert_eq!(c.ink.to_hex(), "#0f2a20");
        let g = Palette::Grafito.colors();
        assert_eq!(g.base.to_hex(), "#5b6270");
        assert_eq!(g.ink.to_hex(), "#f4f1e8");
        assert_eq!(Palette::Lila.colors().shade.to_hex(), "#7c5fe0");
    }
}
