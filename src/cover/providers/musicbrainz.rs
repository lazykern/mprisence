use async_trait::async_trait;
use log::{debug, info, trace, warn};
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use std::sync::OnceLock;

use super::{create_shared_client, CacheKeyScope, CoverArtProvider, CoverResult};
use crate::config::schema::MusicbrainzConfig;
use crate::cover::error::CoverArtError;
use crate::cover::sources::ArtSource;
use crate::metadata::MetadataSource;
use tokio_util::sync::CancellationToken;

const MUSICBRAINZ_API: &str = "https://musicbrainz.org/ws/2";
const COVERART_API: &str = "https://coverartarchive.org";

static LUCENE_SPECIAL_CHARS_REGEX: OnceLock<Regex> = OnceLock::new();

fn escape_lucene(value: &str) -> String {
    let regex = LUCENE_SPECIAL_CHARS_REGEX.get_or_init(|| {
        // Characters that need escaping: + - && || ! ( ) { } [ ] ^ " ~ * ? : \ /
        Regex::new(r#"([+\-&|!(){}\[\]^"~*?:\/])"#).expect("Invalid Regex pattern")
    });
    regex.replace_all(value, r"\$1").to_string()
}

#[derive(Debug, Deserialize)]
struct MusicBrainzResponse<T> {
    count: u32,
    #[serde(rename = "recordings", alias = "releases", alias = "release-groups")]
    entities: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct Recording {
    id: String,
    title: Option<String>,
    #[serde(rename = "artist-credit")]
    artist_credit: Option<Vec<ArtistCredit>>,
    releases: Option<Vec<Release>>,
    #[serde(default)]
    score: u8,
}

#[derive(Debug, Deserialize)]
struct ArtistCredit {
    name: Option<String>,
    artist: Option<ArtistInfo>,
}

#[derive(Debug, Deserialize)]
struct ArtistInfo {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Release {
    id: String,
    title: String,
    #[serde(rename = "release-group")]
    release_group: Option<ReleaseGroup>,
    #[serde(default)]
    score: u8,
}

#[derive(Debug, Deserialize)]
struct ReleaseGroup {
    id: String,
    title: String,
    #[serde(default)]
    score: u8,
}

#[derive(Clone)]
pub struct MusicbrainzProvider {
    client: Client,
    config: MusicbrainzConfig,
    api_base: String,
    coverart_base: String,
}

impl MusicbrainzProvider {
    // Thumbnail sizes to try in order of preference
    const THUMBNAIL_SIZES: [u16; 3] = [500, 250, 1200];

    pub fn with_config(config: MusicbrainzConfig) -> Self {
        info!(
            "Initializing MusicBrainz provider with min_score: {}",
            config.min_score
        );
        Self {
            client: create_shared_client(),
            config,
            api_base: MUSICBRAINZ_API.to_string(),
            coverart_base: COVERART_API.to_string(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_bases(
        config: MusicbrainzConfig,
        api_base: &str,
        coverart_base: &str,
    ) -> Self {
        Self {
            client: create_shared_client(),
            config,
            api_base: api_base.to_string(),
            coverart_base: coverart_base.to_string(),
        }
    }

    async fn get_cover_art(
        &self,
        entity_type: &str,
        mbid: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, CoverArtError> {
        trace!(
            "Attempting to fetch cover art for {} ({})",
            entity_type,
            mbid
        );

        for size in Self::THUMBNAIL_SIZES {
            if cancel.is_cancelled() {
                debug!("MusicBrainz cover art fetch cancelled for {}", mbid);
                return Ok(None);
            }
            let url = format!(
                "{}/{}/{}/front-{}",
                self.coverart_base, entity_type, mbid, size
            );
            debug!("Requesting cover art from: {} ({}px)", url, size);

            match self.client.get(&url).send().await {
                Ok(response) => {
                    if response.status().is_success() {
                        debug!("Successfully found cover art for {} at {}px", mbid, size);
                        return Ok(Some(url));
                    }
                }
                Err(e) => {
                    if e.is_timeout() {
                        warn!("Cover art request timed out for {entity_type}");
                        debug!("Cover art request timed out for {entity_type} ({mbid})");
                        return Ok(None);
                    }
                    debug!("Network error fetching cover art for {entity_type} ({mbid}): {e}");
                    warn!(
                        "Network error fetching cover art for {entity_type}: {}",
                        e.without_url()
                    );
                    continue;
                }
            }
        }

        debug!("No suitable cover art found for {} ({})", entity_type, mbid);
        Ok(None)
    }

    async fn try_cover_art_sources(
        &self,
        sources: Vec<(String, String)>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, CoverArtError> {
        let source_count = sources.len();
        debug!(
            "Processing {} cover art sources in priority order",
            source_count
        );

        for (idx, (entity_type, id)) in sources.into_iter().enumerate() {
            trace!(
                "Trying source {}/{}: {} ({})",
                idx + 1,
                source_count,
                entity_type,
                id
            );
            if cancel.is_cancelled() {
                debug!("MusicBrainz cover art source iteration cancelled");
                return Ok(None);
            }
            match self.get_cover_art(&entity_type, &id, cancel).await {
                Ok(Some(url)) => {
                    debug!(
                        "Found valid cover art URL from source {}/{}: {}",
                        idx + 1,
                        source_count,
                        url
                    );
                    return Ok(Some(url));
                }
                Ok(None) => {
                    trace!("No cover art found for source {}/{}", idx + 1, source_count);
                    continue;
                }
                Err(e) => {
                    warn!(
                        "Error fetching cover art from source {}/{}: {}",
                        idx + 1,
                        source_count,
                        e.safe_reason()
                    );
                    debug!(
                        "Error fetching cover art from source {}/{}: {e}",
                        idx + 1,
                        source_count
                    );
                    continue;
                }
            }
        }

        debug!("No valid cover art found from any source");
        Ok(None)
    }

    async fn search_album<S: AsRef<str>>(
        &self,
        album: S,
        album_artists: &[S],
        cancel: &CancellationToken,
    ) -> Result<Option<String>, CoverArtError> {
        let album_name = album.as_ref();
        let normalized_album = album_name.trim();
        let escaped_album = escape_lucene(album_name);
        let mut query = format!("release-group:{}", escaped_album);

        if let Some(artist) = album_artists.first() {
            let escaped_artist = escape_lucene(artist.as_ref());
            query.push_str(&format!(" AND artist:{}", escaped_artist));
        }

        let encoded_query = urlencoding::encode(&query);
        trace!("Encoded MusicBrainz query: {}", encoded_query);

        let release_group_url = format!(
            "{}/release-group?query={}&limit=5&fmt=json",
            self.api_base, encoded_query
        );
        let release_url = format!(
            "{}/release?query={}&limit=5&fmt=json",
            self.api_base, encoded_query
        );
        debug!(
            "Searching MusicBrainz Release Groups: {}",
            release_group_url
        );
        debug!("Searching MusicBrainz Releases: {}", release_url);

        if cancel.is_cancelled() {
            debug!("MusicBrainz album search cancelled");
            return Ok(None);
        }

        let (release_groups, releases) = futures::join!(
            self.client.get(&release_group_url).send(),
            self.client.get(&release_url).send()
        );
        let release_groups = match release_groups {
            Ok(response) => Some(response),
            Err(error) => {
                debug!("MusicBrainz release group search failed: {error}");
                warn!(
                    "MusicBrainz release group search failed: {}",
                    error.without_url()
                );
                None
            }
        };
        let releases = match releases {
            Ok(response) => Some(response),
            Err(error) => {
                debug!("MusicBrainz release search failed: {error}");
                warn!("MusicBrainz release search failed: {}", error.without_url());
                None
            }
        };

        let mut cover_sources = Vec::new();

        if let Some(response) = release_groups {
            if let Ok(data) = response.json::<MusicBrainzResponse<ReleaseGroup>>().await {
                debug!(
                    "Found {} release groups (filtering by score >= {})",
                    data.count, self.config.min_score
                );
                cover_sources.extend(data.entities.iter().filter_map(|group| {
                    if group.score < self.config.min_score {
                        trace!(
                            "Skipping release group {} due to low score {}",
                            group.id,
                            group.score
                        );
                        return None;
                    }

                    if !group.title.trim().eq_ignore_ascii_case(normalized_album) {
                        trace!(
                            "Skipping release group {} because '{}' != '{}'",
                            group.id,
                            group.title,
                            album_name
                        );
                        return None;
                    }

                    trace!(
                        "Adding release group to sources: {} (score: {})",
                        group.id,
                        group.score
                    );
                    Some(("release-group".to_string(), group.id.clone()))
                }));
            }
        }

        if let Some(response) = releases {
            if let Ok(data) = response.json::<MusicBrainzResponse<Release>>().await {
                debug!(
                    "Found {} releases (filtering by score >= {})",
                    data.count, self.config.min_score
                );
                cover_sources.extend(data.entities.iter().filter_map(|release| {
                    if release.score < self.config.min_score {
                        trace!(
                            "Skipping release {} due to low score {}",
                            release.id,
                            release.score
                        );
                        return None;
                    }

                    if !release.title.trim().eq_ignore_ascii_case(normalized_album) {
                        trace!(
                            "Skipping release {} because '{}' != '{}'",
                            release.id,
                            release.title,
                            album_name
                        );
                        return None;
                    }

                    trace!(
                        "Adding release to sources: {} (score: {})",
                        release.id,
                        release.score
                    );
                    Some(("release".to_string(), release.id.clone()))
                }));
            }
        }

        if cover_sources.is_empty() {
            debug!(
                "No sources found meeting minimum score threshold of {}",
                self.config.min_score
            );
        } else {
            debug!("Found {} potential cover art sources", cover_sources.len());
        }

        self.try_cover_art_sources(cover_sources, cancel).await
    }

    async fn search_track<S: AsRef<str>>(
        &self,
        track: S,
        artists: &[S],
        album: Option<S>,
        duration_ms: Option<u128>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, CoverArtError> {
        let normalized_album = album
            .as_ref()
            .map(|a| a.as_ref().trim().to_string())
            .filter(|s| !s.is_empty());

        let mut album_attempts: Vec<Option<&str>> = Vec::new();
        if let Some(ref album_name) = normalized_album {
            album_attempts.push(Some(album_name.as_str()));
            album_attempts.push(None);
        } else {
            album_attempts.push(None);
        }

        for (attempt_idx, album_filter) in album_attempts.into_iter().enumerate() {
            let mut query = format!("recording:{}", escape_lucene(track.as_ref()));

            if let Some(artist) = artists.first() {
                let escaped_artist = escape_lucene(artist.as_ref());
                query.push_str(&format!(" AND artist:{}", escaped_artist));
            }

            if let Some(album_name) = album_filter {
                let escaped_album = escape_lucene(album_name);
                trace!(
                    "Track search attempt {} using album filter '{}': {}",
                    attempt_idx + 1,
                    album_name,
                    escaped_album
                );
                query.push_str(&format!(" AND album:{}", escaped_album));
            } else if normalized_album.is_some() {
                debug!(
                    "Track search attempt {} retrying without album filter",
                    attempt_idx + 1
                );
            }

            if let Some(duration) = duration_ms {
                let duration_range = format!(
                    " AND dur:[{} TO {}]",
                    duration.saturating_sub(5000),
                    duration.saturating_add(5000)
                );
                query.push_str(&duration_range);
                trace!("Added duration range to query: {}", duration_range);
            }

            let encoded_query = urlencoding::encode(&query);
            trace!("Encoded MusicBrainz query: {}", encoded_query);

            let url = format!(
                "{}/recording?query={}&limit=5&fmt=json",
                self.api_base, encoded_query
            );
            debug!("Searching MusicBrainz Recordings: {}", url);

            if cancel.is_cancelled() {
                debug!(
                    "MusicBrainz track search cancelled (attempt {})",
                    attempt_idx + 1
                );
                return Ok(None);
            }

            let mut cover_sources = Vec::new();
            let response = match self.client.get(&url).send().await {
                Ok(response) => Some(response),
                Err(error) => {
                    debug!("MusicBrainz track search failed: {error}");
                    warn!("MusicBrainz track search failed: {}", error.without_url());
                    None
                }
            };
            if let Some(response) = response {
                if let Ok(data) = response.json::<MusicBrainzResponse<Recording>>().await {
                    debug!(
                        "Found {} recordings (filtering by score >= {})",
                        data.count, self.config.min_score
                    );

                    let search_title_normalized = track.as_ref().trim().to_lowercase();

                    for recording in data
                        .entities
                        .iter()
                        .filter(|r| r.score >= self.config.min_score)
                    {
                        trace!(
                            "Processing recording: {} (score: {}, title: {:?})",
                            recording.id,
                            recording.score,
                            recording.title
                        );

                        // Verify title matches to avoid false positives
                        if let Some(ref rec_title) = recording.title {
                            if !rec_title.trim().to_lowercase().eq(&search_title_normalized) {
                                debug!(
                                    "Skipping recording {} because title '{}' != '{}'",
                                    recording.id,
                                    rec_title,
                                    track.as_ref()
                                );
                                continue;
                            }
                        }

                        // Verify at least one artist matches if we searched with artists
                        if !artists.is_empty() {
                            if let Some(ref credits) = recording.artist_credit {
                                let has_artist_match = credits.iter().any(|credit| {
                                    let credit_name = credit
                                        .name
                                        .as_deref()
                                        .or_else(|| {
                                            credit.artist.as_ref().and_then(|a| a.name.as_deref())
                                        })
                                        .unwrap_or_default()
                                        .trim()
                                        .to_lowercase();
                                    artists
                                        .iter()
                                        .any(|a| a.as_ref().trim().to_lowercase() == credit_name)
                                });
                                if !has_artist_match {
                                    debug!(
                                        "Skipping recording {} because no artist match",
                                        recording.id
                                    );
                                    continue;
                                }
                            }
                        }

                        if let Some(releases) = &recording.releases {
                            for release in releases.iter().take(2) {
                                trace!(
                                    "Adding release to sources: {} (score: {})",
                                    release.id,
                                    release.score
                                );
                                cover_sources.push(("release".to_string(), release.id.clone()));
                                if let Some(group) = &release.release_group {
                                    trace!(
                                        "Adding release group to sources: {} (score: {})",
                                        group.id,
                                        group.score
                                    );
                                    cover_sources
                                        .push(("release-group".to_string(), group.id.clone()));
                                }
                            }
                        }
                    }
                }
            }

            if cover_sources.is_empty() {
                debug!(
                    "No sources found meeting minimum score threshold of {}",
                    self.config.min_score
                );
                if album_filter.is_some() {
                    debug!(
                        "Track search attempt {} returned no usable releases with album filter",
                        attempt_idx + 1
                    );
                }
                continue;
            }

            debug!("Found {} potential cover art sources", cover_sources.len());
            return self.try_cover_art_sources(cover_sources, cancel).await;
        }

        debug!("No recordings found matching the search criteria");
        Ok(None)
    }
}

#[async_trait]
impl CoverArtProvider for MusicbrainzProvider {
    fn name(&self) -> &'static str {
        "musicbrainz"
    }

    fn cache_key_scope(&self) -> CacheKeyScope {
        CacheKeyScope::Metadata
    }

    fn supports_source_type(&self, _source: &ArtSource) -> bool {
        true // MusicBrainz can work with any source type as it uses metadata
    }

    fn supports_metadata_only(&self) -> bool {
        true
    }

    async fn process(
        &self,
        _source: ArtSource,
        metadata_source: &MetadataSource,
        cancel: &CancellationToken,
    ) -> Result<Option<CoverResult>, CoverArtError> {
        if cancel.is_cancelled() {
            debug!("MusicBrainz provider cancelled before start");
            return Ok(None);
        }
        info!("Processing metadata with MusicBrainz provider");
        trace!(
            "Metadata details: album={:?}, title={:?}, artists={:?}, album_artists={:?}, length={:?}",
            metadata_source.album(),
            metadata_source.title(),
            metadata_source.artists(),
            metadata_source.album_artists(),
            metadata_source.length()
        );

        let mut cover_sources = Vec::new();

        if let Some(id) = metadata_source.musicbrainz_release_group_id() {
            debug!("Found MusicBrainz Release Group ID: {}", id);
            cover_sources.push(("release-group".to_string(), id));
        }
        if let Some(id) = metadata_source.musicbrainz_album_id() {
            debug!("Found MusicBrainz Album/Release ID: {}", id);
            cover_sources.push(("release".to_string(), id));
        }

        if !cover_sources.is_empty() {
            debug!(
                "Attempting fetch using {} direct MusicBrainz IDs",
                cover_sources.len()
            );
            if let Some(url) = self.try_cover_art_sources(cover_sources, cancel).await? {
                info!(
                    "Successfully found cover art via direct MusicBrainz ID: {}",
                    url
                );
                return Ok(Some(CoverResult {
                    url,
                    provider: self.name().to_string(),
                    expiration: None,
                }));
            }
            debug!("Fetching via direct ID failed or yielded no results.");
        } else {
            debug!("No direct MusicBrainz IDs found in metadata.");
        }

        info!("Falling back to MusicBrainz search based on metadata");
        let artists: Vec<String> = metadata_source
            .artists()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !a.trim().is_empty())
            .collect();
        let album_artists: Vec<String> = metadata_source
            .album_artists()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !a.trim().is_empty())
            .collect();

        if let Some(album) = metadata_source.album() {
            if !album.is_empty() {
                if !album_artists.is_empty() {
                    let album_artists_refs: Vec<&String> = album_artists.iter().collect();
                    debug!("Attempting album-based search for '{}' with artists", album);
                    if let Some(url) = self
                        .search_album(&album, &album_artists_refs, cancel)
                        .await?
                    {
                        info!("Successfully found cover art via album search: {}", url);
                        return Ok(Some(CoverResult {
                            url,
                            provider: self.name().to_string(),
                            expiration: None,
                        }));
                    }
                    debug!("Album search yielded no results");
                } else {
                    debug!("No artists available for album search");
                }
            }
        }

        if let Some(title) = metadata_source.title() {
            if !artists.is_empty() {
                let duration = metadata_source.length().map(|d| d.as_millis());
                let album = metadata_source.album();
                debug!("Attempting track-based search for '{}' with artists", title);
                trace!("Track album: {:?}, duration: {:?}ms", album, duration);
                let artists_refs: Vec<&String> = artists.iter().collect();

                if let Some(url) = self
                    .search_track(&title, &artists_refs, album.as_ref(), duration, cancel)
                    .await?
                {
                    info!("Successfully found cover art via track search: {}", url);
                    return Ok(Some(CoverResult {
                        url,
                        provider: self.name().to_string(),
                        expiration: None,
                    }));
                }
                debug!("Track search yielded no results");
            } else {
                debug!("No artists available for track search");
            }
        }

        debug!("MusicBrainz provider found no suitable cover art");
        Ok(None)
    }

    async fn process_borrowed(
        &self,
        _source: &ArtSource,
        metadata_source: &MetadataSource,
        cancel: &CancellationToken,
    ) -> Result<Option<CoverResult>, CoverArtError> {
        self.process(ArtSource::Url(String::new()), metadata_source, cancel)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logfile::test_support::install_file_logger;

    #[tokio::test]
    async fn search_warnings_never_contain_the_query() {
        const TITLE: &str = "PLANTED SECRET TRACK TITLE 7c1d44";
        let log_path = install_file_logger();

        // A closed port refuses the connection, so the request error carries
        // the full search URL with the title in its query.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let provider = MusicbrainzProvider::with_bases(
            MusicbrainzConfig::default(),
            &format!("http://127.0.0.1:{port}"),
            &format!("http://127.0.0.1:{port}"),
        );
        let found = provider
            .search_album(TITLE, &[TITLE], &CancellationToken::new())
            .await
            .unwrap();
        assert!(found.is_none());

        let text = std::fs::read_to_string(&log_path).unwrap();
        assert!(text.contains("MusicBrainz release group search failed"));
        assert!(!text.contains(TITLE), "log file leaked the title: {text}");
    }
}
