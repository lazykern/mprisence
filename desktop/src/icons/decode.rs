//! Turns untrusted picture bytes into pixels of the size asked for.

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use egui::ColorImage;
use image::imageops::FilterType;
use resvg::{tiny_skia, usvg};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_ALLOC: u64 = 64 * 1024 * 1024;

pub fn read_capped(path: &Path) -> Option<Vec<u8>> {
    // A pipe or device would never end.
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// A picture fitted into `px` by `px` with its shape kept. `square` cuts the
/// middle out first, as Discord does.
pub fn picture(bytes: &[u8], px: u32, square: bool) -> Option<ColorImage> {
    if image::guess_format(bytes).is_ok() {
        raster(bytes, px, square)
    } else {
        svg(bytes, px)
    }
}

/// A website icon as a row shows it. The pictures are a logo on a black square
/// made for Discord's round badge, so the margin is cut and the corners rounded.
pub fn filled_tile(bytes: &[u8], px: u32) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    let margin = img
        .enumerate_pixels()
        .filter(|(_, _, p)| p[3] > 0 && p.0[..3].iter().any(|c| *c > 32))
        .map(|(x, y, _)| x.min(y).min(width - 1 - x).min(height - 1 - y))
        .min()?;
    let cut = image::imageops::crop_imm(
        &img,
        margin,
        margin,
        width - 2 * margin,
        height - 2 * margin,
    );
    let mut tile = image::imageops::resize(&*cut, px, px, FilterType::Lanczos3);
    // The same rounding as the letter tile.
    let radius = px as f32 * 0.23;
    for (x, y, pixel) in tile.enumerate_pixels_mut() {
        let past = |at: u32| {
            let at = at as f32 + 0.5;
            (radius - at).max(at - (px as f32 - radius)).max(0.0)
        };
        let cover = (radius - past(x).hypot(past(y)) + 0.5).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * cover).round() as u8;
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [px as usize; 2],
        tile.as_raw(),
    ))
}

fn raster(bytes: &[u8], px: u32, square: bool) -> Option<ColorImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut img = reader.decode().ok()?;
    if square {
        let side = img.width().min(img.height());
        img = img.crop_imm(
            (img.width() - side) / 2,
            (img.height() - side) / 2,
            side,
            side,
        );
    }
    if img.width() > px || img.height() > px {
        img = img.resize(px, px, FilterType::Lanczos3);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

fn svg(bytes: &[u8], px: u32) -> Option<ColorImage> {
    // An SVG may name other files. None of them is opened.
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_: &str, _: Arc<Vec<u8>>, _: &usvg::Options, _| None),
            resolve_string: Box::new(|_: &str, _: &usvg::Options, _| None),
        },
    };
    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default(), &resolvers).ok()?;
    let size = tree.size();
    let scale = px as f32 / size.width().max(size.height());
    let side = |length: f32| ((length * scale).round() as u32).clamp(1, px);
    let mut pixmap = tiny_skia::Pixmap::new(side(size.width()), side(size.height()))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let size = [pixmap.width() as usize, pixmap.height() as usize];
    Some(ColorImage::from_rgba_premultiplied(size, pixmap.data()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    const WIDE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#ff0000"/></svg>"##;

    #[test]
    fn a_picture_keeps_its_shape_and_an_svg_is_drawn_at_the_size_asked() {
        let size = |bytes: &[u8], square| picture(bytes, 52, square).map(|i| i.resolution());
        assert_eq!(size(&png(200, 100), false), Some([52, 26]));
        assert_eq!(size(&png(200, 100), true), Some([52, 52]));
        assert_eq!(size(WIDE_SVG.as_bytes(), false), Some([52, 26]));
        let drawn = picture(WIDE_SVG.as_bytes(), 52, false).unwrap();
        assert_eq!(drawn[(25, 13)], egui::Color32::RED);
    }

    #[test]
    fn a_broken_or_oversized_picture_gives_nothing() {
        for bytes in [
            b"<svg".to_vec(),
            b"not a picture".to_vec(),
            vec![0x1f, 0x8b, 8, 0, 0, 0],
            png(5000, 1),
            png(16, 16)[..20].to_vec(),
        ] {
            assert!(picture(&bytes, 52, false).is_none());
        }
    }

    #[test]
    fn a_website_tile_loses_its_margin_evenly_and_has_round_corners() {
        let mut badge = image::RgbaImage::from_pixel(100, 100, image::Rgba([0, 0, 0, 255]));
        for (x, y, pixel) in badge.enumerate_pixels_mut() {
            if (20..80).contains(&x) && (35..65).contains(&y) {
                *pixel = image::Rgba([255, 0, 0, 255]);
            }
        }
        let mut bytes = Vec::new();
        badge
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let tile = filled_tile(&bytes, 60).unwrap();
        assert_eq!(tile.resolution(), [60, 60]);
        assert_eq!(tile[(2, 30)], egui::Color32::RED);
        assert_eq!(tile[(30, 3)], egui::Color32::BLACK);
        assert_eq!(tile[(0, 0)], egui::Color32::TRANSPARENT);
    }

    #[test]
    fn a_file_named_inside_an_svg_is_not_read() {
        let dir = std::env::temp_dir().join(format!("mprisence-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("other.svg");
        std::fs::write(&other, WIDE_SVG).unwrap();
        let outer = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><image width="20" height="10" href="{}"/></svg>"#,
            other.display()
        );
        let drawn = picture(outer.as_bytes(), 20, false);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(drawn
            .unwrap()
            .pixels()
            .iter()
            .all(|p| *p == egui::Color32::TRANSPARENT));
    }
}
