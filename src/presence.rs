use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use discord_rich_presence::{
    activity::{Activity, Assets, Timestamps},
    DiscordIpc, DiscordIpcClient,
};
use log::{debug, error, info, trace, warn};
use mime_guess::mime;
use mpris::{Metadata as MprisMetadata, PlaybackStatus};
use parking_lot::Mutex;
use smol_str::SmolStr;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_util::sync::CancellationToken;

use crate::{
    config::{
        schema::{
            ActivityType, ActivityTypesConfig, PlayerConfig, StatusDisplayType,
            DEFAULT_PLAYER_APP_ID,
        },
        ConfigManager,
    },
    cover::CoverManager,
    error::DiscordError,
    metadata::{self, MediaMetadata},
    player::{
        canonical_player_bus_name, cmus,
        events::{self, EventOutcome, PlayerEvent, PlayerEventKind},
        health, is_browser_source as classify_browser_source, PlaybackState, Player, PlayerFinder,
        PlayerIdentifier,
    },
    template::{ActivityTexts, TemplateManager},
    utils,
};

use health::TrackFingerprint;

/// Bundled inputs to `Presence::build_activity`. Borrows everywhere
/// except the small `Copy` enums to avoid clones on the hot path.
struct ActivityFraming<'a> {
    texts: &'a crate::template::ActivityTexts,
    /// `(start_s, Option<end_s>)`; absent when no timestamp should be sent.
    timing: Option<(u64, Option<u64>)>,
    cover_art_url: Option<&'a str>,
    player_config: &'a PlayerConfig,
    activity_type: ActivityType,
    status_display_type: StatusDisplayType,
}

#[derive(Debug, Clone, PartialEq)]
struct UpdateSnapshot {
    playback_status: PlaybackStatus,
    track: health::TrackFingerprint,
}

impl UpdateSnapshot {
    fn from_mpris(playback_status: PlaybackStatus, metadata: &MprisMetadata) -> Self {
        Self {
            playback_status,
            track: health::TrackFingerprint::from_mpris(metadata),
        }
    }
}

fn track_identity_changed(previous: &TrackFingerprint, current: &TrackFingerprint) -> bool {
    previous.track_id != current.track_id
        || previous.url != current.url
        || previous.title != current.title
        || previous.artists != current.artists
}

fn resolve_status_display_type(player_config: &PlayerConfig) -> StatusDisplayType {
    if player_config.app_id == DEFAULT_PLAYER_APP_ID
        && player_config.status_display_type == StatusDisplayType::Name
        && configured_activity_name(player_config).is_none()
    {
        StatusDisplayType::State
    } else {
        player_config.status_display_type
    }
}

fn configured_activity_name(player_config: &PlayerConfig) -> Option<&str> {
    // If the player config has `use_app_name = true`, the app name is used instead of the name.
    if player_config.use_app_name {
        return None;
    }

    player_config
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
}

fn summarize_log_value_with_limit(
    key: &str,
    value: &dyn std::fmt::Debug,
    max_chars: usize,
) -> String {
    let rendered = format!("{:?}", value);
    let rendered_len = rendered.chars().count();
    let looks_like_embedded_art = key.eq_ignore_ascii_case("mpris:artUrl")
        && (rendered.contains("data:") || rendered.contains(";base64,"));

    if looks_like_embedded_art || rendered_len > max_chars {
        let truncated: String = rendered.chars().take(max_chars).collect();
        let reason = if looks_like_embedded_art {
            "embedded art"
        } else {
            "truncated"
        };
        format!("{}… [{}; {} chars total]", truncated, reason, rendered_len)
    } else {
        rendered
    }
}

fn summarize_log_value(key: &str, value: &dyn std::fmt::Debug) -> String {
    summarize_log_value_with_limit(key, value, 240)
}

fn summarize_metadata_for_log(metadata: &MprisMetadata) -> String {
    const MAX_ENTRIES: usize = 24;
    const MAX_VALUE_CHARS: usize = 96;

    let total = metadata.iter().count();
    let mut entries = metadata
        .iter()
        .take(MAX_ENTRIES)
        .map(|(key, value)| {
            format!(
                "{}={}",
                key,
                summarize_log_value_with_limit(key, value, MAX_VALUE_CHARS)
            )
        })
        .collect::<Vec<_>>();

    if total > MAX_ENTRIES {
        entries.push(format!("… {} more", total - MAX_ENTRIES));
    }

    format!("Metadata({} entries) {{{}}}", total, entries.join(", "))
}

/// Only the presence owner can consume a result or write to Discord. Dropping
/// the receiver invalidates even a result queued immediately before a skip.
struct PendingArtwork {
    snapshot: UpdateSnapshot,
    decision: health::ArtDecision,
    receiver: oneshot::Receiver<Option<String>>,
    _cancel: tokio_util::sync::DropGuard,
}

impl PendingArtwork {
    fn start<F>(
        snapshot: UpdateSnapshot,
        decision: health::ArtDecision,
        notify: Arc<Notify>,
        timeout: Option<Duration>,
        fetch: impl FnOnce(CancellationToken) -> F,
    ) -> Self
    where
        F: std::future::Future<Output = Option<String>> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let cancel = CancellationToken::new();
        let task_token = cancel.clone();
        let lookup = fetch(task_token.clone());
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = task_token.cancelled() => return,
                result = async {
                    if let Some(limit) = timeout {
                        match tokio::time::timeout(limit, lookup).await {
                            Ok(result) => result,
                            Err(_) => {
                                debug!("Artwork deadline elapsed");
                                task_token.cancel();
                                None
                            }
                        }
                    } else {
                        lookup.await
                    }
                } => result,
            };
            if sender.send(result).is_ok() {
                notify.notify_one();
            }
        });
        Self {
            snapshot,
            decision,
            receiver,
            _cancel: cancel.drop_guard(),
        }
    }
}

