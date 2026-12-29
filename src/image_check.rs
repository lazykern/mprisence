use std::{
    io::Cursor,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::OnceLock,
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use image::{imageops::FilterType, ImageFormat, ImageReader};
use reqwest::{header::LOCATION, redirect::Policy, Client};
use serde::Serialize;
use tokio::sync::Semaphore;
use url::Url;

use crate::cover::providers::USER_AGENT;

pub const MAX_URL_LEN: usize = 300;
const MAX_REDIRECTS: usize = 5;
const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
const THUMB_MAX_PX: u32 = 192;
const MAX_INLINE_GIF_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CHECKS: usize = 4;

fn check_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_CHECKS))
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageCheckOutput {
    pub format: u8,
    pub ok: bool,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub byte_size: Option<usize>,
    pub preview_data_url: Option<String>,
    pub error: Option<String>,
}

impl ImageCheckOutput {
    fn err(reason: impl Into<String>) -> Self {
        Self {
            format: 1,
            ok: false,
            mime: None,
            width: None,
            height: None,
            byte_size: None,
            preview_data_url: None,
            error: Some(reason.into()),
        }
    }
}

pub fn validate_image_url_syntax(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a picture link.".to_string());
    }
    if trimmed.encode_utf16().count() > MAX_URL_LEN {
        return Err(format!(
            "Picture link is longer than {MAX_URL_LEN} characters."
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Picture link cannot contain spaces.".to_string());
    }
    let url = Url::parse(trimmed).map_err(|_| "Enter a valid http:// or https:// picture link.")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Picture link must start with http:// or https://.".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Picture link cannot contain a username or password.".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("Picture link must include a website address.".to_string());
    }
    Ok(url)
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    let is_ietf_protocol = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let is_doc = (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113);
    let is_benchmark = o[0] == 198 && (18..=19).contains(&o[1]);
    let is_reserved = o[0] >= 240;

    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_documentation()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !is_cgnat
        && !is_ietf_protocol
        && !is_doc
        && !is_benchmark
        && !is_reserved
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    let is_ula = (seg[0] & 0xfe00) == 0xfc00;
    let is_link_local = (seg[0] & 0xffc0) == 0xfe80;
    let is_doc = seg[0] == 0x2001 && seg[1] == 0x0db8;
    let is_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b;
    let is_v4_compat =
        seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0;

    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !is_ula
        && !is_link_local
        && !is_doc
        && !is_nat64
        && !is_v4_compat
}

enum DetectedFormat {
    Png,
    Jpeg,
    WebP,
    Gif,
}

fn detect_format(bytes: &[u8]) -> Option<DetectedFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(DetectedFormat::Png)
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(DetectedFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(DetectedFormat::WebP)
    } else if bytes.len() >= 10 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        Some(DetectedFormat::Gif)
    } else {
        None
    }
}

fn inspect_and_thumbnail(bytes: &[u8]) -> Result<ImageCheckOutput, String> {
    let Some(fmt) = detect_format(bytes) else {
        return Err("Link does not point to a PNG, JPEG, WebP, or GIF picture.".to_string());
    };

    if matches!(fmt, DetectedFormat::Gif) {
        let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err("Picture dimensions are invalid or too large.".to_string());
        }
        let preview_data_url = (bytes.len() <= MAX_INLINE_GIF_BYTES)
            .then(|| format!("data:image/gif;base64,{}", BASE64.encode(bytes)));
        return Ok(ImageCheckOutput {
            format: 1,
            ok: true,
            mime: Some("image/gif".to_string()),
            width: Some(width),
            height: Some(height),
            byte_size: Some(bytes.len()),
            preview_data_url,
            error: None,
        });
    }

    let (img_fmt, mime) = match fmt {
        DetectedFormat::Png => (ImageFormat::Png, "image/png"),
        DetectedFormat::Jpeg => (ImageFormat::Jpeg, "image/jpeg"),
        DetectedFormat::WebP => (ImageFormat::WebP, "image/webp"),
        DetectedFormat::Gif => unreachable!(),
    };

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);

    let mut reader = ImageReader::with_format(Cursor::new(bytes), img_fmt);
    reader.limits(limits.clone());
    let dims = reader
        .into_dimensions()
        .map_err(|_| "Could not read picture data.".to_string())?;
    if dims.0 == 0
        || dims.1 == 0
        || dims.0 > MAX_DIMENSION
        || dims.1 > MAX_DIMENSION
        || (dims.0 as u64).saturating_mul(dims.1 as u64) > MAX_PIXELS
    {
        return Err("Picture dimensions are invalid or too large.".to_string());
    }

    let mut decoder = ImageReader::with_format(Cursor::new(bytes), img_fmt);
    decoder.limits(limits);
    let decoded = decoder
        .decode()
        .map_err(|_| "Could not decode picture data.".to_string())?;
    let thumb = if decoded.width() > THUMB_MAX_PX || decoded.height() > THUMB_MAX_PX {
        decoded.resize(THUMB_MAX_PX, THUMB_MAX_PX, FilterType::Triangle)
    } else {
        decoded
    };
    let mut png_bytes = Vec::new();
    thumb
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|_| "Could not encode picture preview.".to_string())?;

    Ok(ImageCheckOutput {
        format: 1,
        ok: true,
        mime: Some(mime.to_string()),
        width: Some(dims.0),
        height: Some(dims.1),
        byte_size: Some(bytes.len()),
        preview_data_url: Some(format!(
            "data:image/png;base64,{}",
            BASE64.encode(png_bytes)
        )),
        error: None,
    })
}

