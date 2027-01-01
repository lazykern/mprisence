use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use catbox::{file, litter};
use log::{debug, info, trace, warn};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use url::Url;

use crate::config::schema::CatboxConfig;
use crate::cover::error::CoverArtError;

fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_string())
}
use crate::cover::sources::ArtSource;
use crate::cover::{check_fresh_url, Expect, Timeouts, UrlCheck};
use crate::metadata::MetadataSource;
use tokio_util::sync::CancellationToken;

use super::{excerpt, redact, CoverArtProvider, CoverResult};

pub struct CatboxProvider {
    config: CatboxConfig,
    pub(in crate::cover) timeouts: Timeouts,
}

impl CatboxProvider {
    pub fn with_config(config: CatboxConfig) -> Self {
        info!("Initializing Catbox provider");
        Self {
            config,
            timeouts: Timeouts::default(),
        }
    }

    fn provider_label(&self) -> &'static str {
        if self.config.use_litter {
            "litterbox"
        } else {
            "catbox"
        }
    }

    fn error(&self, message: &str) -> CoverArtError {
        let message = redact(message, self.config.user_hash.as_deref());
        CoverArtError::provider_error(self.provider_label(), &message)
    }

    fn litter_time(&self) -> u8 {
        match self.config.litter_hours {
            1 => 1,
            12 => 12,
            24 => 24,
            72 => 72,
            invalid => {
                warn!(
                    "Invalid litter duration ({invalid}h). Falling back to 24 hours (allowed: 1, 12, 24, 72)."
                );
                24
            }
        }
    }

    async fn upload_from_path(&self, path: &Path) -> Result<String, CoverArtError> {
        let path_str = path.to_string_lossy().to_string();
        trace!(
            "Uploading cover art via {} from {:?}",
            self.provider_label(),
            path
        );

        let raw = if self.config.use_litter {
            litter::upload(&path_str, self.litter_time())
                .await
                .map_err(|e| self.error(&e.to_string()))?
        } else {
            let hash = self.config.user_hash.clone().unwrap_or_default();
            file::from_file(path_str.clone(), hash)
                .await
                .map_err(|e| self.error(&e.to_string()))?
        };
        self.validate_upload_response(&raw)
    }

    /// The `catbox` crate returns the raw HTTP response body unchecked, so a
    /// 504/5xx HTML error page or any other non-URL payload would be stored
    /// as the cover-art URL and pushed to Discord. Reject anything that
    /// doesn't look like a small HTTPS URL.
    fn validate_upload_response(&self, raw: &str) -> Result<String, CoverArtError> {
        const MAX_URL_LEN: usize = 512;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(self.error("upload returned empty body"));
        }
        if trimmed.len() > MAX_URL_LEN {
            return Err(self.error(&format!(
                "upload returned non-URL payload ({} bytes); likely an HTML error page",
                trimmed.len()
            )));
        }
        let excerpt = || excerpt(trimmed, self.config.user_hash.as_deref());
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            return Err(self.error(&format!(
                "upload returned non-URL response: '{}'",
                excerpt()
            )));
        }
        if url::Url::parse(trimmed).is_err() {
            return Err(self.error(&format!("upload returned unparseable URL: '{}'", excerpt())));
        }
        Ok(trimmed.to_string())
    }

    async fn upload_from_bytes(&self, data: &[u8]) -> Result<String, CoverArtError> {
        let this = self;
        self.upload_checked(data, move |bytes: Vec<u8>| async move {
            this.upload_once(&bytes).await
        })
        .await
    }

    /// Catbox can answer an upload with a URL whose file is empty (HTTP 200,
    /// 0 bytes), and it hands the same URL back for identical bytes, so a
    /// broken upload stays broken. Check the hosted file and, only when it is
    /// empty or missing, upload once more with altered bytes to get a fresh URL.
    pub(in crate::cover) async fn upload_checked<F, Fut>(
        &self,
        data: &[u8],
        upload: F,
    ) -> Result<String, CoverArtError>
    where
        F: Fn(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<String, CoverArtError>>,
    {
        let url = upload(data.to_vec()).await?;
        if self.hosted_file_is_usable(&url).await {
            return Ok(url);
        }
        let Some(altered) = Self::alter_jpeg(data) else {
            return Err(self.error(&format!(
                "hosted file at {url} is empty or missing; only JPEG uploads can be retried"
            )));
        };
        warn!(
            "{} returned a file that is empty or missing (host {}); retrying with altered bytes",
            self.provider_label(),
            host_of(&url)
        );
        debug!(
            "{} returned {url} but the file is empty or missing; retrying with altered bytes",
            self.provider_label()
        );
        let url = upload(altered).await?;
        if self.hosted_file_is_usable(&url).await {
            return Ok(url);
        }
        Err(self.error(&format!("hosted file at {url} is empty or missing")))
    }

    /// Alive, or not checkable right now: a timeout or a server error says
    /// nothing about the file, and uploading again would leave a second copy.
    async fn hosted_file_is_usable(&self, url: &str) -> bool {
        let expect = Expect::Upload { len: None };
        match check_fresh_url(url, expect, self.timeouts).await.0 {
            UrlCheck::Alive => true,
            UrlCheck::Unknown => {
                warn!(
                    "Could not check {} upload on host {} yet; using it unverified",
                    self.provider_label(),
                    host_of(url)
                );
                debug!(
                    "Could not check {} upload {url} yet; using it unverified",
                    self.provider_label()
                );
                true
            }
            UrlCheck::Gone => false,
        }
    }

    /// Insert a unique JPEG comment segment so the bytes differ from any
    /// previous upload while the image stays identical. Other formats cannot
    /// be altered without re-encoding them, so they get `None`.
    fn alter_jpeg(data: &[u8]) -> Option<Vec<u8>> {
        if !data.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return None;
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|dur| dur.as_nanos())
            .unwrap_or(0);
        let comment = format!("mprisence {nonce}");
        let segment_len = (comment.len() + 2) as u16;

        let mut altered = Vec::with_capacity(data.len() + comment.len() + 4);
        altered.extend_from_slice(&data[..2]);
        altered.extend_from_slice(&[0xFF, 0xFE]);
        altered.extend_from_slice(&segment_len.to_be_bytes());
        altered.extend_from_slice(comment.as_bytes());
        altered.extend_from_slice(&data[2..]);
        Some(altered)
    }

    async fn upload_once(&self, data: &[u8]) -> Result<String, CoverArtError> {
        let temp_path = Self::temp_file_path();
        trace!(
            "Writing {} bytes to temporary file for Catbox upload: {:?}",
            data.len(),
            temp_path
        );

        fs::write(&temp_path, data)
            .await
            .map_err(|e| self.error(&format!("write failed: {e}")))?;

        let result = self.upload_from_path(&temp_path).await;
        if let Err(e) = fs::remove_file(&temp_path).await {
            debug!(
                "Failed to remove temporary Catbox upload file {:?}: {}",
                temp_path, e
            );
        }
        result
    }

    fn temp_file_path() -> PathBuf {
        let mut path = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|dur| dur.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        path.push(format!("mprisence-catbox-{pid}-{timestamp}.jpg"));
        path
    }

    fn base64_to_bytes(&self, data: &str) -> Result<Vec<u8>, CoverArtError> {
        STANDARD
            .decode(data.as_bytes())
            .map_err(|e| self.error(&e.to_string()))
    }

    async fn process_source(
        &self,
        source: &ArtSource,
        cancel: &CancellationToken,
    ) -> Result<Option<CoverResult>, CoverArtError> {
        if cancel.is_cancelled() {
            debug!("{} provider cancelled before upload", self.provider_label());
            return Ok(None);
        }
        debug!(
            "Processing cover art with {} provider",
            self.provider_label()
        );

        let url = match source {
            ArtSource::File(path) => {
                let bytes = fs::read(path)
                    .await
                    .map_err(|e| self.error(&format!("read {:?}: {e}", path)))?;
                Some(self.upload_from_bytes(&bytes).await?)
            }
            ArtSource::Bytes(data) => Some(self.upload_from_bytes(data).await?),
            ArtSource::Base64(data) => {
                let bytes = self.base64_to_bytes(data)?;
                Some(self.upload_from_bytes(&bytes).await?)
            }
            ArtSource::Url(_) => return Ok(None),
        };

        if let Some(ref url) = url {
            info!(
                "{} provided hosted cover art: {}",
                self.provider_label(),
                url
            );
        }

        let expiration = if self.config.use_litter {
            Some(Duration::from_secs(self.litter_time() as u64 * 60 * 60))
        } else {
            None
        };

        Ok(url.map(|url| CoverResult {
            url,
            provider: self.provider_label().to_string(),
            expiration,
        }))
    }
}

