use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use discord_rich_presence::{
    activity::{Activity, Assets, Timestamps},
    DiscordIpc,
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
            ActivityType, ActivityTypesConfig, PlayerConfig, StatusDisplayType, WhileArtworkLoads,
            DEFAULT_PLAYER_APP_ID,
        },
        ConfigManager,
    },
    cover::{sources::ArtSource, CoverManager, MAX_DISCORD_ASSET_URL_LEN},
    discord::{DiscordActivityStatus, DiscordClient, DiscordUser, IpcSocket},
    error::DiscordError,
    metadata::{self, MediaMetadata},
    player::{
        canonical_player_bus_name, cmus,
        events::{self, EventOutcome, PlayerEvent, PlayerEventKind},
        health, is_browser_source as classify_browser_source, ClientError, PlaybackState, Player,
        PlayerIdentifier,
    },
    template::{ActivityTexts, TemplateManager},
    utils,
};

use health::TrackFingerprint;

const DISCORD_TEXT_MAX_UTF16: usize = 128;
const DISCORD_TRUNCATION_ELLIPSIS: char = '…';
const DISCORD_SINGLE_CHAR_PAD: char = '\u{200B}';
const MAX_WARNED_ICONS: usize = 256;

fn is_combining_or_join_char(ch: char) -> bool {
    matches!(
        ch,
        // Thai combining vowels, tone marks, and signs
        '\u{0E31}'
            | '\u{0E34}'..='\u{0E3A}'
            | '\u{0E47}'..='\u{0E4E}'
            // General combining diacritical marks
            | '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
            // Variation selectors, ZWJ, and skin tone modifiers
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{200D}'
            | '\u{1F3FB}'..='\u{1F3FF}'
    )
}

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch, '\u{1F1E6}'..='\u{1F1FF}')
}

/// Normalizes a Discord activity line or hover text to satisfy Discord's
/// 2..=128 UTF-16 code unit limits and omit whitespace-only strings.
pub fn normalize_discord_text(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let utf16_len = text.encode_utf16().count();
    if utf16_len == 1 {
        let mut padded = String::with_capacity(text.len() + DISCORD_SINGLE_CHAR_PAD.len_utf8());
        padded.push_str(text);
        padded.push(DISCORD_SINGLE_CHAR_PAD);
        return padded;
    }
    if utf16_len <= DISCORD_TEXT_MAX_UTF16 {
        return text.to_string();
    }

    let budget = DISCORD_TEXT_MAX_UTF16 - DISCORD_TRUNCATION_ELLIPSIS.len_utf16();
    let mut used = 0usize;
    let mut safe_end = 0usize;
    let mut chars_iter = text.char_indices().peekable();
    while let Some((idx, ch)) = chars_iter.peek().copied() {
        let width = ch.len_utf16();
        if used + width > budget {
            break;
        }
        used += width;
        safe_end = idx + ch.len_utf8();
        chars_iter.next();
    }

    let next_ch = chars_iter.peek().map(|&(_, ch)| ch);
    let mut trimmed_end = safe_end;
    if next_ch.is_some_and(is_combining_or_join_char) || text[..trimmed_end].ends_with('\u{200D}') {
        while let Some((prev_idx, prev_ch)) = text[..trimmed_end].char_indices().next_back() {
            trimmed_end = prev_idx;
            if !is_combining_or_join_char(prev_ch) {
                if text[..trimmed_end].ends_with('\u{200D}') {
                    continue;
                }
                break;
            }
        }
        if trimmed_end > 0 {
            safe_end = trimmed_end;
        }
    } else if next_ch.is_some_and(is_regional_indicator) {
        let trailing_ri = text[..trimmed_end]
            .chars()
            .rev()
            .take_while(|&ch| is_regional_indicator(ch))
            .count();
        if trailing_ri % 2 == 1 {
            if let Some((prev_idx, _)) = text[..trimmed_end].char_indices().next_back() {
                if prev_idx > 0 {
                    safe_end = prev_idx;
                }
            }
        }
    }

    let mut out = String::with_capacity(safe_end + DISCORD_TRUNCATION_ELLIPSIS.len_utf8());
    out.push_str(&text[..safe_end]);
    out.push(DISCORD_TRUNCATION_ELLIPSIS);
    out
}

fn normalize_activity_texts(texts: &ActivityTexts) -> ActivityTexts {
    ActivityTexts {
        details: normalize_discord_text(&texts.details),
        state: normalize_discord_text(&texts.state),
        large_text: normalize_discord_text(&texts.large_text),
        small_text: normalize_discord_text(&texts.small_text),
    }
}

fn invalid_icon_reason(icon: &str) -> Option<&'static str> {
    let trimmed = icon.trim();
    if trimmed.is_empty() {
        return Some("icon is empty");
    }
    if icon.encode_utf16().count() > MAX_DISCORD_ASSET_URL_LEN {
        return Some("icon exceeds Discord's 300-character limit");
    }
    let lower = icon.to_ascii_lowercase();
    if lower.starts_with("file://")
        || icon.starts_with('/')
        || icon
            .as_bytes()
            .get(1)
            .is_some_and(|b| *b == b':' && icon.as_bytes()[0].is_ascii_alphabetic())
    {
        return Some("local file paths cannot be used by Discord");
    }
    if lower.starts_with("data:") {
        return Some("data URIs cannot be used by Discord");
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let Ok(parsed) = url::Url::parse(icon) else {
            return Some("icon URL is invalid");
        };
        if CoverManager::is_local_or_private_url(icon) {
            return Some("local or private hosts cannot be reached by Discord");
        }
        let path = parsed.path().to_ascii_lowercase();
        for ext in [".svg", ".svgz", ".bmp", ".tif", ".tiff", ".ico", ".heic"] {
            if path.ends_with(ext) {
                return Some("image format is not listed as supported by Discord");
            }
        }
        return None;
    }
    if icon.contains("://") {
        return Some("unsupported URL scheme");
    }
    if icon
        .chars()
        .any(|ch| ch.is_whitespace() || ch == '/' || ch == '\\')
    {
        return Some("icon is neither a valid web URL nor a Discord asset key");
    }
    None
}

fn warn_if_invalid_icon(icon: &str, player_identity: &str) {
    let Some(reason) = invalid_icon_reason(icon) else {
        return;
    };
    static WARNED_ICONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let warned = WARNED_ICONS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut set = warned.lock();
    if set.contains(icon) {
        return;
    }
    if set.len() < MAX_WARNED_ICONS {
        set.insert(icon.to_string());
    }
    drop(set);
    warn!(
        "Player icon for {} may not display in Discord ({})",
        player_identity, reason
    );
    debug!("Player icon {icon} may not display in Discord: {reason}");
}

/// Why a player has no activity, for the causes that outlast a moment.
fn pick_not_shown_reason(
    disconnected: bool,
    unreadable: bool,
    waiting_for_cover: bool,
    stalled: bool,
) -> Option<&'static str> {
    [
        (disconnected, "discord_connection"),
        (unreadable, "unreadable_player"),
        (waiting_for_cover, "waiting_for_cover"),
        (stalled, "stalled"),
    ]
    .into_iter()
    .find_map(|(applies, reason)| applies.then_some(reason))
}

const MIN_RECONNECT_INTERVAL: Duration = Duration::from_secs(10);
const PROGRESS_DRIFT_THRESHOLD_SECS: u64 = 5;
const PROGRESS_DRIFT_COOLDOWN: Duration = Duration::from_secs(15);

fn sent_activity_start(last_sent: Option<&serde_json::Value>) -> Option<i64> {
    last_sent?.get("timestamps")?.get("start")?.as_i64()
}

fn progress_bar_drifted(
    playback_status: PlaybackStatus,
    sent_start_s: Option<i64>,
    previous_position: Option<u32>,
    current_position: Option<Duration>,
    now: SystemTime,
    last_drift_resend: Option<SystemTime>,
) -> bool {
    if playback_status != PlaybackStatus::Playing {
        return false;
    }
    let (Some(sent_start_s), Some(previous_position), Some(current_position)) =
        (sent_start_s, previous_position, current_position)
    else {
        return false;
    };
    if current_position.as_secs() <= u64::from(previous_position) {
        return false;
    }
    if last_drift_resend
        .and_then(|last| now.duration_since(last).ok())
        .is_some_and(|elapsed| elapsed < PROGRESS_DRIFT_COOLDOWN)
    {
        return false;
    }
    let Ok(now_since_epoch) = now.duration_since(UNIX_EPOCH) else {
        return false;
    };
    let expected_start_s = now_since_epoch
        .checked_sub(current_position)
        .unwrap_or_default()
        .as_secs() as i64;
    expected_start_s.abs_diff(sent_start_s) >= PROGRESS_DRIFT_THRESHOLD_SECS
}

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
        || title_changed(previous.title.as_deref(), current.title.as_deref())
        || artists_changed(&previous.artists, &current.artists)
}