async fn resolve_checked_addr(
    url: &Url,
    allow_local: bool,
) -> Result<(String, Vec<SocketAddr>), String> {
    let host = url
        .host_str()
        .ok_or_else(|| "Picture link must include a website address.".to_string())?
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "Picture link has no valid port.".to_string())?;

    if let Ok(ip) = host.parse::<IpAddr>() {
        if !allow_local && !is_public_ip(ip) {
            return Err("Picture links cannot point to a private or local address.".to_string());
        }
        return Ok((host, vec![SocketAddr::new(ip, port)]));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| "Could not resolve the picture link address.".to_string())?
        .collect();
    if addrs.is_empty() {
        return Err("Could not resolve the picture link address.".to_string());
    }
    if !allow_local && addrs.iter().any(|a| !is_public_ip(a.ip())) {
        return Err("Picture links cannot point to a private or local address.".to_string());
    }
    Ok((host, addrs))
}

/// Connects to the checked addresses only, moving to the next one when one does not answer.
fn pinned_client(host: &str, addrs: &[SocketAddr], timeout: Duration) -> Result<Client, String> {
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(Policy::none())
        .timeout(timeout)
        .connect_timeout(timeout / 2)
        .resolve_to_addrs(host, addrs)
        .build()
        .map_err(|_| "Could not start picture check.".to_string())
}

async fn check_image_url_inner(
    raw: &str,
    allow_local: bool,
    max_bytes: usize,
    timeout: Duration,
) -> ImageCheckOutput {
    let mut url = match validate_image_url_syntax(raw) {
        Ok(u) => u,
        Err(e) => return ImageCheckOutput::err(e),
    };

    let work = async {
        for hop in 0..=MAX_REDIRECTS {
            let (host, addrs) = resolve_checked_addr(&url, allow_local).await?;
            let client = pinned_client(&host, &addrs, timeout)?;

            let mut resp = client.get(url.clone()).send().await.map_err(|e| {
                if e.is_timeout() {
                    "Picture check timed out.".to_string()
                } else {
                    "Could not download the picture.".to_string()
                }
            })?;

            if resp.status().is_redirection() {
                if hop == MAX_REDIRECTS {
                    return Err("Picture link redirected too many times.".to_string());
                }
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                    .ok_or_else(|| "Picture link returned an invalid redirect.".to_string())?;
                let next = url
                    .join(loc)
                    .map_err(|_| "Picture link returned an invalid redirect.".to_string())?;
                url = validate_image_url_syntax(next.as_str())?;
                continue;
            }

            if !resp.status().is_success() {
                return Err(format!(
                    "Picture link returned HTTP {}.",
                    resp.status().as_u16()
                ));
            }

            if let Some(len) = resp.content_length() {
                if len as usize > max_bytes {
                    return Err(format!(
                        "Picture is larger than {} MB.",
                        (max_bytes / (1024 * 1024)).max(1)
                    ));
                }
            }

            let mut buf = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|_| "Could not finish downloading the picture.".to_string())?
            {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(format!(
                        "Picture is larger than {} MB.",
                        (max_bytes / (1024 * 1024)).max(1)
                    ));
                }
                buf.extend_from_slice(&chunk);
            }

            return tokio::task::spawn_blocking(move || inspect_and_thumbnail(&buf))
                .await
                .map_err(|_| "Picture check failed.".to_string())?;
        }
        Err("Picture link redirected too many times.".to_string())
    };

    match tokio::time::timeout(timeout, work).await {
        Ok(Ok(out)) => out,
        Ok(Err(reason)) => ImageCheckOutput::err(reason),
        Err(_) => ImageCheckOutput::err("Picture check timed out."),
    }
}

