use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use dbus::blocking::Connection;
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::imageops::FilterType;
use mprisence::{dbus_api, service};
use url::Url;

use crate::model::ImageReply;

const MAX_CACHE_ENTRIES: usize = 16;
const TARGET_SIZE: u32 = 172;
const RETRY_AFTER: Duration = Duration::from_secs(30);
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

pub type Loader = Arc<dyn Fn(&str) -> Option<ColorImage> + Send + Sync>;

enum Slot {
    Loading,
    Ready(TextureHandle),
    Failed(Instant),
}

pub struct CoverCache {
    slots: HashMap<String, Slot>,
    finished: Vec<String>,
    loader: Loader,
    tx: mpsc::Sender<(String, Option<ColorImage>)>,
    rx: mpsc::Receiver<(String, Option<ColorImage>)>,
}

impl Default for CoverCache {
    fn default() -> Self {
        Self::with_loader(Arc::new(load_picture))
    }
}

impl CoverCache {
    pub fn with_loader(loader: Loader) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            slots: HashMap::new(),
            finished: Vec::new(),
            loader,
            tx,
            rx,
        }
    }

    pub fn get_or_load(&mut self, ctx: &Context, url: &str) -> Option<TextureHandle> {
        self.collect(ctx);
        match self.slots.get(url) {
            Some(Slot::Ready(texture)) => return Some(texture.clone()),
            Some(Slot::Loading) => return None,
            Some(Slot::Failed(at)) if at.elapsed() < RETRY_AFTER => return None,
            _ => {}
        }
        self.finished.retain(|u| u != url);
        self.slots.insert(url.to_owned(), Slot::Loading);
        let (tx, loader, ctx, url) = (
            self.tx.clone(),
            self.loader.clone(),
            ctx.clone(),
            url.to_owned(),
        );
        let _ = thread::Builder::new()
            .name("mprisence-picture".to_string())
            .spawn(move || {
                let image = loader(&url);
                let _ = tx.send((url, image));
                ctx.request_repaint();
            });
        None
    }

    fn collect(&mut self, ctx: &Context) {
        while let Ok((url, image)) = self.rx.try_recv() {
            let slot = match image {
                Some(image) => Slot::Ready(ctx.load_texture(
                    format!("picture:{url}"),
                    image,
                    TextureOptions::LINEAR,
                )),
                None => Slot::Failed(Instant::now()),
            };
            self.slots.insert(url.clone(), slot);
            self.finished.push(url);
            if self.finished.len() > MAX_CACHE_ENTRIES {
                let oldest = self.finished.remove(0);
                self.slots.remove(&oldest);
            }
        }
    }
}

pub fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn load_picture(url: &str) -> Option<ColorImage> {
    if is_web_url(url) {
        let conn = Connection::new_session().ok()?;
        return load_through_service(&conn, url);
    }
    decode_and_downscale(&std::fs::read(local_path(url)?).ok()?)
}

pub fn load_through_service(conn: &Connection, url: &str) -> Option<ColorImage> {
    let proxy = conn.with_proxy(service::BUS_NAME, dbus_api::OBJECT_PATH, CHECK_TIMEOUT);
    let (json,): (String,) = proxy
        .method_call(dbus_api::INTERFACE_NAME, "CheckImageUrl", (url,))
        .ok()?;
    decode_reply(&json)
}

pub fn decode_reply(json: &str) -> Option<ColorImage> {
    let reply: ImageReply = serde_json::from_str(json).ok()?;
    let data = reply.preview_data_url.filter(|_| reply.ok)?;
    let (_, encoded) = data.strip_prefix("data:")?.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    decode_and_downscale(&bytes)
}

fn local_path(url: &str) -> Option<PathBuf> {
    if url.starts_with("file://") {
        Url::parse(url).ok()?.to_file_path().ok()
    } else if url.starts_with('/') {
        Some(PathBuf::from(url))
    } else {
        None
    }
}

pub fn decode_and_downscale(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let side = img.width().min(img.height());
    let square = img.crop_imm(
        (img.width() - side) / 2,
        (img.height() - side) / 2,
        side,
        side,
    );
    let resized = if side > TARGET_SIZE {
        square.resize_exact(TARGET_SIZE, TARGET_SIZE, FilterType::Triangle)
    } else {
        square
    };
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_picture_is_cut_to_a_square() {
        for (width, height, side) in [(160, 90, 90), (90, 160, 90), (640, 360, TARGET_SIZE)] {
            let mut bytes = Vec::new();
            image::RgbaImage::new(width, height)
                .write_to(
                    &mut std::io::Cursor::new(&mut bytes),
                    image::ImageFormat::Png,
                )
                .unwrap();
            let image = decode_and_downscale(&bytes).unwrap();
            assert_eq!(
                (image.width(), image.height()),
                (side as usize, side as usize)
            );
        }
    }

    #[test]
    fn a_gif_shows_its_first_frame() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for colour in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                let frame = image::RgbaImage::from_pixel(8, 8, image::Rgba(colour));
                encoder.encode_frame(image::Frame::new(frame)).unwrap();
            }
        }
        let image = decode_and_downscale(&bytes).unwrap();
        assert_eq!(image[(0, 0)], egui::Color32::RED);
    }
}
