//! Hex colours for user-defined tags.

use egui::Color32;

/// `#rrggbb` or `#rgb`, with or without the hash.
pub fn parse_hex(text: &str) -> Option<Color32> {
    let hex = qk_core::tags::clean_hex(text)?;
    let value = u32::from_str_radix(&hex[1..], 16).ok()?;
    Some(Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8))
}

pub fn to_hex(color: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

/// The twelve colours the new-tag editor offers, muted to sit in the
/// monochrome window.
pub const SUGGESTED: [&str; 12] = [
    "#c9545f", "#c98a4e", "#c4ad57", "#959c5e", "#6f9e76", "#5f9c96", "#6f8fbd", "#8f7cb3", "#a8749f", "#b97186",
    "#a3836a", "#8a8a87",
];

/// The saturation the hue and lightness strips keep a custom colour in; a
/// typed hex is taken as it is.
pub const SATURATION: std::ops::RangeInclusive<f32> = 0.25..=0.55;

/// The lightness the lightness strip spans.
pub const LIGHTNESS: std::ops::RangeInclusive<f32> = 0.28..=0.88;

/// Hue in degrees, saturation and lightness in 0..=1.
pub fn from_hsl(hue: f32, saturation: f32, lightness: f32) -> Color32 {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let h = hue.rem_euclid(360.0) / 60.0;
    let x = chroma * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = lightness - chroma / 2.0;
    let byte = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(byte(r), byte(g), byte(b))
}

/// The inverse of [`from_hsl`].
pub fn to_hsl(color: Color32) -> (f32, f32, f32) {
    let [r, g, b] = [color.r(), color.g(), color.b()].map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;
    let delta = max - min;
    if delta == 0.0 {
        return (0.0, 0.0, lightness);
    }
    let saturation = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    let hue = if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (hue, saturation, lightness)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrips() {
        let color = parse_hex("#6F8FBD").unwrap();
        assert_eq!(color, Color32::from_rgb(0x6f, 0x8f, 0xbd));
        assert_eq!(to_hex(color), "#6f8fbd");
        assert_eq!(parse_hex("abc"), Some(Color32::from_rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_hex("#zzzzzz"), None);
    }

    #[test]
    fn hsl_roundtrips() {
        for hex in SUGGESTED {
            let color = parse_hex(hex).unwrap();
            let (h, s, l) = to_hsl(color);
            let back = from_hsl(h, s, l);
            let close = |a: u8, b: u8| a.abs_diff(b) <= 1;
            assert!(close(back.r(), color.r()) && close(back.g(), color.g()) && close(back.b(), color.b()), "{hex}");
        }
        assert_eq!(from_hsl(0.0, 1.0, 0.5), Color32::from_rgb(255, 0, 0));
        assert_eq!(from_hsl(240.0, 0.0, 0.5), Color32::from_rgb(128, 128, 128));
    }
}