/// A player that blanks its title mid-skip still plays the same track, so an
/// empty or missing title never counts as a change.
fn title_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    match current.map(str::trim).filter(|title| !title.is_empty()) {
        Some(current) => previous.map(str::trim) != Some(current),
        None => false,
    }
}

/// Same rule for artists: a missing or empty list keeps the previous artists.
fn artists_changed(previous: &[String], current: &[String]) -> bool {
    let present = |artists: &[String]| -> Vec<String> {
        artists
            .iter()
            .map(|artist| artist.trim())
            .filter(|artist| !artist.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let current = present(current);
    if current.is_empty() {
        return false;
    }
    present(previous) != current
}

/// Keep the last known title and artists when the player blanks them, so the
/// next real value is not mistaken for a new track.
fn inherit_blank_identity(
    previous: Option<&TrackFingerprint>,
    mut current: TrackFingerprint,
) -> TrackFingerprint {
    let Some(previous) = previous else {
        return current;
    };
    if current
        .title
        .as_deref()
        .map(str::trim)
        .is_none_or(|title| title.is_empty())
    {
        current.title = previous.title.clone();
    }
    if current
        .artists
        .iter()
        .all(|artist| artist.trim().is_empty())
    {
        current.artists = previous.artists.clone();
    }
    current
}

/// Whether two activities look alike on the card. The start and end move by a
/// second or so between two reads of the same position.
fn looks_the_same(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, left)| {
                    let Some(right) = b.get(key) else {
                        return false;
                    };
                    match (key.as_str(), left.as_i64(), right.as_i64()) {
                        ("start" | "end", Some(left), Some(right)) => left.abs_diff(right) <= 2,
                        _ => looks_the_same(left, right),
                    }
                })
        }
        _ => a == b,
    }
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
    /// Track generation the lookup belongs to. A newer track makes the job
    /// stale without cancelling a lookup that still belongs to the current one.
    generation: u64,
    decision: health::ArtDecision,
    /// When the fallback should publish whether or not the lookup finished.
    /// The lookup keeps running past it and still publishes for this track.
    deadline: Option<tokio::time::Instant>,
    /// Whether the deadline fallback already published for this job.
    fallback_published: bool,
    receiver: oneshot::Receiver<Option<String>>,
    _cancel: tokio_util::sync::DropGuard,
}

impl PendingArtwork {
    fn start<F>(
        generation: u64,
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
        let deadline = timeout.map(|limit| tokio::time::Instant::now() + limit);
        tokio::spawn(async move {
            tokio::pin!(lookup);
            let sleep = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(sleep);
            let mut deadline_reported = false;
            loop {
                tokio::select! {
                    // The job was dropped; discard the result with it.
                    _ = task_token.cancelled() => break,
                    // The result is delivered even after the deadline passed:
                    // the owner decides whether it is still worth publishing.
                    result = &mut lookup => {
                        if sender.send(result).is_ok() {
                            notify.notify_one();
                        }
                        break;
                    }
                    // The deadline only wakes the owner; the lookup keeps
                    // running so its cover can still publish for this track.
                    _ = &mut sleep, if !deadline_reported => {
                        deadline_reported = true;
                        notify.notify_one();
                    }
                }
            }
        });
        Self {
            generation,
            decision,
            deadline,
            fallback_published: false,
            receiver,
            _cancel: cancel.drop_guard(),
        }
    }
}

/// In-flight artwork lookup state for one player.
struct ArtworkTracker {
    job: Option<PendingArtwork>,
    /// Track generation whose lookup failed or hit its deadline. Seek and
    /// resume pushes for that generation publish at once instead of waiting
    /// out another full timeout.
    settled: Option<u64>,
}

impl ArtworkTracker {
    fn new() -> Self {
        Self {
            job: None,
            settled: None,
        }
    }

    fn job_for_generation(&self, generation: u64) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.generation == generation)
    }

    /// Whether a push is being held back until the cover arrives.
    fn is_holding_push(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.deadline.is_some() && !job.fallback_published)
    }

    fn is_settled(&self, generation: u64) -> bool {
        self.settled == Some(generation)
    }

    fn remember_settled(&mut self, generation: u64) {
        self.settled = Some(generation);
    }

    /// Drop the job and its in-flight lookup. Used when the track changes or
    /// a config reload makes the queued work obsolete.
    fn clear(&mut self) {
        self.job = None;
        self.settled = None;
    }
}

/// What the no-cover branch of a push should do, given the publication mode
/// and the lookup state for the current track generation.
#[derive(Debug, PartialEq, Eq)]
enum NoCoverPush {
    /// Publish now without cover art; the player icon shows.
    Push,
    /// Hold the push until the lookup resolves or the deadline passes.
    Wait,
    /// Clear the activity and hold the push until then.
    ClearAndWait,
}

/// Match an artwork result against the current generation, storing its url
/// when it carries one. The store happens before the paused/stopped early
/// return so a cover that resolves while the player is paused still counts
/// for the resume push instead of starting a second lookup.
fn match_resolution(
    stored: &mut Option<(u64, String)>,
    resolution: &Option<(u64, Option<String>)>,
    generation: u64,
) -> ResolutionMatch {
    match resolution {
        Some((job_generation, url)) if *job_generation == generation => {
            if let Some(url) = url {
                *stored = Some((generation, url.clone()));
            }
            ResolutionMatch::Current
        }
        Some(_) => ResolutionMatch::Stale,
        None => ResolutionMatch::Current,
    }
}

/// Whether the art source moved on since the lookup started. Plasma
/// updates `mpris:artUrl` a few seconds after the title, so a lookup
/// started at rollover can read the previous track's image. A late art
/// URL restarts a lookup that started without one, while a player that
/// re-sends the same art keeps the existing lookup.
fn art_source_changed(remembered: &Option<Option<ArtSource>>, current: &Option<ArtSource>) -> bool {
    match remembered {
        Some(lookup_source) => lookup_source.as_ref() != current.as_ref(),
        // No lookup has run for this generation yet.
        None => false,
    }
}

/// Whether an artwork result still describes the track being pushed.
#[derive(Debug, PartialEq, Eq)]
enum ResolutionMatch {
    /// The result belongs to the current track generation.
    Current,
    /// The result belongs to a track the player has already left.
    Stale,
}

/// A track change invalidates an artwork result: it describes the track the
/// player skipped while the lookup ran. Dropping it makes the new track's
/// push follow the configured artwork mode instead of publishing at once.
fn resolution_after_track_change(
    resolution: Option<(u64, Option<String>)>,
    track_changed: bool,
) -> Option<(u64, Option<String>)> {
    if track_changed {
        None
    } else {
        resolution
    }
}

fn decide_no_cover_push(
    mode: WhileArtworkLoads,
    resolution: bool,
    lookup_settled: bool,
) -> NoCoverPush {
    if resolution || lookup_settled || mode == WhileArtworkLoads::Icon {
        NoCoverPush::Push
    } else if mode == WhileArtworkLoads::Previous {
        NoCoverPush::Wait
    } else {
        NoCoverPush::ClearAndWait
    }
}

