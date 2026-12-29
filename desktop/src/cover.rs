use std::collections::HashMap;
use std::path::PathBuf;

use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::imageops::FilterType;
use url::Url;

const MAX_CACHE_ENTRIES: usize = 16;
const TARGET_SIZE: u32 = 172;

#[derive(Default)]
pub struct CoverCache {
    entries: HashMap<String, Option<TextureHandle>>,
    order: Vec<String>,
}

impl CoverCache {
    pub fn get_or_load(&mut self, ctx: &Context, cover_url: &str) -> Option<TextureHandle> {
        if let Some(cached) = self.entries.get(cover_url) {
            return cached.clone();
        }
        let handle = load_local_cover(cover_url)
            .map(|img| ctx.load_texture(format!("cover:{cover_url}"), img, TextureOptions::LINEAR));
        if self.order.len() >= MAX_CACHE_ENTRIES {
            if let Some(oldest) = self.order.first().cloned() {
                self.order.remove(0);
                self.entries.remove(&oldest);
            }
        }
        self.order.push(cover_url.to_owned());
        self.entries.insert(cover_url.to_owned(), handle.clone());
        handle
    }
}

fn resolve_local_path(cover_url: &str) -> Option<PathBuf> {
    if cover_url.starts_with("file://") {
        let url = Url::parse(cover_url).ok()?;
        url.to_file_path().ok()
    } else if cover_url.starts_with('/') {
        Some(PathBuf::from(cover_url))
    } else {
        None
    }
}

fn load_local_cover(cover_url: &str) -> Option<ColorImage> {
    let path = resolve_local_path(cover_url)?;
    let bytes = std::fs::read(&path).ok()?;
    decode_and_downscale(&bytes)
}

pub fn decode_and_downscale(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = if img.width() > TARGET_SIZE || img.height() > TARGET_SIZE {
        img.resize_to_fill(TARGET_SIZE, TARGET_SIZE, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}