pub struct Presence {
    player: Player,
    /// Cached identifier for the currently active player connection.
    /// Updated whenever the underlying bus name or unique connection changes.
    player_id: PlayerIdentifier,
    template_manager: Arc<TemplateManager>,
    cover_manager: Arc<CoverManager>,
    last_player_state: Option<PlaybackState>,
    cmus: cmus::CmusState,
    discord_client: Option<Arc<Mutex<DiscordIpcClient>>>,
    /// The Discord application id the current `discord_client` was opened with.
    /// Each cycle re-resolves the effective app id (player + web_player overlay).
    /// A mismatch triggers IPC client recycling so the new app's icon/name
    /// takes effect.
    last_effective_app_id: Mutex<Option<String>>,
    needs_initial_connection: AtomicBool,
    needs_reconnection: AtomicBool,
    error_logged: AtomicBool,
    last_reconnect_attempt: Mutex<Instant>,
    update_generation: u64,
    artwork_ready: Arc<Notify>,
    pending_artwork: Option<PendingArtwork>,
    /// Unified staleness state machine. Replaces the 6 scattered fields that
    /// previously tracked stale YouTube art, stalled position, startup confirmation, etc.
    health: parking_lot::Mutex<health::PlayerHealth>,
    /// Last cover URL successfully resolved for the current update generation.
    /// Used so later same-track activity refreshes don't clear artwork.
    last_resolved_cover_art: Option<(u64, String)>,
    /// Track identifier of the last pushed track (used in polling mode to detect
    /// track changes and bump `update_generation`).
    last_pushed_track_id: Mutex<Option<String>>,
    /// URL of the last pushed track. Used alongside `last_pushed_track_id` to
    /// detect track changes (plasma-browser-integration reuses the same track_id).
    last_pushed_track_url: Mutex<Option<String>>,
    /// Art URL of the last pushed track. Used alongside track_id and url to
    /// detect track changes when plasma-browser-integration updates artUrl
    /// a few seconds after the track metadata rolls over.
    last_pushed_art_url: Mutex<Option<String>>,
    /// Snapshot of the last rendered activity (playback_status + fingerprint).
    /// Used to skip template rendering when nothing changed between events
    /// (e.g. periodic Playing events on the same track).
    last_rendered_snapshot: Option<UpdateSnapshot>,
    /// Volume at the time of the last template render. Stored separately
    /// because UpdateSnapshot doesn't include volume.
    last_rendered_volume: Option<f64>,
    /// Cached activity texts from the last template render. Reused when
    /// `last_rendered_snapshot` matches the current state.
    last_activity_texts: Option<crate::template::ActivityTexts>,
    /// Last track observed by either update path. Unlike playback state, this
    /// includes artists and catches metadata-only stream changes.
    last_observed_track: Option<TrackFingerprint>,
    /// Tracks whether a Discord activity (push) is currently displayed.
    /// Set `true` after a successful push, `false` after a clear.
    /// Prevents redundant Clear→Clear log spam from duplicate players.
    discord_activity_is_set: Arc<AtomicBool>,
    /// False until the first Discord push completes. When false, the health
    /// tracker is bypassed so initial discovery always pushes at least once.
    /// Prevents `track_ended` from swallowing a freshly-discovered player.
    first_update_done: AtomicBool,
    config: Arc<ConfigManager>,
    /// Cancellation flag for the per-player event listener thread (event-driven mode only).
    listener_cancel: Option<Arc<AtomicBool>>,
    /// Join handle for prompt, deterministic listener shutdown.
    listener_handle: Option<JoinHandle<()>>,
    /// The MPRIS bus name the active listener is bound to (used to detect winner-bus handoff).
    listener_bus: Option<SmolStr>,
    /// Monotonic identity used to reject delayed events from replaced listeners.
    listener_generation: u64,
}

impl Presence {
    pub fn new(
        player: Player,
        template_manager: Arc<TemplateManager>,
        cover_manager: Arc<CoverManager>,
        config: Arc<ConfigManager>,
        artwork_ready: Arc<Notify>,
    ) -> Self {
        let player_bus_name = canonical_player_bus_name(player.bus_name());
        let player_config = config.get_player_config(player.identity(), &player_bus_name);
        info!("Initializing presence for player: {}", player.identity());
        trace!("Using Discord application ID: {}", player_config.app_id);
        trace!("Player configuration: {:#?}", player_config);
        let player_id = PlayerIdentifier::from(&player);
        let is_browser = Self::is_browser_source(player.bus_name(), player.identity());
        let health = if is_browser {
            parking_lot::Mutex::new(health::PlayerHealth::confirming(0))
        } else {
            parking_lot::Mutex::new(health::PlayerHealth::healthy(0))
        };
        Self {
            player,
            player_id,
            template_manager,
            cover_manager,
            last_player_state: None,
            cmus: cmus::CmusState::new(),
            discord_client: None,
            last_effective_app_id: Mutex::new(None),
            needs_initial_connection: AtomicBool::new(true),
            needs_reconnection: AtomicBool::new(false),
            error_logged: AtomicBool::new(false),
            last_reconnect_attempt: Mutex::new(Instant::now()),
            update_generation: 0,
            artwork_ready,
            pending_artwork: None,
            health,
            last_resolved_cover_art: None,
            last_pushed_track_id: parking_lot::Mutex::new(None),
            last_pushed_track_url: parking_lot::Mutex::new(None),
            last_pushed_art_url: parking_lot::Mutex::new(None),
            last_rendered_snapshot: None,
            last_rendered_volume: None,
            last_activity_texts: None,
            last_observed_track: None,
            discord_activity_is_set: Arc::new(AtomicBool::new(false)),
            first_update_done: AtomicBool::new(false),
            config,
            listener_cancel: None,
            listener_handle: None,
            listener_bus: None,
            listener_generation: 0,
        }
    }

    /// Determine if this player is a browser-based source (e.g. Plasma Browser
    /// Integration, Firefox, Chromium). Browser sources get tighter stall
    /// thresholds and a confirming state that blocks the first push until
    /// position moves.
    fn is_browser_source(bus_name: &str, identity: &str) -> bool {
        classify_browser_source(bus_name, identity)
    }

    /// Returns the identifier of the currently tracked player connection.
    pub fn player_id(&self) -> &PlayerIdentifier {
        &self.player_id
    }

    /// Returns the current track's URL (xesam:url) if available.
    pub fn current_url(&self) -> Option<String> {
        self.player
            .get_metadata()
            .ok()
            .and_then(|m| m.url().map(|s| s.to_string()))
    }

    pub fn current_title(&self) -> Option<String> {
        self.player
            .get_metadata()
            .ok()
            .and_then(|m| m.title().map(|s| s.to_string()))
    }

    pub fn initialize_discord_client(&mut self) -> Result<(), DiscordError> {
        if self.discord_client.is_some() {
            return Ok(());
        }
        // Resolve the app id with URL/title context so a tab covered by a
        // `[web_player.*]` override opens its IPC connection with the correct
        // app id directly. Without this, the URL-aware resolution later in
        // `update_activity` would tear the just-opened connection down and
        // reopen it, racing the first `set_activity` write.
        let url = self.current_url();
        let title = self.current_title();
        let (player_config, _) = self.config.get_player_config_with_title_fallback(
            self.player.identity(),
            &canonical_player_bus_name(self.player.bus_name()),
            url.as_deref(),
            title.as_deref(),
        );
        self.initialize_discord_client_with_app_id(&player_config.app_id)
    }

    fn initialize_discord_client_with_app_id(&mut self, app_id: &str) -> Result<(), DiscordError> {
        let client = DiscordIpcClient::new(app_id);
        self.discord_client = Some(Arc::new(Mutex::new(client)));
        self.needs_initial_connection.store(true, Ordering::Relaxed);
        *self.last_effective_app_id.lock() = Some(app_id.to_string());
        Ok(())
    }

    pub fn destroy_discord_client(&mut self) -> Result<(), DiscordError> {
        self.pending_artwork = None;
        self.last_player_state = None;
        if let Some(client) = self.discord_client.take() {
            self.discord_activity_is_set.store(false, Ordering::Relaxed);
            self.needs_reconnection.store(false, Ordering::Relaxed);
            *self.last_effective_app_id.lock() = None;
            debug!(
                "Closing Discord connection for player: {}",
                self.player.identity()
            );
            {
                let mut discord_client = client.lock();
                if let Err(err) = discord_client.clear_activity() {
                    debug!(
                        "Failed to clear Discord activity before closing connection: {}",
                        err
                    );
                }

                discord_client.close().map_err(|err| {
                    error!("Failed to close Discord connection: {}", err);
                    DiscordError::CloseError(err.to_string())
                })?;
            }
            trace!("Discord connection closed successfully");
        }
        Ok(())
    }