#[derive(Debug, Clone)]
pub struct PublishedActivity {
    pub player_id: String,
    pub player_name: String,
    pub activity_type: String,
    pub details: String,
    pub state: String,
    pub large_text: String,
    pub small_text: String,
    pub cover_url: Option<String>,
    pub position_base_ms: Option<u64>,
    pub position_at: Option<Instant>,
    pub duration_ms: Option<u64>,
    pub playback_state: String,
    pub discord_status: Option<DiscordActivityStatus>,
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
    discord_client: Option<Arc<Mutex<DiscordClient>>>,
    /// The Discord application id the current `discord_client` was opened with.
    /// Each cycle re-resolves the effective app id (player + web_player overlay).
    /// A mismatch triggers IPC client recycling so the new app's icon/name
    /// takes effect.
    last_effective_app_id: Mutex<Option<String>>,
    needs_initial_connection: AtomicBool,
    needs_reconnection: AtomicBool,
    error_logged: AtomicBool,
    metadata_unreadable: AtomicBool,
    last_reconnect_attempt: Mutex<Instant>,
    update_generation: u64,
    artwork_ready: Arc<Notify>,
    discord_status_changed: Arc<Notify>,
    /// In-flight artwork lookup state for this player.
    artwork: ArtworkTracker,
    /// Art source the current lookup used. `None` until a lookup starts for
    /// the generation; the inner option is the source itself, which is
    /// `None` when the lookup ignores the MPRIS art URL.
    artwork_art_source: Option<Option<ArtSource>>,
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
    last_published: Option<PublishedActivity>,
    /// The activity last written to the current Discord connection.
    last_sent: Option<serde_json::Value>,
    last_drift_resend: Option<SystemTime>,
    /// A reload may have changed what is shown, and the card has not caught up.
    refresh_pending: bool,
    last_render_context: Option<crate::template::RenderContext>,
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
        discord_status_changed: Arc<Notify>,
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
            metadata_unreadable: AtomicBool::new(false),
            last_reconnect_attempt: Mutex::new(Instant::now()),
            update_generation: 0,
            artwork_ready,
            discord_status_changed,
            artwork: ArtworkTracker::new(),
            artwork_art_source: None,
            health,
            last_resolved_cover_art: None,
            last_pushed_track_id: parking_lot::Mutex::new(None),
            last_pushed_track_url: parking_lot::Mutex::new(None),
            last_rendered_snapshot: None,
            last_rendered_volume: None,
            last_activity_texts: None,
            last_observed_track: None,
            discord_activity_is_set: Arc::new(AtomicBool::new(false)),
            last_published: None,
            last_sent: None,
            last_drift_resend: None,
            refresh_pending: false,
            last_render_context: None,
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

    pub fn published_activity(&self) -> Option<PublishedActivity> {
        let mut activity = self.last_published.clone()?;
        activity.discord_status = self.discord_activity_status();
        Some(activity)
    }