#[async_trait]
impl CoverArtProvider for CatboxProvider {
    fn name(&self) -> &'static str {
        self.provider_label()
    }

    fn supports_source_type(&self, source: &ArtSource) -> bool {
        matches!(
            source,
            ArtSource::File(_) | ArtSource::Bytes(_) | ArtSource::Base64(_)
        )
    }

    async fn process(
        &self,
        source: ArtSource,
        _metadata_source: &MetadataSource,
        cancel: &CancellationToken,
    ) -> Result<Option<CoverResult>, CoverArtError> {
        self.process_source(&source, cancel).await
    }

    async fn process_borrowed(
        &self,
        source: &ArtSource,
        _metadata_source: &MetadataSource,
        cancel: &CancellationToken,
    ) -> Result<Option<CoverResult>, CoverArtError> {
        self.process_source(source, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{codecs::jpeg::JpegEncoder, DynamicImage, ImageFormat, Rgb, RgbImage};

    use super::CatboxProvider;
    use crate::config::schema::CatboxConfig;

    fn provider(user_hash: &str) -> CatboxProvider {
        CatboxProvider::with_config(CatboxConfig {
            user_hash: Some(user_hash.to_string()),
            ..CatboxConfig::default()
        })
    }

    /// Catbox answers an empty file with `No file!`; that and other non-URL
    /// replies must fail the upload instead of being cached as a cover URL.
    #[test]
    fn catbox_error_replies_are_not_used_as_urls() {
        for reply in ["No file!", "", "<html>504 Gateway Time-out</html>"] {
            assert!(
                provider("").validate_upload_response(reply).is_err(),
                "{reply:?}"
            );
        }
        assert_eq!(
            provider("")
                .validate_upload_response("https://files.catbox.moe/abc123.jpg\n")
                .unwrap(),
            "https://files.catbox.moe/abc123.jpg"
        );
    }

    #[test]
    fn a_reply_that_repeats_the_user_hash_does_not_show_it() {
        let hash = "0123456789abcdef";
        let reply = format!("{}{hash}", "x".repeat(70));
        let said = provider(hash)
            .validate_upload_response(&reply)
            .unwrap_err()
            .to_string();
        assert!(!said.contains("0123"), "{said}");

        let said = provider(hash).error(&format!("no {hash}")).to_string();
        assert!(said.ends_with("no <hidden>"), "{said}");
        let said = provider("").error("no user").to_string();
        assert!(said.ends_with("no user"), "{said}");
    }

    #[test]
    fn temporary_upload_filename_matches_normalized_jpeg() {
        assert_eq!(
            CatboxProvider::temp_file_path()
                .extension()
                .and_then(|extension| extension.to_str()),
            Some("jpg")
        );
    }

    #[test]
    fn altered_jpeg_differs_and_still_decodes() {
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([200, 30, 30])));
        let mut original = Vec::new();
        JpegEncoder::new_with_quality(&mut original, 85)
            .encode_image(&image)
            .unwrap();

        let first = CatboxProvider::alter_jpeg(&original).unwrap();
        let second = CatboxProvider::alter_jpeg(&original).unwrap();

        assert_ne!(first, original);
        assert_ne!(first, second);
        let decoded = image::load_from_memory(&first).unwrap().into_rgb8();
        assert_eq!(
            decoded,
            image::load_from_memory(&original).unwrap().into_rgb8()
        );
    }

    #[test]
    fn non_jpeg_bytes_are_not_altered() {
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([10, 20, 30])));
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();

        assert_eq!(CatboxProvider::alter_jpeg(&png), None);
    }
}