    pub async fn update(&mut self, player: Player) -> Result<(), DiscordError> {
        trace!("Updating presence for player: {}", player.identity());

        // The caller (main.rs discovery loop) keys presences by normalized
        // identity (`norm_id`) and may also merge groups that share the same
        // `xesam:url` (e.g. plasma-browser-integration "Zen Browser" and the
        // native "Mozilla zen" endpoint exposing the same tab). After such a
        // merge the winner passed in here can carry a different verbatim
        // identity, bus name, or unique connection name than what we last
        // stored. Treat any of those changes as a connection handoff: refresh
        // our cached player reference and reset playback state so the next
        // cycle pushes a full update with the new identity's app id.
        if player.identity() != self.player.identity()
            || player.bus_name() != self.player.bus_name()
            || player.unique_name() != self.player.unique_name()
        {
            let new_id = PlayerIdentifier::from(&player);
            debug!(
                "Player connection changed: {} ({}:{}) -> {} ({}:{})",
                self.player.identity(),
                self.player_id.player_bus_name,
                self.player_id.unique_name,
                player.identity(),
                new_id.player_bus_name,
                new_id.unique_name,
            );
            self.pending_artwork = None;
            self.player_id = new_id;
            self.player = player;
            self.last_player_state = None;
            self.cmus.reset();
            *self.last_pushed_track_id.lock() = None;
            *self.last_pushed_track_url.lock() = None;
            *self.last_pushed_art_url.lock() = None;
            self.last_resolved_cover_art = None;
            self.last_observed_track = None;
            // Reset health on connection handoff (new underlying player).
            let is_browser =
                Self::is_browser_source(self.player.bus_name(), self.player.identity());
            *self.health.lock() = if is_browser {
                health::PlayerHealth::confirming(self.update_generation)
            } else {
                health::PlayerHealth::healthy(self.update_generation)
            };
            // Skip Discord update this cycle; full update happens next poll.
            return Ok(());
        }

        let Some(_discord_client) = &self.discord_client else {
            return Ok(());
        };

        self.ensure_connection()?;

        // Stale-connection guard: bridge players get their MPRIS object
        // recreated when the bridge prunes/re-creates sources. The stored
        // `self.player` D-Bus connection can return stale status (Paused)
        // even when the player is actually Playing. Verify by creating a
        // fresh player object when status is unexpectedly non-Playing.
        let raw_status = self.player.get_playback_status().map_err(|err| {
            error!("Failed to get playback status: {}", err);
            DiscordError::ActivityError(format!("Failed to get playback status: {}", err))
        })?;
        let playback_status = if raw_status == PlaybackStatus::Playing {
            PlaybackStatus::Playing
        } else {
            // Re-check with a fresh connection to rule out stale state.
            recheck_playback_status(self.player.bus_name())
                .await
                .unwrap_or(raw_status)
        };
        let metadata = match self.player.get_metadata() {
            Ok(m) => m,
            Err(e) => {
                warn!("Failed to get metadata for player: {}", e);
                return Ok(());
            }
        };
        let track = health::TrackFingerprint::from_mpris(&metadata);
        trace!(
            "Raw MPRIS metadata: {}",
            summarize_metadata_for_log(&metadata)
        );
        let position = self.player.get_position().unwrap_or_default();
        let now = Instant::now();
        let generation = self.update_generation;
        let is_browser = Self::is_browser_source(self.player.bus_name(), self.player.identity());

        let input = health::HealthCheckInput {
            playback_status,
            position,
            track: &track,
            track_length: track.length,
            is_browser_source: is_browser,
            generation,
            now,
            last_event: now, // latest event is right now
        };

        // --- Early-exit: skip Discord pushes if nothing changed since last
        //     tick, but still let health observe normal position progress so
        //     browser sources don't look "silent" after long playback.
        let start_time = Instant::now();
        let new_state = PlaybackState::from_with_status(&self.player, playback_status, &metadata);
        let dbus_delay = start_time.elapsed();
        let effective_interval = if self.config.event_driven() {
            self.config.fallback_poll_interval()
        } else {
            self.config.interval()
        };
        let significant_change =
            self.last_player_state
                .as_ref()
                .map(|previous_state| {
                    self.last_observed_track.as_ref().is_some_and(|last| {
                        last.title != track.title || last.artists != track.artists
                    }) || new_state.has_significant_changes(previous_state)
                        || new_state.has_position_jump(
                            previous_state,
                            Duration::from_millis(effective_interval),
                            dbus_delay,
                        )
                })
                .unwrap_or(true);

        if !significant_change {
            trace!("Skipping Discord push - no significant changes detected");
            self.health.lock().observe_progress(&input);
            self.last_player_state = Some(new_state);
            return Ok(());
        }

        // Skip health check on the very first update (initial discovery): we
        // must push at least once so Discord shows the player at all. The
        // health tracker might fire `track_ended` immediately if the initial
        // position happens to be near the end of a long track, causing the
        // player to silently disappear from rich presence.
        let outcome = if self.first_update_done.load(Ordering::Relaxed) {
            let mut health = self.health.lock();
            health.transition(&input)
        } else {
            self.first_update_done.store(true, Ordering::Relaxed);
            health::TransitionOutcome::Push {
                art_decision: health::ArtDecision::default(),
            }
        };

        match outcome {
            health::TransitionOutcome::Push { art_decision } => {
                self.last_player_state = Some(new_state);
                self.update_activity(art_decision, Some(playback_status), None).await.map_err(|err| {
                    if matches!(err, DiscordError::ActivityError(_)) {
                        if !self.error_logged.load(Ordering::Relaxed) {
                            warn!("Discord connection error, will attempt to reconnect next update");
                            self.error_logged.store(true, Ordering::Relaxed);
                        }
                        self.last_player_state = None;
                        self.needs_reconnection.store(true, Ordering::Relaxed);
                    }
                    err
                })?;
                // Update previous URL/art_url reference for next tick's track-change check.
                if let Some(ref url) = track.url {
                    *self.last_pushed_track_url.lock() = Some(url.clone());
                }
                if let Some(ref art_url) = track.art_url {
                    *self.last_pushed_art_url.lock() = Some(art_url.clone());
                }
            }
            health::TransitionOutcome::Clear => {
                self.clear_discord_activity_with_reason(&format!(
                    "Clearing Discord activity - player {} is stalled/stopped/paused",
                    self.player.identity()
                ))?;
                // Preserve the latest snapshot so paused/stopped polling does
                // not keep looking like a fresh significant change every tick.
                self.last_player_state = Some(new_state);
            }
            health::TransitionOutcome::Noop => {
                trace!("Noop from health state machine, skipping");
            }
        }

        Ok(())
    }

    /// Push current player state to Discord without consuming the player.
    /// Used on initial discovery in event-driven mode - signals only fire on changes,
    /// so the current state must be pushed once when a new player is first seen.
    pub async fn update_from_current_state(&mut self) -> Result<(), DiscordError> {
        let Some(_) = &self.discord_client else {
            return Ok(());
        };
        self.ensure_connection()?;
        // Seed `last_player_state` so the next polling tick's diff sees no change
        // and skips re-pushing (and re-fetching cover art) for the same track.
        self.last_player_state = Some(PlaybackState::from(&self.player));
        self.update_activity(health::ArtDecision::default(), None, None)
            .await
    }

