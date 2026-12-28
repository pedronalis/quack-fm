//! A sample of a font file, drawn on the worker into a picture: the font is
//! never loaded into the interface.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use egui::{Color32, ColorImage};

/// The specimen: each line at its size in pixels, largest first.
fn lines() -> [(&'static str, f32); 3] {
    [
        ("Aa Gg Rr", 132.0),
        (tr!("The quick brown fox jumps over the lazy dog", "O rato roeu a roupa do rei de Roma"), 44.0),
        ("ABCDEFGHIJKLM abcdefghijklm 0123456789", 28.0),
    ]
}
/// The page is as wide as the widest line, never wider than this.
const MAX_WIDTH: usize = 2048;
const MARGIN: f32 = 56.0;
/// A font file larger than this is not drawn.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;

pub struct Sample {
    pub image: ColorImage,
    pub family: Option<String>,
    pub style: Option<String>,
}

pub fn sample(bytes: &[u8]) -> Result<Sample, String> {
    let font = FontRef::try_from_slice(bytes).map_err(|_| tr!("unreadable font", "fonte ilegível").to_string())?;
    let (family, style) = names(bytes);
    let specimen = lines();
    let lines: Vec<f32> = specimen.iter().map(|&(_, px)| font.as_scaled(PxScale::from(px)).height() * 1.25).collect();
    let height = (MARGIN * 2.0 + lines.iter().sum::<f32>()).ceil() as usize;
    let widest = specimen.iter().map(|&(text, px)| advance(&font, text, px)).fold(0.0, f32::max);
    let width = ((widest + MARGIN * 2.0).ceil() as usize).clamp(1, MAX_WIDTH);
    // A page, like a PDF's: the same in both themes.
    let mut image = ColorImage::new([width, height], vec![Color32::from_rgb(0xfa, 0xf9, 0xf6); width * height]);
    let ink = [0x1b_u8, 0x1b, 0x1a];
    let mut baseline = MARGIN;
    for (&(text, px), line_h) in specimen.iter().zip(&lines) {
        let scaled = font.as_scaled(PxScale::from(px));
        baseline += scaled.ascent() + (line_h - scaled.height()) * 0.5;
        let mut x = MARGIN;
        let mut last = None;
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(previous) = last {
                x += scaled.kern(previous, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(px), point(x, baseline));
            x += scaled.h_advance(id);
            last = Some(id);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, coverage| {
                let (px_x, px_y) = (bounds.min.x as i64 + gx as i64, bounds.min.y as i64 + gy as i64);
                if px_x < 0 || px_y < 0 || px_x as usize >= width || px_y as usize >= height {
                    return;
                }
                let pixel = &mut image.pixels[px_y as usize * width + px_x as usize];
                let mix = |paper: u8, ink: u8| (f32::from(paper) + (f32::from(ink) - f32::from(paper)) * coverage.min(1.0)) as u8;
                *pixel = Color32::from_rgb(mix(pixel.r(), ink[0]), mix(pixel.g(), ink[1]), mix(pixel.b(), ink[2]));
            });
        }
        baseline += line_h - scaled.ascent() - (line_h - scaled.height()) * 0.5;
    }
    Ok(Sample { image, family, style })
}

/// How far `text` runs at `px`, kerning included.
fn advance(font: &FontRef, text: &str, px: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let mut last = None;
    let mut x = 0.0;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(previous) = last {
            x += scaled.kern(previous, id);
        }
        x += scaled.h_advance(id);
        last = Some(id);
    }
    x
}

/// Family and style from the name table, preferring the typographic names.
fn names(bytes: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else { return (None, None) };
    let find = |ids: &[u16]| {
        ids.iter().find_map(|&id| {
            face.names().into_iter().filter(|n| n.name_id == id).find_map(|n| n.to_string()).filter(|s| !s.is_empty())
        })
    };
    use ttf_parser::name_id::{FAMILY, SUBFAMILY, TYPOGRAPHIC_FAMILY, TYPOGRAPHIC_SUBFAMILY};
    (find(&[TYPOGRAPHIC_FAMILY, FAMILY]), find(&[TYPOGRAPHIC_SUBFAMILY, SUBFAMILY]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_sample_and_names_the_family() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Geist-Regular.ttf");
        let bytes = std::fs::read(path).unwrap();
        let sample = sample(&bytes).unwrap();
        assert_eq!(sample.family.as_deref(), Some("Geist"));
        assert!(sample.style.is_some());
        assert!(sample.image.size[0] > 600 && sample.image.size[0] <= MAX_WIDTH);
        // Ink landed on the page.
        assert!(sample.image.pixels.iter().any(|p| p.r() < 0x40));
        assert!(super::sample(b"not a font").is_err());
    }
}