async fn check_image_url_with_semaphore(
    raw: &str,
    sem: &Semaphore,
    allow_local: bool,
    max_bytes: usize,
    timeout: Duration,
) -> ImageCheckOutput {
    let Ok(_permit) = sem.try_acquire() else {
        return ImageCheckOutput::err(
            "Too many picture checks are running. Try again in a moment.",
        );
    };
    check_image_url_inner(raw, allow_local, max_bytes, timeout).await
}

pub async fn check_image_url(raw: &str) -> ImageCheckOutput {
    check_image_url_with_semaphore(
        raw,
        check_semaphore(),
        false,
        MAX_IMAGE_BYTES,
        REQUEST_TIMEOUT,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn tiny_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    async fn serve_once(status: &str, headers: &str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let headers = headers.to_string();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req).await;
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });
        format!("http://127.0.0.1:{}/img", addr.port())
    }

    #[test]
    fn validates_url_syntax_and_public_ips() {
        assert!(validate_image_url_syntax("https://example.com/a.png").is_ok());
        assert!(
            validate_image_url_syntax(&format!("https://example.com/{}", "a".repeat(300))).is_err()
        );
        // 300 UTF-16 code units with multi-byte UTF-8 characters (é = 2 bytes, 1 UTF-16 unit) passes.
        let prefix = "https://example.com/";
        let exact_u16 = format!("{prefix}{}", "é".repeat(MAX_URL_LEN - prefix.len()));
        assert_eq!(exact_u16.encode_utf16().count(), MAX_URL_LEN);
        assert!(exact_u16.len() > MAX_URL_LEN);
        assert!(validate_image_url_syntax(&exact_u16).is_ok());
        let over_u16 = format!("{prefix}{}", "é".repeat(MAX_URL_LEN - prefix.len() + 1));
        assert!(validate_image_url_syntax(&over_u16).is_err());
        // Astral characters (emoji) take 2 UTF-16 code units each.
        let emoji_ok = format!("{prefix}{}", "😀".repeat((MAX_URL_LEN - prefix.len()) / 2));
        assert_eq!(emoji_ok.encode_utf16().count(), MAX_URL_LEN);
        assert!(validate_image_url_syntax(&emoji_ok).is_ok());
        let emoji_over = format!("{emoji_ok}a");
        assert!(validate_image_url_syntax(&emoji_over).is_err());
        assert!(validate_image_url_syntax("ftp://example.com/a.png").is_err());
        assert!(validate_image_url_syntax("file:///tmp/a.png").is_err());
        assert!(validate_image_url_syntax("https://user:pass@example.com/a.png").is_err());

        assert!(is_public_ip("93.184.216.34".parse().unwrap()));
        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("10.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("192.168.1.1".parse().unwrap()));
        assert!(!is_public_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("100.64.0.1".parse().unwrap()));
        assert!(!is_public_ip("::1".parse().unwrap()));
        assert!(!is_public_ip("fc00::1".parse().unwrap()));
        assert!(!is_public_ip("fe80::1".parse().unwrap()));
        assert!(!is_public_ip("::ffff:127.0.0.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn blocks_local_addresses_and_accepts_valid_png_and_gif() {
        let png = tiny_png();
        let url = serve_once("200 OK", "Content-Type: image/png\r\n", png.clone()).await;

        // Public-only check refuses loopback
        let blocked = check_image_url(&url).await;
        assert!(!blocked.ok);
        assert!(blocked.error.unwrap().contains("private or local"));

        // Local-allowed check decodes PNG and builds thumbnail
        let ok = check_image_url_inner(&url, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        assert!(ok.ok, "{ok:?}");
        assert_eq!(ok.mime.as_deref(), Some("image/png"));
        assert_eq!(ok.width, Some(4));
        assert!(ok
            .preview_data_url
            .unwrap()
            .starts_with("data:image/png;base64,"));

        // Rejects SVG/HTML masquerading as image
        let svg_url = serve_once(
            "200 OK",
            "Content-Type: image/png\r\n",
            b"<svg></svg>".to_vec(),
        )
        .await;
        let bad_svg =
            check_image_url_inner(&svg_url, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        assert!(!bad_svg.ok);

        // Accepts valid GIF header
        let gif = b"GIF89a\x02\x00\x02\x00\x00\x00\x00;".to_vec();
        let gif_url = serve_once("200 OK", "Content-Type: image/gif\r\n", gif).await;
        let ok_gif =
            check_image_url_inner(&gif_url, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        assert!(ok_gif.ok, "{ok_gif:?}");
        assert_eq!(ok_gif.mime.as_deref(), Some("image/gif"));

        // Size limit enforced
        let big_url = serve_once("200 OK", "Content-Type: image/png\r\n", png).await;
        let too_big = check_image_url_inner(&big_url, true, 16, Duration::from_secs(3)).await;
        assert!(!too_big.ok && too_big.error.unwrap().contains("larger"));
    }

    #[tokio::test]
    async fn a_dead_first_address_falls_over_to_the_next() {
        let limit = Duration::from_secs(4);
        for dead in ["192.0.2.1", "2001:db8::1"] {
            let url = serve_once("200 OK", "", tiny_png()).await;
            let port = Url::parse(&url).unwrap().port().unwrap();
            let addrs = [
                SocketAddr::new(dead.parse().unwrap(), port),
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
            ];
            let client = pinned_client("picture.test", &addrs, limit).unwrap();
            let started = std::time::Instant::now();
            let reply = client
                .get(format!("http://picture.test:{port}/img"))
                .send()
                .await
                .unwrap();
            assert!(reply.status().is_success(), "{dead}");
            assert!(started.elapsed() < limit * 3 / 4, "{dead}");
        }
    }

    #[tokio::test]
    async fn the_request_names_the_app_and_the_thumbnail_is_192_px() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/img", listener.local_addr().unwrap());
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(400, 400))
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 1024];
            let read = sock.read(&mut req).await.unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&png).await.unwrap();
            String::from_utf8_lossy(&req[..read]).into_owned()
        });
        let out = check_image_url_inner(&url, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        let request = server.await.unwrap();
        assert!(
            request.contains(&format!("user-agent: {USER_AGENT}\r\n")),
            "{request}"
        );
        let preview = out.preview_data_url.unwrap();
        let encoded = preview.strip_prefix("data:image/png;base64,").unwrap();
        let thumb = image::load_from_memory(&BASE64.decode(encoded).unwrap()).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (192, 192));
    }

    async fn check_redirect_hop(
        hop_url: &Url,
        allow_local: bool,
        block_redirect_to_local: bool,
    ) -> Result<(String, Vec<SocketAddr>), String> {
        resolve_checked_addr(hop_url, allow_local && !block_redirect_to_local).await
    }

    #[tokio::test]
    async fn rejects_redirect_to_local_address_and_times_out() {
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let target_url =
            Url::parse(&format!("http://127.0.0.1:{}/secret", target_addr.port())).unwrap();
        let res = check_redirect_hop(&target_url, true, true).await;
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("private or local"));

        let redir_url = serve_once(
            "302 Found",
            &format!(
                "Location: http://127.0.0.1:{}/secret\r\n",
                target_addr.port()
            ),
            Vec::new(),
        )
        .await;
        let blocked = check_image_url(&redir_url).await;
        assert!(!blocked.ok);
        assert!(blocked.error.unwrap().contains("private or local"));

        // Non-http redirect scheme is refused
        let ftp_redir = serve_once(
            "302 Found",
            "Location: ftp://example.com/a.png\r\n",
            Vec::new(),
        )
        .await;
        let bad_scheme =
            check_image_url_inner(&ftp_redir, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        assert!(!bad_scheme.ok);
        assert!(bad_scheme.error.unwrap().contains("http://"));

        // Redirect whose target URL exceeds 300 UTF-16 code units is refused
        let long_loc = format!("https://example.com/{}", "é".repeat(290));
        assert!(long_loc.encode_utf16().count() > MAX_URL_LEN);
        let long_redir = serve_once(
            "302 Found",
            &format!("Location: {long_loc}\r\n"),
            Vec::new(),
        )
        .await;
        let too_long =
            check_image_url_inner(&long_redir, true, MAX_IMAGE_BYTES, Duration::from_secs(3)).await;
        assert!(!too_long.ok);
        assert!(
            too_long.error.as_deref().unwrap_or("").contains("300"),
            "unexpected error: {:?}",
            too_long.error
        );

        // Timeout returns a plain error
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let slow = check_image_url_inner(
            &format!("http://127.0.0.1:{}/slow", addr.port()),
            true,
            MAX_IMAGE_BYTES,
            Duration::from_millis(120),
        )
        .await;
        assert!(!slow.ok);
        assert!(slow.error.unwrap().contains("timed out"));

        // Concurrency cap refuses a 5th simultaneous check without blocking
        let test_sem = Semaphore::new(MAX_CONCURRENT_CHECKS);
        let _permits: Vec<_> = (0..MAX_CONCURRENT_CHECKS)
            .map(|_| test_sem.try_acquire().unwrap())
            .collect();
        let busy = check_image_url_with_semaphore(
            "https://example.com/a.png",
            &test_sem,
            false,
            MAX_IMAGE_BYTES,
            REQUEST_TIMEOUT,
        )
        .await;
        assert!(!busy.ok);
        assert!(busy.error.unwrap().contains("Too many"));
    }
}