    fn ensure_connection(&mut self) -> Result<(), DiscordError> {
        const MIN_RECONNECT_INTERVAL: Duration = Duration::from_secs(10);

        let Some(discord_client) = &self.discord_client else {
            return Ok(());
        };

        if self.needs_initial_connection.load(Ordering::Relaxed) {
            debug!("Establishing initial Discord connection");
            discord_client.lock().connect().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to establish Discord connection: {}", err);
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                *self.last_reconnect_attempt.lock() = Instant::now();
                DiscordError::ConnectionError(err.to_string())
            })?;
            debug!("Discord connection established successfully");
            self.needs_initial_connection
                .store(false, Ordering::Relaxed);
            self.error_logged.store(false, Ordering::Relaxed);
        }

        if self.needs_reconnection.load(Ordering::Relaxed) {
            let now = Instant::now();
            let last_attempt = *self.last_reconnect_attempt.lock();

            if now.duration_since(last_attempt) < MIN_RECONNECT_INTERVAL {
                return Ok(());
            }

            if !self.error_logged.load(Ordering::Relaxed) {
                debug!("Attempting to reconnect to Discord");
            }

            *self.last_reconnect_attempt.lock() = now;

            discord_client.lock().reconnect().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to reconnect to Discord: {}", err);
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                DiscordError::ReconnectionError(err.to_string())
            })?;
            debug!("Discord reconnection successful");
            self.needs_reconnection.store(false, Ordering::Relaxed);
            self.error_logged.store(false, Ordering::Relaxed);
            self.last_player_state = None;
        }
        Ok(())
    }

    fn determine_activity_type(
        &self,
        activity_type_config: &ActivityTypesConfig,
        player_config: &PlayerConfig,
        url: Option<&str>,
    ) -> ActivityType {
        trace!(
            "Determining activity type for player: {}",
            self.player.identity()
        );

        if let Some(override_type) = player_config.override_activity_type {
            debug!("Using overridden activity type: {:?}", override_type);
            return override_type;
        }

        if activity_type_config.use_content_type && url.is_some() {
            trace!("Attempting to determine activity type from content type");
            if let Some(content_type) = url.and_then(utils::get_content_type_from_metadata) {
                match content_type.type_() {
                    mime::AUDIO => {
                        debug!("Content type is audio, using Listening activity type");
                        return ActivityType::Listening;
                    }
                    mime::VIDEO | mime::IMAGE => {
                        debug!("Content type is video/image, using Watching activity type");
                        return ActivityType::Watching;
                    }
                    _ => {
                        trace!("Unrecognized content type, falling back to default");
                    }
                }
            }
        }

        debug!(
            "Using default activity type: {:?}",
            activity_type_config.default
        );
        activity_type_config.default
    }

    fn update_snapshot_matches_current(
        &self,
        player: &Player,
        expected: &UpdateSnapshot,
        checkpoint: &str,
    ) -> bool {
        let current_status = match player.get_playback_status() {
            Ok(status) => status,
            Err(err) => {
                warn!(
                    "{}: failed to re-check playback status; discarding stale-safe update: {}",
                    checkpoint, err
                );
                return false;
            }
        };

        if current_status != expected.playback_status {
            trace!(
                "{}: playback status changed from {:?} to {:?}; discarding stale update",
                checkpoint,
                expected.playback_status,
                current_status
            );
            return false;
        }

        let current_metadata = match player.get_metadata() {
            Ok(metadata) => metadata,
            Err(err) => {
                warn!(
                    "{}: failed to re-check metadata; discarding stale-safe update: {}",
                    checkpoint, err
                );
                return false;
            }
        };
        let current_track = TrackFingerprint::from_mpris(&current_metadata);

        if current_track != expected.track {
            trace!(
                "{}: track changed while building Discord activity; discarding stale update. expected={:?}, current={:?}",
                checkpoint,
                expected.track,
                current_track
            );
            return false;
        }

        true
    }

    fn clear_discord_activity_with_reason(&mut self, reason: &str) -> Result<(), DiscordError> {
        self.pending_artwork = None;
        // Skip redundant clears - prevents log spam from duplicate MPRIS
        // players (e.g. firefox + plasma-browser-integration) both emitting
        // frozen-position events for the same stopped track.
        if !self.discord_activity_is_set.load(Ordering::Relaxed) {
            trace!("Skipping redundant clear: {}", reason);
            return Ok(());
        }
        if !self.error_logged.load(Ordering::Relaxed) {
            info!("{}", reason);
        }
        if let Some(discord_client) = self.discord_client.clone() {
            discord_client.lock().clear_activity().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to clear Discord activity: {}", err);
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                DiscordError::ActivityError(err.to_string())
            })?;
            self.discord_activity_is_set.store(false, Ordering::Relaxed);
        }
        Ok(())
    }

    async fn update_activity(
        &mut self,
        art_decision: health::ArtDecision,
        playback_status: Option<PlaybackStatus>,
        completed: Option<(UpdateSnapshot, Option<String>)>,
    ) -> Result<(), DiscordError> {
        if self.discord_client.is_none() {
            return Ok(());
        }

        let playback_status = match playback_status {
            Some(s) => s,
            None => self.player.get_playback_status().map_err(|err| {
                error!("Failed to get playback status: {}", err);
                DiscordError::ActivityError(format!("Failed to get playback status: {}", err))
            })?,
        };

        if playback_status == PlaybackStatus::Stopped || playback_status == PlaybackStatus::Paused {
            if completed.is_some() {
                self.last_player_state = None;
            }
            self.clear_discord_activity_with_reason(&format!(
                "Clearing Discord activity - player {} is {}",
                self.player.identity(),
                if playback_status == PlaybackStatus::Stopped {
                    "stopped"
                } else {
                    "paused"
                }
            ))?;
            return Ok(());
        }

        trace!(
            "Building Discord activity for player: {}",
            self.player.identity()
        );
        let metadata = match self.player.get_metadata() {
            Ok(metadata) => metadata,
            Err(e) => {
                warn!("Failed to get metadata for player: {}", e);
                return Ok(());
            }
        };
        let update_snapshot = UpdateSnapshot::from_mpris(playback_status, &metadata);
        if let Some((expected, url)) = &completed {
            if *expected != update_snapshot {
                self.last_player_state = None;
                return Ok(());
            }
            if let Some(url) = url {
                self.last_resolved_cover_art = Some((self.update_generation, url.clone()));
            }
        }
        let metadata_changed = self.last_observed_track.as_ref().is_some_and(|previous| {
            previous.title != update_snapshot.track.title
                || previous.artists != update_snapshot.track.artists
        });
        self.last_observed_track = Some(update_snapshot.track.clone());
        debug!(
            "Raw MPRIS metadata from player: {}",
            summarize_metadata_for_log(&metadata)
        );

        // Detect a track change relative to the last push and bump the
        // generation counter so any in-flight cover-art task spawned for the
        // previous track aborts before re-pushing its (now stale) result.
        // The event-driven handler may already have bumped this counter; this
        // path makes the same guarantee hold for polling-mode track changes.
        //
        // Also compare art_url: plasma-browser-integration reuses the same
        // track_id AND xesam:url across tracks, and updates artUrl to the
        // correct file 2-5s after the other metadata fields. Bumping the
        // generation on an art_url change both aborts the stale fetch that
        // read the old file AND frees its pending slot so a correct
        // task can spawn with the updated path.
        let track_changed = {
            let track_id = metadata.track_id().map(|id| id.to_string());
            let track_url = metadata.url().map(|url| url.to_string());
            let art_url = metadata.art_url();
            let mut last_id = self.last_pushed_track_id.lock();
            let mut last_url = self.last_pushed_track_url.lock();
            let mut last_art = self.last_pushed_art_url.lock();

            // Stable track_id: only detect change when BOTH are Some and differ.
            // The bridge sometimes drops mpris:trackid on some update cycles;
            // treating absent→present as a change would fire on every alternation.
            let id_changed = match (last_id.as_deref(), track_id.as_deref()) {
                (Some(last), Some(current)) => last != current,
                _ => false,
            };

            let url_changed = match (last_url.as_deref(), track_url.as_deref()) {
                (Some(last), Some(current)) => last != current,
                (None, Some(_)) => true,  // first URL seen
                (Some(_), None) => false, // URL disappeared - keep last
                (None, None) => false,
            };

            // Art URL comparison: strip query params (YouTube cache-busting
            // noise from sqp= and rs= parameters). The path alone identifies
            // the actual image content.
            let art_changed = match (last_art.as_deref(), art_url) {
                (Some(last), Some(current)) => {
                    utils::normalize_art_url(last) != utils::normalize_art_url(current)
                }
                (None, Some(_)) => true,  // first art URL seen
                (Some(_), None) => false, // art URL disappeared - keep last
                (None, None) => false,
            };

            let changed = metadata_changed || id_changed || url_changed || art_changed;
            if changed {
                debug!(
                    "track change detected: id={} url={} art={} gen={}",
                    id_changed, url_changed, art_changed, self.update_generation,
                );
                // Only update stored values when meaningful.
                // Prevents absent/present cycling from overwriting good state.
                if let Some(ref id) = track_id {
                    *last_id = Some(id.clone());
                }
                if let Some(ref url) = track_url {
                    *last_url = Some(url.clone());
                }
                if let Some(art) = art_url {
                    // Store normalized so next poll's comparison is stable.
                    *last_art = Some(utils::normalize_art_url(art));
                }
            }
            changed
        };
        if track_changed {
            self.pending_artwork = None;
            self.update_generation += 1;
        }

        let player_bus_name = canonical_player_bus_name(self.player.bus_name());
        let is_cmus =
            player_bus_name == "cmus" || self.player.identity().eq_ignore_ascii_case("cmus");
        let cmus_override_url = if is_cmus {
            self.cmus.resolve_url(&metadata).await
        } else {
            None
        };

        let raw_metadata = metadata.clone();
        let metadata_source = tokio::task::spawn_blocking(move || {
            Arc::new(metadata::MetadataSource::from_mpris_with_override(
                raw_metadata,
                cmus_override_url,
            ))
        })
        .await
        .map_err(|err| DiscordError::ActivityError(err.to_string()))?;

        debug!("--- Raw MPRIS Metadata Start ---");
        if let Some(mpris_meta) = metadata_source.mpris_metadata() {
            debug!(
                "MPRIS Metadata Map ({} entries):",
                mpris_meta.iter().count()
            );
            for (key, value) in mpris_meta.iter() {
                debug!(
                    "  MPRIS Key: '{}', Value: {}",
                    key,
                    summarize_log_value(key, value)
                );
            }
        } else {
            debug!("No MPRIS Metadata available in source.");
        }
        debug!("--- Raw MPRIS Metadata End ---");

        // --- Snapshot check: skip template rendering if nothing relevant changed ---
        // The snapshot captures playback_status + TrackFingerprint.  Volume is
        // checked separately because it's part of the template context but not
        // included in UpdateSnapshot.  Position-only updates don't affect templates.
        let volume = self.player.get_volume().ok();

        let mut media_metadata = metadata_source.to_media_metadata();
        let track_url: Option<String> = metadata_source.url();
        let track_url_ref = track_url.as_deref();

        let (player_config, title_suffix) = self.config.get_player_config_with_title_fallback(
            self.player.identity(),
            &player_bus_name,
            track_url_ref,
            media_metadata.title.as_deref(),
        );

        // Strip the matched title suffix (e.g. " | YouTube Music") from the
        // displayed title so Discord shows only the track name.
        if let Some(ref suffix) = title_suffix {
            if let Some(ref mut title) = media_metadata.title {
                if let Some(stripped) = title.strip_suffix(suffix.as_str()) {
                    *title = stripped.trim_end().to_string();
                }
            }
        }

        let snapshot_matches = self
            .last_rendered_snapshot
            .as_ref()
            .is_some_and(|cached| *cached == update_snapshot);

        debug!("Resolved MediaMetadata: {:?}", media_metadata);

        let activity_texts = if snapshot_matches && volume == self.last_rendered_volume {
            // Fast path: nothing that affects template output has changed.
            // Reuse the previously rendered texts - saves 4 Handlebars renders.
            if let Some(ref cached) = self.last_activity_texts {
                trace!(
                    "Skipping template rendering - snapshot and volume unchanged for {}",
                    self.player.identity()
                );
                cached.clone()
            } else {
                // Cache was populated by a previous push for this snapshot/volume
                // (first tick on this track). Fall through to render below.
                self.render_and_cache_texts(
                    playback_status,
                    &media_metadata,
                    &player_config,
                    &update_snapshot,
                    volume,
                )?
            }
        } else {
            self.render_and_cache_texts(
                playback_status,
                &media_metadata,
                &player_config,
                &update_snapshot,
                volume,
            )?
        };

        trace!("Template rendering complete, proceeding to activity push");

        // Reconcile the Discord IPC client when the resolved app id changes
        // (e.g. the active [web_player.*] overlay matched a different service).
        let new_app_id = player_config.app_id.clone();
        let needs_app_swap = {
            let last = self.last_effective_app_id.lock();
            last.as_deref() != Some(new_app_id.as_str())
        };
        if needs_app_swap {
            debug!(
                "Effective Discord app id changed to {} (recycling IPC client)",
                new_app_id
            );
            self.destroy_discord_client()?;
            self.initialize_discord_client_with_app_id(&new_app_id)?;
            self.ensure_connection()?;
        }

        let Some(discord_client) = self.discord_client.clone() else {
            trace!("No Discord client available, skipping activity push");
            return Ok(());
        };

        if !player_config.allow_streaming && track_url_ref.is_some_and(utils::is_streaming_url) {
            self.pending_artwork = None;
            info!(
                "Skipping Discord activity - streaming source blocked for player {}",
                self.player.identity()
            );
            discord_client.lock().clear_activity().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to clear Discord activity: {}", err);
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                DiscordError::ActivityError(err.to_string())
            })?;
            return Ok(());
        }
        let as_elapsed = self.config.time_config().as_elapsed;

        let (start_s, end_s) = if playback_status == PlaybackStatus::Playing {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("Time went backwards");

            let position = self.player.get_position().unwrap_or_default();
            trace!("Player position: {:?}", position);
            let start_dur = now.checked_sub(position).unwrap_or_default();
            trace!("Start duration: {:?}", start_dur);
            let start_s = Some(start_dur.as_secs());
            trace!("Start seconds: {:?}", start_s);

            let length = metadata.length().unwrap_or_default();
            trace!("Length: {:?}", length);
            let end_s = if !as_elapsed && !length.is_zero() {
                start_dur.checked_add(length).map(|end| {
                    trace!("End duration: {:?}", end); // Fix: Log the end duration
                    end.as_secs()
                })
            } else {
                None
            };
            trace!("End seconds: {:?}", end_s);

            (start_s, end_s)
        } else {
            (None, None)
        };

        let activity_type = self.determine_activity_type(
            &self.config.activity_type_config(),
            &player_config,
            track_url_ref,
        );
        let status_display_type = resolve_status_display_type(&player_config);

        let current_generation = self.update_generation;
        let manager = self.cover_manager.clone();
        let source = metadata_source.clone();
        let (art_source, cached_cover) = tokio::task::spawn_blocking(move || {
            let art = source.art_source_with_options(art_decision.source_options);
            let cached =
                manager.try_cached_cover_art(&source, art.as_ref(), art_decision.read_cache);
            (art, cached)
        })
        .await
        .map_err(|err| DiscordError::ActivityError(err.to_string()))?;
        let cover = cached_cover.or_else(|| {
            metadata_source
                .mpris_metadata()?
                .art_url()
                .filter(|url| CoverManager::is_direct_url_allowed(url))
                .map(str::to_owned)
        });
        if let Some(url) = cover {
            self.last_resolved_cover_art = Some((current_generation, url));
        }
        let cover_for_push = self
            .last_resolved_cover_art
            .as_ref()
            .filter(|(generation, _)| *generation == current_generation)
            .map(|(_, url)| url.clone());

        // Final checkpoint right before the Discord write so a stale push
        // cannot overwrite a newer song/status.
        if !self.update_snapshot_matches_current(
            &self.player,
            &update_snapshot,
            "before Discord update",
        ) {
            self.last_player_state = None;
            return Ok(());
        }

        if cover_for_push.is_some() {
            self.pending_artwork = None;
        } else if completed.is_none() {
            let config = self.config.cover_config();
            if self
                .pending_artwork
                .as_ref()
                .is_none_or(|job| job.snapshot != update_snapshot)
            {
                let manager = self.cover_manager.clone();
                let source = Arc::clone(&metadata_source);
                let timeout = config
                    .wait_for_artwork
                    .then(|| Duration::from_millis(config.artwork_timeout_ms));
                self.pending_artwork = Some(PendingArtwork::start(
                    update_snapshot,
                    art_decision,
                    self.artwork_ready.clone(),
                    timeout,
                    move |token| async move {
                        match manager
                            .get_cover_art(art_source, &source, art_decision.read_cache, &token)
                            .await
                        {
                            Ok(url) => url,
                            Err(err) => {
                                warn!("Artwork lookup failed: {}", err);
                                None
                            }
                        }
                    },
                ));
            }
            if config.wait_for_artwork {
                return Ok(());
            }
        }

        if !self.error_logged.load(Ordering::Relaxed) {
            debug!("Updating Discord activity");
            debug!(
                "Activity payload: details={:?}, state={:?}, large_text={:?}, small_text={:?}, cover_art={:?}, activity_type={:?}",
                activity_texts.details,
                activity_texts.state,
                activity_texts.large_text,
                activity_texts.small_text,
                cover_for_push,
                activity_type,
            );
        }
        let details = activity_texts.details.clone();
        tokio::task::spawn_blocking(move || {
            let activity = Self::build_activity(&ActivityFraming {
                texts: &activity_texts,
                timing: start_s.map(|s| (s, end_s)),
                cover_art_url: cover_for_push.as_deref(),
                player_config: &player_config,
                activity_type,
                status_display_type,
            });
            discord_client
                .lock()
                .set_activity(activity)
                .map_err(|err| DiscordError::ActivityError(err.to_string()))
        })
        .await
        .map_err(|err| DiscordError::ActivityError(err.to_string()))?
        .map_err(|err| {
            self.last_player_state = None;
            self.needs_reconnection.store(true, Ordering::Relaxed);
            if !self.error_logged.load(Ordering::Relaxed) {
                error!("Failed to set Discord activity: {}", err);
                self.error_logged.store(true, Ordering::Relaxed);
            }
            err
        })?;
        self.discord_activity_is_set.store(true, Ordering::Relaxed);
        if !self.error_logged.load(Ordering::Relaxed) {
            info!(
                "Updated Discord activity for {} - {} ({:?})",
                self.player.identity(),
                details,
                playback_status
            );
        }
        self.error_logged.store(false, Ordering::Relaxed);

        Ok(())
    }

    pub async fn publish_ready_artwork(&mut self) -> Result<(), DiscordError> {
        let Some(job) = self.pending_artwork.as_mut() else {
            return Ok(());
        };
        let url = match job.receiver.try_recv() {
            Ok(url) => url,
            Err(oneshot::error::TryRecvError::Empty) => return Ok(()),
            Err(oneshot::error::TryRecvError::Closed) => None,
        };
        let job = self.pending_artwork.take().expect("pending artwork");
        if url.is_none() && !self.config.cover_config().wait_for_artwork {
            return Ok(());
        }
        // Re-sample status, position, templates and the effective application.
        // An event may still be queued when the provider finishes.
        let result = self
            .update_activity(job.decision, None, Some((job.snapshot, url)))
            .await;
        if matches!(result, Err(DiscordError::ActivityError(_))) {
            self.last_player_state = None;
            self.needs_reconnection.store(true, Ordering::Relaxed);
        }
        result
    }

    /// Render templates and populate the snapshot/volume/texts cache.
    /// Centralised so the fast-path fallthrough and full-path don't diverge.
    fn render_and_cache_texts(
        &mut self,
        playback_status: PlaybackStatus,
        metadata: &MediaMetadata,
        player_config: &PlayerConfig,
        snapshot: &UpdateSnapshot,
        volume: Option<f64>,
    ) -> Result<ActivityTexts, DiscordError> {
        trace!(
            "Rendering templates - snapshot or volume changed for {}",
            self.player.identity()
        );
        let texts = self.template_manager.render_activity_texts(
            &self.player,
            playback_status,
            metadata.clone(),
            player_config.name.as_deref(),
        )?;
        self.last_rendered_snapshot = Some(snapshot.clone());
        self.last_rendered_volume = volume;
        self.last_activity_texts = Some(texts.clone());
        Ok(texts)
    }

    fn build_activity<'a>(framing: &ActivityFraming<'a>) -> Activity<'a> {
        let mut activity = Activity::default()
            .activity_type(framing.activity_type.into())
            .status_display_type(framing.status_display_type.into());

        if let Some(name) = configured_activity_name(framing.player_config) {
            activity = activity.name(name);
        }

        if !framing.texts.details.is_empty() {
            activity = activity.details(&framing.texts.details);
        }
        if !framing.texts.state.is_empty() {
            activity = activity.state(&framing.texts.state);
        }

        if let Some((start, end)) = framing.timing {
            activity = activity.timestamps({
                let ts = Timestamps::default().start(start as i64);
                if let Some(end) = end {
                    ts.end(end as i64)
                } else {
                    ts
                }
            });
        }

        let mut assets = Assets::default();
        if let Some(img_url) = framing.cover_art_url {
            assets = assets.large_image(img_url);
            if !framing.texts.large_text.is_empty() {
                assets = assets.large_text(&framing.texts.large_text);
            }
            if framing.player_config.show_icon {
                assets = assets.small_image(framing.player_config.icon.as_str());
                if !framing.texts.small_text.is_empty() {
                    assets = assets.small_text(&framing.texts.small_text);
                }
            }
        } else {
            assets = assets.large_image(framing.player_config.icon.as_str());
            if !framing.texts.large_text.is_empty() {
                assets = assets.large_text(&framing.texts.large_text);
            }
        }
        activity = activity.assets(assets);

        activity
    }

    pub fn update_managers(
        &mut self,
        template_manager: Arc<TemplateManager>,
        cover_manager: Arc<CoverManager>,
        config: Arc<ConfigManager>,
    ) {
        trace!(
            "Updating presence managers for player: {}",
            self.player.identity()
        );
        self.pending_artwork = None;
        self.template_manager = template_manager;
        self.cover_manager = cover_manager;
        self.config = config;
        trace!("Presence managers updated successfully");

        self.last_player_state = None;
        self.cmus.reset();
        *self.last_pushed_track_id.lock() = None;
        *self.last_pushed_track_url.lock() = None;
        *self.last_pushed_art_url.lock() = None;
        self.last_resolved_cover_art = None;
        self.last_observed_track = None;
    }

    /// Event-driven mode entry point. Returns `ShouldRemove` when the listener has terminated
    /// and the presence entry should be dropped from the registry.
    pub async fn handle_event(
        &mut self,
        kind: PlayerEventKind,
    ) -> Result<EventOutcome, DiscordError> {
        trace!("handling {:?} for {}", kind, self.player.identity());

        match kind {
            PlayerEventKind::ListenerExited => {
                debug!(
                    "player {} reported shutdown via event stream",
                    self.player.identity()
                );
                return Ok(EventOutcome::ShouldRemove);
            }
            PlayerEventKind::ListenerError(msg) => {
                warn!("listener error for {}: {}", self.player.identity(), msg);
                return Ok(EventOutcome::Continue);
            }
            PlayerEventKind::Refresh => {}
        }

        let Some(_discord_client) = &self.discord_client else {
            return Ok(EventOutcome::Continue);
        };

        self.ensure_connection()?;

        let metadata = match self.player.get_metadata() {
            Ok(metadata) => metadata,
            Err(err) => {
                warn!("Failed to get metadata in handle_event: {}", err);
                return Ok(EventOutcome::Continue);
            }
        };
        let playback_status = self
            .player
            .get_playback_status()
            .unwrap_or(PlaybackStatus::Stopped);
        let current_track = TrackFingerprint::from_mpris(&metadata);
        let previous_track = self.last_observed_track.as_ref().or_else(|| {
            self.last_rendered_snapshot
                .as_ref()
                .map(|snapshot| &snapshot.track)
        });
        let is_track_change =
            previous_track.is_some_and(|previous| track_identity_changed(previous, &current_track));
        self.last_observed_track = Some(current_track.clone());

        if is_track_change {
            self.last_player_state = None;
            self.pending_artwork = None;
            self.update_generation += 1;
        }

        // Get current track's art decision from the health state machine.
        // For track changes, run a full health transition so the state
        // machine can react to the new track.
        // Other events keep the existing snapshot behaviour.
        let art_decision;
        if is_track_change {
            let position = self.player.get_position().unwrap_or_default();
            let now = Instant::now();
            let is_browser =
                Self::is_browser_source(self.player.bus_name(), self.player.identity());
            let input = health::HealthCheckInput {
                playback_status,
                position,
                track: &current_track,
                track_length: current_track.length,
                is_browser_source: is_browser,
                generation: self.update_generation,
                now,
                last_event: now,
            };
            let outcome = {
                let mut h = self.health.lock();
                h.transition(&input)
            };
            match outcome {
                health::TransitionOutcome::Push {
                    art_decision: ad, ..
                } => {
                    art_decision = ad;
                }
                health::TransitionOutcome::Clear => {
                    self.clear_discord_activity_with_reason(&format!(
                        "Clearing Discord activity - player {} is stalled/stopped/paused (event)",
                        self.player.identity()
                    ))?;
                    return Ok(EventOutcome::Continue);
                }
                health::TransitionOutcome::Noop => {
                    return Ok(EventOutcome::Continue);
                }
            }
        } else {
            // Non-track events: skip Discord push if nothing
            // changed since the last tick (same guard as the polling
            // path in update()). Without this, the bridge's MPRIS
            // signals (e.g. TrackMetadataChanged from each DOM poll,
            // or Playing/Paused from YouTube ad breaks) push to
            // Discord every 1-3 seconds.
            let new_state =
                PlaybackState::from_with_status(&self.player, playback_status, &metadata);
            let effective_interval = if self.config.event_driven() {
                self.config.fallback_poll_interval()
            } else {
                self.config.interval()
            };
            {
                let previous_state = self.last_player_state.as_ref();
                if let Some(prev) = previous_state {
                    let has_sig = new_state.has_significant_changes(prev)
                        || new_state.has_position_jump(
                            prev,
                            Duration::from_millis(effective_interval),
                            Duration::ZERO,
                        );
                    if !has_sig {
                        trace!(
                            "Skipping Discord push from event - no significant changes for {}",
                            self.player.identity()
                        );
                        self.last_player_state = Some(new_state);
                        return Ok(EventOutcome::Continue);
                    }
                }
            }
            self.last_player_state = Some(new_state);

            // Snapshot existing art_decision for the push.
            art_decision = self.health.lock().art_decision(&current_track);
        }
        if let Err(err) = self
            .update_activity(art_decision, Some(playback_status), None)
            .await
        {
            if matches!(err, DiscordError::ActivityError(_)) {
                if !self.error_logged.load(Ordering::Relaxed) {
                    warn!("Discord connection error, will attempt to reconnect next event");
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                self.last_player_state = None;
                self.needs_reconnection.store(true, Ordering::Relaxed);
            }
            return Err(err);
        }

        Ok(EventOutcome::Continue)
    }

    /// Spawn a listener if none exists, or replace the existing one when the underlying
    /// player bus name has changed (e.g. playerctld handoff or player restart).
    pub fn ensure_listener(&mut self, tx: mpsc::Sender<PlayerEvent>, norm_id: SmolStr) {
        let current_bus = SmolStr::new(self.player.bus_name());
        if let Some(existing) = &self.listener_bus {
            let listener_running = self
                .listener_handle
                .as_ref()
                .is_some_and(|handle| !handle.is_finished());
            if existing == &current_bus && listener_running {
                return;
            }
            if existing == &current_bus {
                debug!("listener for {} ended; restarting", norm_id);
            } else {
                debug!(
                    "listener bus changed for {}: {} -> {}; restarting",
                    norm_id, existing, current_bus
                );
            }
            self.stop_listener();
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.listener_generation = self.listener_generation.wrapping_add(1).max(1);
        let handle = events::spawn_listener(
            current_bus.clone(),
            norm_id,
            self.listener_generation,
            tx,
            cancel.clone(),
        );
        self.listener_cancel = Some(cancel);
        self.listener_handle = Some(handle);
        self.listener_bus = Some(current_bus);
    }

    pub fn listener_generation_matches(&self, generation: u64) -> bool {
        self.listener_generation == generation
    }

    /// Cancel and join the listener. Its D-Bus receive loop wakes at least four
    /// times per second, so shutdown does not depend on another player signal.
    pub fn stop_listener(&mut self) {
        if let Some(cancel) = self.listener_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(handle) = self.listener_handle.take() {
            if handle.join().is_err() {
                warn!("MPRIS listener thread panicked");
            }
        }
        self.listener_bus = None;
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.stop_listener();
    }
}

/// Create a fresh D-Bus connection to a player and re-read its playback
/// status. Used to detect stale-connection state where the stored
/// `Presence::player` holds a connection to an old MPRIS object that was
/// replaced (e.g. bridge pruning + re-creating its sources).
async fn recheck_playback_status(bus_name: &str) -> Option<PlaybackStatus> {
    let mut finder = PlayerFinder::new().ok()?;
    finder.set_player_timeout_ms(3000);
    let player = finder
        .iter_players()
        .ok()?
        .filter_map(|p| p.ok())
        .find(|p| p.bus_name() == bus_name)?;
    player.get_playback_status().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str, length: u64) -> TrackFingerprint {
        TrackFingerprint {
            track_id: Some("/track/1".to_string()),
            url: Some("file:///song.flac".to_string()),
            art_url: Some("file:///cover.jpg".to_string()),
            title: Some(title.to_string()),
            artists: vec!["Artist".to_string()],
            length: Some(Duration::from_secs(length)),
        }
    }

    #[tokio::test]
    async fn uncached_artwork_notifies_owner_only_after_provider_finishes() {
        let ready = Arc::new(Notify::new());
        let (send_url, receive_url) = oneshot::channel();
        let snapshot = UpdateSnapshot {
            playback_status: PlaybackStatus::Playing,
            track: track("First", 240),
        };
        let mut job = PendingArtwork::start(
            snapshot,
            health::ArtDecision::default(),
            ready.clone(),
            None,
            |_| async { receive_url.await.ok() },
        );
        assert!(matches!(
            job.receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        send_url
            .send("https://example.test/cover.jpg".to_string())
            .unwrap();
        ready.notified().await;
        assert_eq!(
            job.receiver.try_recv().unwrap().as_deref(),
            Some("https://example.test/cover.jpg")
        );
    }

    #[tokio::test]
    async fn artwork_deadline_wakes_owner_and_cancels_provider() {
        let ready = Arc::new(Notify::new());
        let mut token = None;
        let mut job = PendingArtwork::start(
            UpdateSnapshot {
                playback_status: PlaybackStatus::Playing,
                track: track("Slow", 240),
            },
            health::ArtDecision::default(),
            ready.clone(),
            Some(Duration::from_millis(1)),
            |cancel| {
                token = Some(cancel);
                std::future::pending()
            },
        );
        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        assert_eq!(job.receiver.try_recv().unwrap(), None);
        assert!(token.unwrap().is_cancelled());
    }

    #[tokio::test]
    async fn replacing_pending_track_cancels_work_and_discards_late_result() {
        let (send_url, receive_url) = oneshot::channel();
        let mut token = None;
        let job = PendingArtwork::start(
            UpdateSnapshot {
                playback_status: PlaybackStatus::Playing,
                track: track("Skipped", 240),
            },
            health::ArtDecision::default(),
            Arc::new(Notify::new()),
            None,
            |cancel| {
                token = Some(cancel);
                async { receive_url.await.ok() }
            },
        );
        drop(job);
        assert!(token.unwrap().is_cancelled());
        tokio::task::yield_now().await;
        assert!(send_url.send("obsolete".into()).is_err());
    }

    fn player_config_with(app_id: &str, status_display_type: StatusDisplayType) -> PlayerConfig {
        PlayerConfig {
            app_id: app_id.to_string(),
            status_display_type,
            ..PlayerConfig::default()
        }
    }

    fn activity_payload(name: Option<&str>, use_app_name: bool) -> serde_json::Value {
        let texts = ActivityTexts {
            details: "Track".to_string(),
            state: "Artist".to_string(),
            large_text: String::new(),
            small_text: String::new(),
        };
        let player_config = PlayerConfig {
            name: name.map(str::to_string),
            use_app_name,
            ..PlayerConfig::default()
        };
        let framing = ActivityFraming {
            texts: &texts,
            timing: None,
            cover_art_url: None,
            player_config: &player_config,
            activity_type: ActivityType::Listening,
            status_display_type: StatusDisplayType::Name,
        };

        serde_json::to_value(Presence::build_activity(&framing)).expect("activity should serialize")
    }

    #[test]
    fn default_app_name_status_falls_back_to_state() {
        let config = player_config_with(DEFAULT_PLAYER_APP_ID, StatusDisplayType::Name);

        assert_eq!(
            resolve_status_display_type(&config),
            StatusDisplayType::State
        );
    }

    #[test]
    fn default_app_with_configured_name_keeps_name_status() {
        let mut config = player_config_with(DEFAULT_PLAYER_APP_ID, StatusDisplayType::Name);
        config.name = Some("VLC Media Player".to_string());

        assert_eq!(
            resolve_status_display_type(&config),
            StatusDisplayType::Name
        );
    }

    #[test]
    fn custom_app_keeps_name_status() {
        let config = player_config_with("123456789012345678", StatusDisplayType::Name);

        assert_eq!(
            resolve_status_display_type(&config),
            StatusDisplayType::Name
        );
    }

    #[test]
    fn explicit_non_name_status_is_unchanged() {
        let default_app_state = player_config_with(DEFAULT_PLAYER_APP_ID, StatusDisplayType::State);
        let default_app_details =
            player_config_with(DEFAULT_PLAYER_APP_ID, StatusDisplayType::Details);

        assert_eq!(
            resolve_status_display_type(&default_app_state),
            StatusDisplayType::State
        );
        assert_eq!(
            resolve_status_display_type(&default_app_details),
            StatusDisplayType::Details
        );
    }

    #[test]
    fn activity_uses_nonempty_configured_name() {
        let payload = activity_payload(Some("VLC Media Player"), false);

        assert_eq!(payload["name"], "VLC Media Player");
    }

    #[test]
    fn activity_omits_missing_or_empty_name() {
        assert!(activity_payload(None, false).get("name").is_none());
        assert!(activity_payload(Some(""), false).get("name").is_none());
    }

    #[test]
    fn activity_omits_configured_name_when_using_app_name() {
        let payload = activity_payload(Some("Strawberry"), true);

        assert!(payload.get("name").is_none());
    }

    #[test]
    fn art_log_summary_truncates_embedded_payloads() {
        let data_url = format!("data:image/png;base64,{}", "A".repeat(512));
        let summary = summarize_log_value("mpris:artUrl", &data_url);

        assert!(summary.contains("embedded art"));
        assert!(summary.len() < data_url.len());
        assert!(!summary.contains(&"A".repeat(300)));
    }

    #[test]
    fn metadata_identity_detects_stream_title_changes() {
        assert!(track_identity_changed(
            &track("Old title", 180),
            &track("New title", 180)
        ));
    }

    #[test]
    fn metadata_identity_ignores_length_corrections() {
        assert!(!track_identity_changed(
            &track("Same title", 180),
            &track("Same title", 181)
        ));
    }

    #[test]
    fn metadata_identity_ignores_artwork_refreshes() {
        let previous = track("Same title", 180);
        let mut current = previous.clone();
        current.art_url = Some("https://example.com/new-cover.jpg".into());

        assert!(!track_identity_changed(&previous, &current));
    }
}