    pub(crate) fn not_shown_reason(&self) -> Option<&'static str> {
        if self.discord_client.is_none() || self.last_published.is_some() {
            return None;
        }
        pick_not_shown_reason(
            self.needs_initial_connection.load(Ordering::Relaxed)
                || self.needs_reconnection.load(Ordering::Relaxed),
            self.metadata_unreadable.load(Ordering::Relaxed),
            self.artwork.is_holding_push(),
            matches!(*self.health.lock(), health::PlayerHealth::Stalled { .. }),
        )
    }

    fn read_metadata(&self) -> Result<MprisMetadata, ClientError> {
        let metadata = self.player.get_metadata();
        self.metadata_unreadable
            .store(metadata.is_err(), Ordering::Relaxed);
        metadata
    }

    pub fn current_render_context(&self) -> Option<crate::template::RenderContext> {
        self.last_render_context.clone()
    }

    pub(crate) fn is_stalled(&self) -> bool {
        crate::player::stall::is_stalled(self.player.unique_name())
    }

    pub(crate) fn clear_snapshot(&self) {
        self.player.clear_snapshot();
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
        let mut client = DiscordClient::new(app_id);
        client.set_status_notify(self.discord_status_changed.clone());
        self.discord_client = Some(Arc::new(Mutex::new(client)));
        self.needs_initial_connection.store(true, Ordering::Relaxed);
        *self.last_effective_app_id.lock() = Some(app_id.to_string());
        Ok(())
    }

    #[cfg(unix)]
    pub fn connected_socket(&self) -> Option<IpcSocket> {
        self.discord_client
            .as_ref()
            .and_then(|client| client.lock().connected_socket().cloned())
    }

    #[cfg(not(unix))]
    pub fn connected_socket(&self) -> Option<IpcSocket> {
        None
    }

    /// Returns Discord's latest response to `SET_ACTIVITY` for this player's
    /// active IPC connection, if connected.
    pub fn discord_activity_status(&self) -> Option<DiscordActivityStatus> {
        self.discord_client
            .as_ref()
            .map(|client| client.lock().activity_status())
    }

    pub fn discord_user(&self) -> Option<DiscordUser> {
        self.discord_client
            .as_ref()
            .and_then(|client| client.lock().user())
    }

    pub fn destroy_discord_client(&mut self) -> Result<(), DiscordError> {
        self.artwork.clear();
        self.artwork_art_source = None;
        self.last_player_state = None;
        self.close_discord_connection()
    }

    /// Close the IPC connection and reset its connection flags. Publication
    /// state is left alone: an in-place app id swap reuses the current activity
    /// and must not look like a fresh track on the next tick.
    fn close_discord_connection(&mut self) -> Result<(), DiscordError> {
        if let Some(client) = self.discord_client.take() {
            self.discord_activity_is_set.store(false, Ordering::Relaxed);
            self.last_published = None;
            self.last_sent = None;
            self.last_drift_resend = None;
            self.needs_reconnection.store(false, Ordering::Relaxed);
            *self.last_effective_app_id.lock() = None;
            if self.needs_initial_connection.load(Ordering::Relaxed) {
                return Ok(());
            }
            debug!(
                "Closing Discord connection for player: {}",
                self.player.identity()
            );
            {
                let mut discord_client = client.lock();
                if let Err(err) = discord_client.clear_activity_tracked() {
                    debug!(
                        "Failed to clear Discord activity before closing connection: {}",
                        err
                    );
                }

                discord_client.close().map_err(|err| {
                    error!("Failed to close Discord connection");
                    debug!("Failed to close Discord connection: {err}");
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
            self.artwork.clear();
            self.artwork_art_source = None;
            self.player_id = new_id;
            self.player = player;
            self.last_player_state = None;
            self.last_drift_resend = None;
            self.cmus.reset();
            *self.last_pushed_track_id.lock() = None;
            *self.last_pushed_track_url.lock() = None;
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
        // Same connection, but this object carries what this pass already read.
        self.player = player;

        let Some(_discord_client) = &self.discord_client else {
            return Ok(());
        };

        self.ensure_connection()?;

        let playback_status = self.player.get_playback_status().map_err(|err| {
            error!("Failed to get playback status: {}", err.safe_reason());
            debug!("Failed to get playback status: {err}");
            DiscordError::ActivityError(format!("Failed to get playback status: {}", err))
        })?;
        let metadata = match self.read_metadata() {
            Ok(m) => m,
            Err(e) => {
                warn!("Failed to get metadata for player: {}", e.safe_reason());
                debug!("Failed to get metadata for player: {e}");
                return Ok(());
            }
        };
        let track = health::TrackFingerprint::from_mpris(&metadata);
        trace!(
            "Raw MPRIS metadata: {}",
            summarize_metadata_for_log(&metadata)
        );
        let read_position = self.player.get_position().ok();
        let position = read_position.unwrap_or_default();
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

        if self.retry_delivery(&track).await? || self.refresh_shown(&track).await? {
            self.health.lock().observe_progress(&input);
            return Ok(());
        }

        // --- Early-exit: skip Discord pushes if nothing changed since last
        //     tick, but still let health observe normal position progress so
        //     browser sources don't look "silent" after long playback.
        let start_time = Instant::now();
        let new_state = PlaybackState::from_read(
            &self.player,
            Some(playback_status),
            Some(&metadata),
            read_position,
        );
        let dbus_delay = start_time.elapsed();
        let effective_interval = if self.config.event_driven() {
            self.config.fallback_poll_interval()
        } else {
            self.config.interval()
        };
        let wall_now = SystemTime::now();
        let sent_start_s = self
            .config
            .time_config()
            .show
            .then(|| sent_activity_start(self.last_sent.as_ref()))
            .flatten();
        let mut drift_resend = false;
        let significant_change = self
            .last_player_state
            .as_ref()
            .map(|previous_state| {
                let changed = self.last_observed_track.as_ref().is_some_and(|last| {
                    title_changed(last.title.as_deref(), track.title.as_deref())
                        || artists_changed(&last.artists, &track.artists)
                }) || new_state.has_significant_changes(previous_state)
                    || new_state.has_position_jump(
                        previous_state,
                        Duration::from_millis(effective_interval),
                        dbus_delay,
                    );
                if changed {
                    return true;
                }
                let drifted = progress_bar_drifted(
                    playback_status,
                    sent_start_s,
                    previous_state.position,
                    read_position,
                    wall_now,
                    self.last_drift_resend,
                );
                drift_resend = drifted;
                drifted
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
                if drift_resend {
                    self.last_drift_resend = Some(wall_now);
                }
                // Update previous URL reference for next tick's track-change check.
                if let Some(ref url) = track.url {
                    *self.last_pushed_track_url.lock() = Some(url.clone());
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

    /// The first moment after `after` when a held back or unanswered activity
    /// can be sent.
    pub(crate) fn next_wake(&self, after: Instant) -> Option<Instant> {
        let client = self.discord_client.as_ref()?.lock();
        let refresh = self
            .refresh_pending
            .then(|| client.send_room_at())
            .flatten();
        let retry = client.retry_at().map(|at| {
            if client.connection_lost() {
                at.max(*self.last_reconnect_attempt.lock() + MIN_RECONNECT_INTERVAL)
            } else {
                at
            }
        });
        [refresh, retry]
            .into_iter()
            .flatten()
            .filter(|at| *at > after)
            .min()
    }

    /// Sends the current activity again when Discord did not take it, and
    /// reconnects when Discord closed the connection. Returns whether it did.
    async fn retry_delivery(&mut self, track: &TrackFingerprint) -> Result<bool, DiscordError> {
        let Some(client) = self.discord_client.clone() else {
            return Ok(false);
        };
        let shown = self.discord_activity_is_set.load(Ordering::Relaxed);
        let (due, lost) = {
            let client = client.lock();
            (client.retry_due(), client.connection_lost())
        };
        if !due || (lost && self.last_reconnect_attempt.lock().elapsed() < MIN_RECONNECT_INTERVAL) {
            return Ok(false);
        }
        client.lock().start_retry();
        if lost {
            *self.last_reconnect_attempt.lock() = Instant::now();
            debug!(
                "Discord closed the connection for {}, reconnecting",
                self.player.identity()
            );
            if let Err(err) = client.lock().reconnect() {
                self.last_published = None;
                self.needs_reconnection.store(true, Ordering::Relaxed);
                return Err(DiscordError::ReconnectionError(err.to_string()));
            }
        }
        if !shown {
            return Ok(lost);
        }
        debug!(
            "Sending the activity for {} to Discord again",
            self.player.identity()
        );
        self.last_sent = None;
        self.update_again(track).await.map(|_| true)
    }

    /// Rebuilds the shown activity after a reload, once the rate limit allows,
    /// so the settings saved last are the ones that arrive. Returns whether it
    /// did.
    async fn refresh_shown(&mut self, track: &TrackFingerprint) -> Result<bool, DiscordError> {
        if !self.refresh_pending
            || !self
                .discord_client
                .as_ref()
                .is_some_and(|client| client.lock().may_send())
        {
            return Ok(false);
        }
        self.update_again(track).await.map(|_| true)
    }

    /// Builds the activity for an unchanged track and sends it.
    async fn update_again(&mut self, track: &TrackFingerprint) -> Result<(), DiscordError> {
        let art_decision = self.health.lock().art_decision(track);
        let result = self.update_activity(art_decision, None, None).await;
        if matches!(result, Err(DiscordError::ActivityError(_))) {
            self.last_player_state = None;
            self.needs_reconnection.store(true, Ordering::Relaxed);
        }
        result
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
        let result = self
            .update_activity(health::ArtDecision::default(), None, None)
            .await;
        if matches!(result, Err(DiscordError::ActivityError(_))) {
            self.needs_reconnection.store(true, Ordering::Relaxed);
        }
        result
    }

    fn ensure_connection(&mut self) -> Result<(), DiscordError> {
        let Some(discord_client) = &self.discord_client else {
            return Ok(());
        };

        if self.needs_initial_connection.load(Ordering::Relaxed) {
            debug!("Establishing initial Discord connection");
            discord_client.lock().connect().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to establish Discord connection");
                    debug!("Failed to establish Discord connection: {err}");
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                *self.last_reconnect_attempt.lock() = Instant::now();
                DiscordError::ConnectionError(err.to_string())
            })?;
            debug!("Discord connection established successfully");
            self.last_sent = None;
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
                // Discord no longer has the activity, so it must not look published.
                self.last_published = None;
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to reconnect to Discord");
                    debug!("Failed to reconnect to Discord: {err}");
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                DiscordError::ReconnectionError(err.to_string())
            })?;
            debug!("Discord reconnection successful");
            self.last_sent = None;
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
        player.take_snapshot();
        let current_status = match player.get_playback_status() {
            Ok(status) => status,
            Err(err) => {
                warn!(
                    "{}: failed to re-check playback status; discarding stale-safe update: {}",
                    checkpoint,
                    err.safe_reason()
                );
                debug!("{checkpoint}: failed to re-check playback status: {err}");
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
                    checkpoint,
                    err.safe_reason()
                );
                debug!("{checkpoint}: failed to re-check metadata: {err}");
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
            discord_client
                .lock()
                .clear_activity_tracked()
                .map_err(|err| {
                    if !self.error_logged.load(Ordering::Relaxed) {
                        error!("Failed to clear Discord activity");
                        debug!("Failed to clear Discord activity: {err}");
                        self.error_logged.store(true, Ordering::Relaxed);
                    }
                    DiscordError::ActivityError(err.to_string())
                })?;
            self.discord_activity_is_set.store(false, Ordering::Relaxed);
            self.last_published = None;
            self.last_sent = None;
        }
        Ok(())
    }

    async fn update_activity(
        &mut self,
        art_decision: health::ArtDecision,
        playback_status: Option<PlaybackStatus>,
        mut resolution: Option<(u64, Option<String>)>,
    ) -> Result<(), DiscordError> {
        if self.discord_client.is_none() {
            return Ok(());
        }

        // An artwork result belongs to the track generation that started the
        // lookup. Its url is stored before the paused/stopped early return so
        // a cover that resolves while paused or stopped still counts for the
        // resume push instead of starting a second lookup. Playback state,
        // position, length and artwork URL changes keep that generation, so
        // they neither cancel nor restart a lookup.
        if match_resolution(
            &mut self.last_resolved_cover_art,
            &resolution,
            self.update_generation,
        ) == ResolutionMatch::Stale
        {
            trace!("discarding artwork result from an older track generation");
            return Ok(());
        }

        let playback_status = match playback_status {
            Some(s) => s,
            None => self.player.get_playback_status().map_err(|err| {
                error!("Failed to get playback status: {}", err.safe_reason());
                debug!("Failed to get playback status: {err}");
                DiscordError::ActivityError(format!("Failed to get playback status: {}", err))
            })?,
        };

        if playback_status == PlaybackStatus::Stopped || playback_status == PlaybackStatus::Paused {
            self.refresh_pending = false;
            self.last_sent = None;
            if resolution.is_some() {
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
        let metadata = match self.read_metadata() {
            Ok(metadata) => metadata,
            Err(e) => {
                warn!("Failed to get metadata for player: {}", e.safe_reason());
                debug!("Failed to get metadata for player: {e}");
                return Ok(());
            }
        };
        let update_snapshot = UpdateSnapshot::from_mpris(playback_status, &metadata);
        let metadata_changed = self.last_observed_track.as_ref().is_some_and(|previous| {
            title_changed(
                previous.title.as_deref(),
                update_snapshot.track.title.as_deref(),
            ) || artists_changed(&previous.artists, &update_snapshot.track.artists)
        });
        self.last_observed_track = Some(inherit_blank_identity(
            self.last_observed_track.as_ref(),
            update_snapshot.track.clone(),
        ));
        debug!(
            "Raw MPRIS metadata from player: {}",
            summarize_metadata_for_log(&metadata)
        );

        // Detect a track change relative to the last push and bump the
        // generation counter so a lookup spawned for the previous track stops
        // publishing. Only new-track identity counts: playback state, position,
        // length and artwork URL changes reuse the running lookup.
        let track_changed = {
            let track_id = metadata.track_id().map(|id| id.to_string());
            let track_url = metadata.url().map(|url| url.to_string());
            let mut last_id = self.last_pushed_track_id.lock();
            let mut last_url = self.last_pushed_track_url.lock();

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

            // Art URL changes deliberately do not count: the running lookup
            // keeps going and publishes for the same track generation.
            let changed = metadata_changed || id_changed || url_changed;
            if changed {
                debug!(
                    "track change detected: id={} url={} gen={}",
                    id_changed, url_changed, self.update_generation,
                );
                // Only update stored values when meaningful.
                // Prevents absent/present cycling from overwriting good state.
                if let Some(ref id) = track_id {
                    *last_id = Some(id.clone());
                }
                if let Some(ref url) = track_url {
                    *last_url = Some(url.clone());
                }
            }
            changed
        };
        if track_changed {
            self.artwork.clear();
            self.artwork_art_source = None;
            self.update_generation += 1;
        }
        resolution = resolution_after_track_change(resolution, track_changed);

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
        .map_err(|err| DiscordError::TaskJoin(err.to_string()))?;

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

        let player_id = crate::players::source_id_for_live(
            &self.config.snapshot(),
            self.player.identity(),
            &player_bus_name,
            track_url_ref,
            media_metadata.title.as_deref(),
        );

        let snapshot_matches = self
            .last_rendered_snapshot
            .as_ref()
            .is_some_and(|cached| *cached == update_snapshot)
            && self
                .last_render_context
                .as_ref()
                .is_some_and(|ctx| ctx.player_id == player_id);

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
                    &player_id,
                    playback_status,
                    &media_metadata,
                    &player_config,
                    &update_snapshot,
                    volume,
                )?
            }
        } else {
            self.render_and_cache_texts(
                &player_id,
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
            self.close_discord_connection()?;
            self.initialize_discord_client_with_app_id(&new_app_id)?;
            self.ensure_connection()?;
        }

        let Some(discord_client) = self.discord_client.clone() else {
            trace!("No Discord client available, skipping activity push");
            return Ok(());
        };

        if player_config.blocks_streaming(track_url_ref) {
            self.refresh_pending = false;
            self.last_sent = None;
            self.artwork.job = None;
            discord_client.lock().clear_pending();
            info!(
                "Skipping Discord activity - streaming source blocked for player {}",
                self.player.identity()
            );
            discord_client.lock().clear_activity().map_err(|err| {
                if !self.error_logged.load(Ordering::Relaxed) {
                    error!("Failed to clear Discord activity");
                    debug!("Failed to clear Discord activity: {err}");
                    self.error_logged.store(true, Ordering::Relaxed);
                }
                DiscordError::ActivityError(err.to_string())
            })?;
            self.discord_activity_is_set.store(false, Ordering::Relaxed);
            self.last_published = None;
            return Ok(());
        }
        let time_config = self.config.time_config();
        let show_time = time_config.show;
        let as_elapsed = time_config.as_elapsed;

        let mut published_pos_ms = None;
        let mut published_dur_ms = None;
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
            published_pos_ms = Some(position.as_millis() as u64);
            published_dur_ms = (!length.is_zero()).then_some(length.as_millis() as u64);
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
        .map_err(|err| DiscordError::TaskJoin(err.to_string()))?;
        // A lookup reads the art source captured when it started. Restart it
        // when the source moved on, whether the job is still pending or
        // already finished, so a late artUrl update replaces the previous
        // track's image instead of publishing it for this track.
        if art_source_changed(&self.artwork_art_source, &art_source) {
            self.artwork.clear();
            self.artwork_art_source = None;
            self.last_resolved_cover_art = None;
        }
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
            self.artwork.job = None;
        } else {
            let config = self.config.cover_config();
            let generation = self.update_generation;
            let has_pending_job = self.artwork.job_for_generation(generation);
            let lookup_settled = self.artwork.is_settled(generation);
            if !has_pending_job && !lookup_settled {
                let manager = self.cover_manager.clone();
                let source = Arc::clone(&metadata_source);
                self.artwork_art_source = Some(art_source.clone());
                let waits = matches!(
                    config.while_artwork_loads,
                    WhileArtworkLoads::Previous | WhileArtworkLoads::Hidden
                );
                let timeout = waits.then(|| Duration::from_millis(config.artwork_timeout_ms));
                self.artwork.job = Some(PendingArtwork::start(
                    generation,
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
                                warn!("Artwork lookup failed: {}", err.safe_reason());
                                debug!("Artwork lookup failed: {err}");
                                None
                            }
                        }
                    },
                ));
            }
            match decide_no_cover_push(
                config.while_artwork_loads,
                resolution.is_some(),
                lookup_settled,
            ) {
                NoCoverPush::Push => {}
                NoCoverPush::Wait => return Ok(()),
                NoCoverPush::ClearAndWait => {
                    self.clear_discord_activity_with_reason(&format!(
                        "Clearing Discord activity - waiting for artwork for {}",
                        self.player.identity()
                    ))?;
                    return Ok(());
                }
            }
        }

        let player_identity = self.player.identity().to_string();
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
        let published = PublishedActivity {
            player_id,
            player_name: configured_activity_name(&player_config)
                .unwrap_or(self.player.identity())
                .to_string(),
            activity_type: format!("{activity_type:?}").to_lowercase(),
            details: activity_texts.details.clone(),
            state: activity_texts.state.clone(),
            large_text: activity_texts.large_text.clone(),
            small_text: activity_texts.small_text.clone(),
            cover_url: cover_for_push.clone(),
            position_base_ms: published_pos_ms,
            position_at: published_pos_ms.map(|_| Instant::now()),
            duration_ms: published_dur_ms,
            playback_state: format!("{playback_status:?}").to_lowercase(),
            discord_status: None,
        };
        // Taken, so that a send that fails leaves nothing to compare with.
        let last_sent = self.last_sent.take();
        let unless_same_as = last_sent.clone();
        let sent = tokio::task::spawn_blocking(move || {
            if cover_for_push.is_none() || player_config.show_icon {
                warn_if_invalid_icon(&player_config.icon, &player_identity);
            }
            let normalized_texts = normalize_activity_texts(&activity_texts);
            let activity = Self::build_activity(&ActivityFraming {
                texts: &normalized_texts,
                timing: show_time.then_some(start_s).flatten().map(|s| (s, end_s)),
                cover_art_url: cover_for_push.as_deref(),
                player_config: &player_config,
                activity_type,
                status_display_type,
            });
            let value = serde_json::to_value(&activity).unwrap_or_default();
            if unless_same_as.is_some_and(|sent| looks_the_same(&sent, &value)) {
                return Ok(None);
            }
            discord_client
                .lock()
                .set_activity_tracked(activity)
                .map(|()| Some(value))
                .map_err(|err| DiscordError::ActivityError(err.to_string()))
        })
        .await
        .map_err(|err| DiscordError::TaskJoin(err.to_string()))?
        .map_err(|err| {
            if !self.error_logged.load(Ordering::Relaxed) {
                error!("Failed to set Discord activity: {}", err.safe_reason());
                debug!("Failed to set Discord activity: {err}");
                self.error_logged.store(true, Ordering::Relaxed);
            }
            err
        })?;
        self.refresh_pending = false;
        self.discord_activity_is_set.store(true, Ordering::Relaxed);
        self.last_published = Some(published);
        let Some(sent) = sent else {
            self.last_sent = last_sent;
            debug!("Nothing visible changed for {}", self.player.identity());
            return Ok(());
        };
        self.last_sent = Some(sent);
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
        if self.is_stalled() {
            return Ok(());
        }
        let Some(job) = self.artwork.job.as_mut() else {
            return Ok(());
        };
        let mut keep_job = false;
        let url = match job.receiver.try_recv() {
            Ok(url) => url,
            Err(oneshot::error::TryRecvError::Closed) => None,
            Err(oneshot::error::TryRecvError::Empty) => {
                let deadline_passed = job
                    .deadline
                    .is_some_and(|deadline| tokio::time::Instant::now() >= deadline);
                if !deadline_passed || job.fallback_published {
                    return Ok(());
                }
                // The deadline passed while the lookup is still running:
                // publish the fallback and keep the lookup going; its cover
                // still publishes if it finishes for the same track.
                keep_job = true;
                None
            }
        };
        let generation = job.generation;
        let decision = job.decision;
        if keep_job {
            job.fallback_published = true;
        } else {
            self.artwork.job = None;
        }
        if generation != self.update_generation {
            self.artwork.job = None;
            return Ok(());
        }
        if url.is_none() {
            // Remember the failed or timed-out lookup so a seek or resume for
            // this track publishes at once instead of waiting out the timeout.
            self.artwork.remember_settled(generation);
            if self.config.cover_config().while_artwork_loads == WhileArtworkLoads::Icon {
                // The default mode never waited, so the icon is showing.
                return Ok(());
            }
        }
        // Re-sample status, position, templates and the effective application.
        // An event may still be queued when the provider finishes.
        let result = self
            .update_activity(decision, None, Some((generation, url)))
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
        player_id: &str,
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
            player_id,
            &self.player,
            playback_status,
            metadata.clone(),
            player_config.name.as_deref(),
        )?;
        self.last_render_context = Some(crate::template::RenderContext::new(
            player_id.to_string(),
            &self.player,
            playback_status,
            metadata.clone(),
            player_config.name.as_deref(),
        ));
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
        cover_changed: bool,
    ) {
        trace!(
            "Updating presence managers for player: {}",
            self.player.identity()
        );
        self.template_manager = template_manager;
        self.cover_manager = cover_manager;
        self.config = config;
        trace!("Presence managers updated successfully");

        self.last_rendered_snapshot = None;
        self.last_activity_texts = None;
        self.cmus.reset();
        if cover_changed {
            self.artwork.clear();
            self.artwork_art_source = None;
            self.last_resolved_cover_art = None;
        }
        // A shown activity is rebuilt in place. Anything else is looked at
        // afresh, because the reload may have made it showable.
        if self.discord_activity_is_set.load(Ordering::Relaxed) {
            self.refresh_pending = true;
        } else {
            self.last_player_state = None;
        }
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
                warn!("listener error for {}", self.player.identity());
                debug!("listener error for {}: {msg}", self.player.identity());
                return Ok(EventOutcome::Continue);
            }
            PlayerEventKind::Refresh => {}
        }

        let Some(_discord_client) = &self.discord_client else {
            return Ok(EventOutcome::Continue);
        };

        self.ensure_connection()?;
        self.player.take_snapshot();

        let metadata = match self.read_metadata() {
            Ok(metadata) => metadata,
            Err(err) => {
                warn!(
                    "Failed to get metadata in handle_event: {}",
                    err.safe_reason()
                );
                debug!("Failed to get metadata in handle_event: {err}");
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
        self.last_observed_track = Some(inherit_blank_identity(
            self.last_observed_track.as_ref(),
            current_track.clone(),
        ));

        if is_track_change {
            self.last_player_state = None;
            self.artwork.clear();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reload_sends_only_what_looks_different() {
        let activity = |details: &str, start: u64| serde_json::json!({"details": details, "timestamps": {"start": start, "end": start + 100}});
        let shown = activity("Song", 1000);
        assert!(looks_the_same(&shown, &activity("Song", 1002)));
        assert!(!looks_the_same(&shown, &activity("Song", 1030)));
        assert!(!looks_the_same(&shown, &activity("Song by A", 1000)));
        assert!(!looks_the_same(
            &shown,
            &serde_json::json!({"details": "Song"})
        ));
    }

    fn wall_time(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn progress_drift_resends_after_freeze_when_position_advances() {
        let sent_start = 990;
        let sent_json = serde_json::json!({ "timestamps": { "start": sent_start } });
        assert_eq!(sent_activity_start(Some(&sent_json)), Some(sent_start));

        for t in 1001..=1060 {
            assert!(!progress_bar_drifted(
                PlaybackStatus::Playing,
                Some(sent_start),
                Some(10),
                Some(Duration::from_secs(10)),
                wall_time(t),
                None,
            ));
        }

        assert!(progress_bar_drifted(
            PlaybackStatus::Playing,
            Some(sent_start),
            Some(10),
            Some(Duration::from_secs(11)),
            wall_time(1061),
            None,
        ));
    }

    #[test]
    fn progress_drift_stays_quiet_during_normal_1x_playback() {
        let sent_start = 1000;
        for sec in 1..=120u64 {
            assert!(!progress_bar_drifted(
                PlaybackStatus::Playing,
                Some(sent_start),
                Some((sec - 1) as u32),
                Some(Duration::from_secs(sec)),
                wall_time(1000 + sec),
                None,
            ));
        }
    }

    #[test]
    fn progress_drift_ignores_fixed_or_zero_position() {
        for pos in [0u32, 42] {
            for t in [1010u64, 1060, 1600] {
                assert!(!progress_bar_drifted(
                    PlaybackStatus::Playing,
                    Some(1000),
                    Some(pos),
                    Some(Duration::from_secs(u64::from(pos))),
                    wall_time(t),
                    None,
                ));
            }
        }
    }

    #[test]
    fn progress_drift_uses_five_second_threshold_in_both_directions() {
        for (now_s, pos_s, expected) in [
            (1014, 10, false),
            (1015, 10, true),
            (1006, 10, false),
            (1005, 10, true),
        ] {
            assert_eq!(
                progress_bar_drifted(
                    PlaybackStatus::Playing,
                    Some(1000),
                    Some(9),
                    Some(Duration::from_secs(pos_s)),
                    wall_time(now_s),
                    None,
                ),
                expected,
                "now_s={now_s} pos_s={pos_s}"
            );
        }
    }

    #[test]
    fn progress_drift_rate_limits_double_speed_playback() {
        let mut sent_start = 1000i64;
        let mut last_drift_resend = None;
        let mut resends = Vec::new();
        for t in 1..=60u64 {
            let now = wall_time(1000 + t);
            let prev_pos = ((t - 1) * 2) as u32;
            let cur_pos = Duration::from_secs(t * 2);
            if progress_bar_drifted(
                PlaybackStatus::Playing,
                Some(sent_start),
                Some(prev_pos),
                Some(cur_pos),
                now,
                last_drift_resend,
            ) {
                resends.push(t);
                sent_start = (1000 + t - t * 2) as i64;
                last_drift_resend = Some(now);
            }
        }
        assert!(!resends.is_empty());
        for pair in resends.windows(2) {
            assert!(pair[1] - pair[0] >= 15, "resends={resends:?}");
        }
    }

    #[test]
    fn progress_drift_requires_playing_time_display_and_known_positions() {
        let no_timestamps = serde_json::json!({ "details": "Song" });
        assert_eq!(sent_activity_start(Some(&no_timestamps)), None);
        assert_eq!(sent_activity_start(None), None);

        assert!(!progress_bar_drifted(
            PlaybackStatus::Paused,
            Some(1000),
            Some(10),
            Some(Duration::from_secs(11)),
            wall_time(1071),
            None,
        ));
        assert!(!progress_bar_drifted(
            PlaybackStatus::Stopped,
            Some(1000),
            Some(10),
            Some(Duration::from_secs(11)),
            wall_time(1071),
            None,
        ));
        assert!(!progress_bar_drifted(
            PlaybackStatus::Playing,
            None,
            Some(10),
            Some(Duration::from_secs(11)),
            wall_time(1071),
            None,
        ));
        assert!(!progress_bar_drifted(
            PlaybackStatus::Playing,
            Some(1000),
            Some(10),
            None,
            wall_time(1071),
            None,
        ));
        assert!(!progress_bar_drifted(
            PlaybackStatus::Playing,
            Some(1000),
            None,
            Some(Duration::from_secs(11)),
            wall_time(1071),
            None,
        ));
    }

    #[test]
    fn names_the_cause_that_blocks_the_others_first() {
        let pick = pick_not_shown_reason;
        assert_eq!(pick(false, false, false, false), None);
        assert_eq!(pick(true, true, true, true), Some("discord_connection"));
        assert_eq!(pick(false, true, true, true), Some("unreadable_player"));
        assert_eq!(pick(false, false, true, true), Some("waiting_for_cover"));
        assert_eq!(pick(false, false, false, true), Some("stalled"));
    }

    #[tokio::test]
    async fn only_a_lookup_with_a_deadline_holds_the_push() {
        let mut tracker = ArtworkTracker::new();
        assert!(!tracker.is_holding_push());
        for (timeout, holds) in [(None, false), (Some(Duration::from_secs(60)), true)] {
            tracker.job = Some(PendingArtwork::start(
                1,
                health::ArtDecision::default(),
                Arc::new(Notify::new()),
                timeout,
                |_| std::future::pending(),
            ));
            assert_eq!(tracker.is_holding_push(), holds);
        }
        tracker.job.as_mut().unwrap().fallback_published = true;
        assert!(!tracker.is_holding_push());
    }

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
        let mut job = PendingArtwork::start(
            0,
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
    async fn artwork_deadline_wakes_owner_and_late_result_still_arrives() {
        let ready = Arc::new(Notify::new());
        let mut token = None;
        let (send_lookup, lookup) = oneshot::channel::<Option<String>>();
        let mut job = PendingArtwork::start(
            0,
            health::ArtDecision::default(),
            ready.clone(),
            Some(Duration::from_millis(1)),
            |cancel| {
                token = Some(cancel);
                async move { lookup.await.ok().flatten() }
            },
        );
        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        // The deadline does not cancel the provider; the result is still
        // delivered afterwards for the same track.
        assert!(!token.unwrap().is_cancelled());
        assert!(matches!(
            job.receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        send_lookup
            .send(Some("https://example.test/late.jpg".to_string()))
            .unwrap();
        ready.notified().await;
        assert_eq!(
            job.receiver.try_recv().unwrap().as_deref(),
            Some("https://example.test/late.jpg")
        );
    }

    #[tokio::test]
    async fn replacing_pending_track_cancels_work_and_discards_late_result() {
        let (send_url, receive_url) = oneshot::channel();
        let mut token = None;
        let job = PendingArtwork::start(
            0,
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

    #[test]
    fn no_cover_push_decision_covers_each_mode() {
        use WhileArtworkLoads::{Hidden, Icon, Previous};
        // Fresh cache miss.
        assert_eq!(decide_no_cover_push(Icon, false, false), NoCoverPush::Push);
        assert_eq!(
            decide_no_cover_push(Previous, false, false),
            NoCoverPush::Wait
        );
        assert_eq!(
            decide_no_cover_push(Hidden, false, false),
            NoCoverPush::ClearAndWait
        );
        // A settled lookup (failed or timed out) publishes at once in every
        // mode so a seek or resume does not wait out another timeout.
        assert_eq!(decide_no_cover_push(Icon, false, true), NoCoverPush::Push);
        assert_eq!(
            decide_no_cover_push(Previous, false, true),
            NoCoverPush::Push
        );
        assert_eq!(decide_no_cover_push(Hidden, false, true), NoCoverPush::Push);
        // An artwork resolution publish always goes out.
        assert_eq!(decide_no_cover_push(Icon, true, false), NoCoverPush::Push);
        assert_eq!(
            decide_no_cover_push(Previous, true, true),
            NoCoverPush::Push
        );
        assert_eq!(decide_no_cover_push(Hidden, true, true), NoCoverPush::Push);
    }

    #[tokio::test]
    async fn config_reload_clears_the_pending_job() {
        let mut tracker = ArtworkTracker::new();
        let mut token = None;
        tracker.job = Some(PendingArtwork::start(
            7,
            health::ArtDecision::default(),
            Arc::new(Notify::new()),
            None,
            |cancel| {
                token = Some(cancel);
                std::future::pending()
            },
        ));
        assert!(tracker.job_for_generation(7));
        tracker.clear();
        assert!(tracker.job.is_none());
        assert!(tracker.settled.is_none());
        assert!(!tracker.job_for_generation(7));
        // The dropped job stops its lookup without publishing anything.
        assert!(token.unwrap().is_cancelled());
    }

    #[test]
    fn tracker_remembers_settled_generations_until_cleared() {
        let mut tracker = ArtworkTracker::new();
        assert!(!tracker.is_settled(3));
        tracker.remember_settled(3);
        assert!(tracker.is_settled(3));
        assert!(!tracker.is_settled(4));
        tracker.clear();
        assert!(!tracker.is_settled(3));
    }

    #[test]
    fn a_cover_that_resolves_while_paused_is_kept_for_the_resume() {
        let mut stored = None;
        assert_eq!(
            match_resolution(&mut stored, &Some((5, Some("u".into()))), 5),
            ResolutionMatch::Current
        );
        assert_eq!(stored.as_ref().map(|(generation, _)| *generation), Some(5));
        assert_eq!(stored.as_ref().map(|(_, url)| url.as_str()), Some("u"));

        // A result for an older generation is dropped, not stored.
        let mut stored = None;
        assert_eq!(
            match_resolution(&mut stored, &Some((4, Some("u".into()))), 5),
            ResolutionMatch::Stale
        );
        assert!(stored.is_none());

        // A failed lookup carries no url and stays current.
        let mut stored = None;
        assert_eq!(
            match_resolution(&mut stored, &Some((5, None)), 5),
            ResolutionMatch::Current
        );
        assert!(stored.is_none());
    }

    #[test]
    fn a_skipped_track_drops_its_artwork_resolution() {
        use WhileArtworkLoads::{Hidden, Previous};
        let resolution = Some((4, Some("https://example.test/old.jpg".to_string())));

        // The poll found a track change after the lookup resolved: the new
        // track follows the mode instead of publishing the old result, and
        // gets a fresh lookup.
        let dropped = resolution_after_track_change(resolution.clone(), true);
        assert!(dropped.is_none());
        assert_eq!(
            decide_no_cover_push(Previous, dropped.is_some(), false),
            NoCoverPush::Wait
        );
        assert_eq!(
            decide_no_cover_push(Hidden, dropped.is_some(), false),
            NoCoverPush::ClearAndWait
        );

        // Without a track change the result still publishes at once.
        let kept = resolution_after_track_change(resolution, false);
        assert!(kept.is_some());
        assert_eq!(
            decide_no_cover_push(Previous, kept.is_some(), false),
            NoCoverPush::Push
        );
    }

    #[test]
    fn tracker_restarts_the_lookup_only_when_the_art_source_changes() {
        let art = |name: &str| {
            Some(ArtSource::File(std::path::PathBuf::from(format!(
                "/art/{name}"
            ))))
        };
        let mut remembered: Option<Option<ArtSource>> = None;

        // No lookup yet: nothing to restart.
        assert!(!art_source_changed(&remembered, &art("cover.jpg")));

        remembered = Some(art("cover.jpg"));
        // A browser re-sending the same art keeps the lookup running.
        assert!(!art_source_changed(&remembered, &art("cover.jpg")));
        // A changed local file or direct art URL restarts it, pending or not.
        assert!(art_source_changed(&remembered, &art("next.jpg")));
        assert!(art_source_changed(&remembered, &None));

        // Late local art invalidates a lookup that started without a source.
        remembered = Some(None);
        assert!(!art_source_changed(&remembered, &None));
        assert!(art_source_changed(&remembered, &art("cover.jpg")));
    }

    #[test]
    fn restarting_the_lookup_for_a_new_art_source_forgets_the_old_result() {
        let art = |name: &str| {
            Some(ArtSource::File(std::path::PathBuf::from(format!(
                "/art/{name}"
            ))))
        };
        let remembered: Option<Option<ArtSource>> = Some(art("cover.jpg"));
        assert!(art_source_changed(&remembered, &art("next.jpg")));

        // Clearing the lookup state (as a track change or config reload
        // does) drops the remembered source and the settled generation, so
        // the failed lookup for the old art no longer suppresses a fresh one.
        let mut tracker = ArtworkTracker::new();
        tracker.remember_settled(4);
        tracker.clear();
        assert!(!tracker.is_settled(4));
        assert!(!art_source_changed(&None, &art("next.jpg")));
    }

    #[tokio::test]
    async fn late_local_art_replaces_an_in_flight_empty_lookup() {
        let current = Some(ArtSource::File(std::path::PathBuf::from("/art/cover.jpg")));
        let remembered: Option<Option<ArtSource>> = Some(None);
        let mut tracker = ArtworkTracker::new();
        let mut old_token = None;
        let (send_old, receive_old) = oneshot::channel::<Option<String>>();
        tracker.job = Some(PendingArtwork::start(
            4,
            health::ArtDecision::default(),
            Arc::new(Notify::new()),
            None,
            |token| {
                old_token = Some(token);
                async move { receive_old.await.ok().flatten() }
            },
        ));

        assert!(art_source_changed(&remembered, &current));
        tracker.clear();
        assert!(old_token.unwrap().is_cancelled());
        tokio::task::yield_now().await;
        assert!(send_old
            .send(Some("https://example.test/stale.jpg".to_string()))
            .is_err());

        let ready = Arc::new(Notify::new());
        let (send_new, receive_new) = oneshot::channel::<Option<String>>();
        tracker.job = Some(PendingArtwork::start(
            4,
            health::ArtDecision::default(),
            ready.clone(),
            None,
            |_| async move { receive_new.await.ok().flatten() },
        ));
        let remembered = Some(current);
        assert!(matches!(remembered, Some(Some(ArtSource::File(_)))));
        send_new
            .send(Some("https://example.test/local-cover.jpg".to_string()))
            .unwrap();
        ready.notified().await;
        assert_eq!(
            tracker
                .job
                .as_mut()
                .unwrap()
                .receiver
                .try_recv()
                .unwrap()
                .as_deref(),
            Some("https://example.test/local-cover.jpg")
        );
    }

    #[tokio::test]
    async fn late_local_art_replaces_a_settled_empty_lookup() {
        let current = Some(ArtSource::File(std::path::PathBuf::from("/art/cover.jpg")));
        let remembered: Option<Option<ArtSource>> = Some(None);
        let mut tracker = ArtworkTracker::new();
        tracker.remember_settled(4);

        assert!(art_source_changed(&remembered, &current));
        tracker.clear();
        assert!(!tracker.is_settled(4));
        assert!(!tracker.job_for_generation(4));

        let ready = Arc::new(Notify::new());
        tracker.job = Some(PendingArtwork::start(
            4,
            health::ArtDecision::default(),
            ready.clone(),
            None,
            move |_| async move {
                assert!(matches!(current, Some(ArtSource::File(_))));
                Some("https://example.test/local-cover.jpg".to_string())
            },
        ));
        ready.notified().await;
        assert_eq!(
            tracker
                .job
                .as_mut()
                .unwrap()
                .receiver
                .try_recv()
                .unwrap()
                .as_deref(),
            Some("https://example.test/local-cover.jpg")
        );
    }

    #[tokio::test]
    async fn resent_local_art_keeps_the_existing_lookup() {
        let current = Some(ArtSource::File(std::path::PathBuf::from("/art/cover.jpg")));
        let remembered = Some(current.clone());
        let mut tracker = ArtworkTracker::new();
        let mut token = None;
        let (_send_url, receive_url) = oneshot::channel::<Option<String>>();
        tracker.job = Some(PendingArtwork::start(
            4,
            health::ArtDecision::default(),
            Arc::new(Notify::new()),
            None,
            |cancel| {
                token = Some(cancel);
                async move { receive_url.await.ok().flatten() }
            },
        ));

        if art_source_changed(&remembered, &current) {
            tracker.clear();
        }
        assert!(tracker.job_for_generation(4));
        assert!(!token.unwrap().is_cancelled());
    }

    #[test]
    fn no_late_art_keeps_a_settled_empty_lookup() {
        let remembered: Option<Option<ArtSource>> = Some(None);
        let mut tracker = ArtworkTracker::new();
        tracker.remember_settled(4);

        if art_source_changed(&remembered, &None) {
            tracker.clear();
        }
        assert!(tracker.is_settled(4));
    }

    #[test]
    fn late_web_art_keeps_the_direct_url_fast_path() {
        let url = "https://example.test/cover.jpg";
        let current = Some(ArtSource::Url(url.to_string()));
        let remembered: Option<Option<ArtSource>> = Some(None);

        assert!(art_source_changed(&remembered, &current));
        let direct_cover = Some(url)
            .filter(|url| CoverManager::is_direct_url_allowed(url))
            .map(str::to_owned);
        assert_eq!(direct_cover.as_deref(), Some(url));

        let remembered = Some(current.clone());
        assert!(!art_source_changed(&remembered, &current));
        assert!(!CoverManager::is_direct_url_allowed(
            "file:///art/cover.jpg"
        ));
    }

    #[test]
    fn blank_titles_and_artists_never_count_as_a_track_change() {
        let known = track("Song", 240);
        assert!(!title_changed(Some("Song"), Some("Song")));
        assert!(title_changed(Some("Song"), Some("Other")));
        assert!(!title_changed(Some("Song"), None));
        assert!(!title_changed(Some("Song"), Some("")));
        assert!(!title_changed(Some("Song"), Some("   ")));
        assert!(title_changed(None, Some("Song")));

        let mut blanked = known.clone();
        blanked.title = Some("".to_string());
        blanked.artists = Vec::new();
        assert!(!track_identity_changed(&known, &blanked));
        let inherited = inherit_blank_identity(Some(&known), blanked);
        assert_eq!(inherited.title.as_deref(), Some("Song"));
        assert_eq!(inherited.artists, known.artists);

        let mut artists_only = known.clone();
        artists_only.artists = vec!["Other".to_string()];
        assert!(track_identity_changed(&known, &artists_only));
        let mut blank_artists = known.clone();
        blank_artists.artists = vec!["  ".to_string()];
        assert!(!track_identity_changed(&known, &blank_artists));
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

    #[test]
    fn normalizes_discord_text_whitespace_single_char_and_limits() {
        assert_eq!(normalize_discord_text(""), "");
        assert_eq!(normalize_discord_text("   "), "");
        assert_eq!(normalize_discord_text("\t\n\r"), "");
        assert_eq!(normalize_discord_text("\u{00A0}\u{3000}"), "");

        // 1 UTF-16 code unit gets padded to 2.
        for single in ["4", "A", "愛", "ก"] {
            let normalized = normalize_discord_text(single);
            assert!(normalized.starts_with(single), "{normalized:?}");
            assert_eq!(normalized.encode_utf16().count(), 2, "{normalized:?}");
        }

        // Single emoji is already 2 UTF-16 code units.
        assert_eq!(normalize_discord_text("🎵"), "🎵");

        // Exact 128 UTF-16 code units are kept intact.
        let exact = "a".repeat(128);
        assert_eq!(normalize_discord_text(&exact), exact);
        let exact_emoji = "🎵".repeat(64);
        assert_eq!(normalize_discord_text(&exact_emoji), exact_emoji);
        let exact_thai = "ก้".repeat(64);
        assert_eq!(normalize_discord_text(&exact_thai), exact_thai);

        // Over 128 ASCII chars truncates to 127 + ellipsis = 128 UTF-16 units.
        let over_ascii = normalize_discord_text(&"x".repeat(129));
        assert_eq!(over_ascii, format!("{}…", "x".repeat(127)));
        assert_eq!(over_ascii.encode_utf16().count(), 128);

        let way_over = normalize_discord_text(&"y".repeat(500));
        assert_eq!(way_over.encode_utf16().count(), 128);
        assert!(way_over.ends_with('…'));

        // Emoji surrogate boundary never splits a code point.
        let over_emoji = normalize_discord_text(&"🎵".repeat(65));
        assert!(over_emoji.ends_with('…'));
        assert!(over_emoji.encode_utf16().count() <= 128);
        assert_eq!(over_emoji, format!("{}…", "🎵".repeat(63)));

        // ZWJ emoji sequence stays intact.
        let zwj_family = "👨\u{200D}👩\u{200D}👧";
        let over_zwj = normalize_discord_text(&format!("{}{}", "a".repeat(125), zwj_family));
        assert_eq!(over_zwj, format!("{}…", "a".repeat(125)));

        // Thai combining mark is not detached from its base consonant.
        let over_thai = normalize_discord_text(&format!("{}ก้x", "a".repeat(126)));
        assert_eq!(over_thai, format!("{}…", "a".repeat(126)));
        let over_thai_repeat = normalize_discord_text(&"ก้".repeat(65));
        assert_eq!(over_thai_repeat, format!("{}…", "ก้".repeat(63)));
    }

    #[test]
    fn validates_discord_icons() {
        assert!(invalid_icon_reason("").is_some());
        assert!(invalid_icon_reason("   ").is_some());
        assert!(invalid_icon_reason("file:///tmp/icon.png").is_some());
        assert!(invalid_icon_reason("/usr/share/icons/app.png").is_some());
        assert!(invalid_icon_reason("data:image/png;base64,AAAA").is_some());
        assert!(invalid_icon_reason("http://localhost:8080/icon.png").is_some());
        assert!(invalid_icon_reason("https://example.com/icon.svg").is_some());
        assert!(invalid_icon_reason("ftp://example.com/icon.png").is_some());
        assert!(invalid_icon_reason("relative/path.png").is_some());
        assert!(
            invalid_icon_reason(&format!("https://example.com/{}.png", "a".repeat(300))).is_some()
        );

        // Valid URLs (including Wikimedia PNG thumbnails of SVGs and extensionless URLs)
        // and Discord developer portal asset keys pass.
        assert_eq!(
            invalid_icon_reason(
                "https://upload.wikimedia.org/wikipedia/commons/thumb/e/e6/VLC_Icon.svg/1200px-VLC_Icon.svg.png"
            ),
            None
        );
        assert_eq!(
            invalid_icon_reason("https://store-images.s-microsoft.com/image/apps.47778"),
            None
        );
        assert_eq!(invalid_icon_reason("my_app_icon"), None);
    }
}
