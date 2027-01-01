use crate::{
    config::{self, get_config, schema::Config, ConfigManager},
    cover::{self, CoverManager},
    dbus_api, discord,
    error::{self, MprisenceError},
    player::{
        self, compute_presence_migrations,
        events::{self, EventOutcome, PlayerEvent},
        select_richest_player, select_winner_idx, BucketSummary, PlayerIdentifier,
    },
    presence::Presence,
    service, template,
};
use log::{debug, error, info, trace, warn};
use smol_str::SmolStr;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, Notify};

pub async fn run_service() -> Result<(), error::Error> {
    info!("Starting mprisence");
    player::stall::enable();
    config::initialize()?;
    let cfg_manager = config::get_config();
    let dbus = match service::claim_bus_name().await {
        service::Claim::Owner(conn) => {
            service::replace_old_daemons().await;
            Some(dbus_api::start_server(conn, cfg_manager.clone()))
        }
        service::Claim::Taken => {
            warn!("mprisence is already running, so this one stops");
            return Ok(());
        }
        service::Claim::NoBus => None,
    };
    let mut mprisence = Mprisence::new(dbus)?;
    mprisence.run().await?;
    Ok(())
}

pub struct Mprisence {
    /// Keyed by normalised player identity (e.g. `"music_player_daemon"`).
    /// Enforces at most one Discord presence per logical player, regardless of
    /// how many D-Bus bus names expose the same underlying player.
    media_players: HashMap<SmolStr, Presence>,
    /// Last seen deduplication selection for identities that currently expose
    /// multiple bus names.
    dedup_selection: HashMap<SmolStr, DedupSelection>,
    template_manager: Arc<template::TemplateManager>,
    cover_manager: Arc<CoverManager>,
    artwork_ready: Arc<Notify>,
    discord_status_changed: Arc<Notify>,
    config_rx: config::ConfigChangeReceiver,
    config: Arc<ConfigManager>,
    /// Copy of the loaded configuration, replaced on reload rather than
    /// cloned on every pass.
    loaded: Arc<Config>,
    /// Source id of each live player, keyed by what it was derived from.
    source_ids: HashMap<SourceKey, String>,
    dbus: Option<dbus_api::DbusHandle>,
    pass_started: std::time::Instant,
}

/// Identity, bus name, URL and title.
type SourceKey = (String, String, Option<String>, Option<String>);

#[derive(Clone, Debug)]
struct DedupSelection {
    buses_signature: String,
    winner_bus: SmolStr,
}

impl Mprisence {
    pub fn new(dbus: Option<dbus_api::DbusHandle>) -> Result<Self, MprisenceError> {
        info!("Initializing service components");

        let config = get_config();

        trace!("Creating template manager");
        let template_manager = Arc::new(template::TemplateManager::new(&config)?);

        trace!("Creating cover manager");
        let cover_manager = Arc::new(CoverManager::new(&config)?);

        debug!("Service initialization complete");
        Ok(Self {
            media_players: HashMap::new(),
            dedup_selection: HashMap::new(),
            template_manager,
            cover_manager,
            artwork_ready: Arc::new(Notify::new()),
            discord_status_changed: Arc::new(Notify::new()),
            config_rx: config.subscribe(),
            loaded: Arc::new(config.snapshot()),
            source_ids: HashMap::new(),
            config,
            dbus,
            pass_started: std::time::Instant::now(),
        })
    }

    fn sync_dbus_state(&self, discord_connected: bool) {
        if let Some(dbus) = &self.dbus {
            let published: Vec<_> = self
                .media_players
                .values()
                .filter_map(Presence::published_activity)
                .collect();
            let preview_contexts: Vec<_> = self
                .media_players
                .values()
                .filter_map(Presence::current_render_context)
                .collect();
            let mut not_shown: HashMap<String, &'static str> = self
                .media_players
                .values()
                .filter_map(|presence| {
                    let reason = presence.not_shown_reason()?;
                    Some((presence.player_id().player_bus_name.to_string(), reason))
                })
                .collect();
            for stalled in player::stall::stalled_players() {
                if stalled.confirmed {
                    not_shown.insert(
                        player::canonical_player_bus_name(&stalled.bus_name),
                        "unreadable_player",
                    );
                }
            }
            let discord_user = discord_connected
                .then(|| self.media_players.values().find_map(Presence::discord_user))
                .flatten();
            dbus.update_state(
                discord_connected,
                discord_user,
                published,
                preview_contexts,
                not_shown,
            );
        }
    }

    async fn handle_config_change(&mut self) -> Result<(), MprisenceError> {
        info!("Configuration change detected, updating components");
        self.config = get_config();
        let loaded = Arc::new(self.config.snapshot());
        let cover_changed = serde_json::to_value(&loaded.cover).ok()
            != serde_json::to_value(&self.loaded.cover).ok();
        self.loaded = loaded;
        self.source_ids.clear();

        self.template_manager = Arc::new(template::TemplateManager::new(&self.config)?);
        self.cover_manager = Arc::new(CoverManager::new(&self.config)?);
        debug!("Template and cover managers updated successfully");

        for presence in self.media_players.values_mut() {
            if presence.is_stalled() {
                presence.update_managers(
                    self.template_manager.clone(),
                    self.cover_manager.clone(),
                    self.config.clone(),
                    cover_changed,
                );
                continue;
            }
            let pid = presence.player_id();
            let url = presence.current_url();
            let title = presence.current_title();
            let resolution = self.config.resolve_source(
                &pid.identity,
                &pid.player_bus_name,
                url.as_deref(),
                title.as_deref(),
            );
            let player_config = &resolution.config;
            let is_allowed =
                self.config
                    .is_source_allowed(&pid.identity, &pid.player_bus_name, &resolution);
            if player_config.ignore || !is_allowed {
                debug!(
                    "Player now {}: {}",
                    if player_config.ignore {
                        "ignored"
                    } else {
                        "disallowed"
                    },
                    pid.identity
                );
                let _ = presence.destroy_discord_client();
            } else {
                presence.update_managers(
                    self.template_manager.clone(),
                    self.cover_manager.clone(),
                    self.config.clone(),
                    cover_changed,
                );
            }
        }

        self.media_players.retain(|_norm_id, presence| {
            if presence.is_stalled() {
                return true;
            }
            let pid = presence.player_id();
            let url = presence.current_url();
            let title = presence.current_title();
            let resolution = self.config.resolve_source(
                &pid.identity,
                &pid.player_bus_name,
                url.as_deref(),
                title.as_deref(),
            );
            !resolution.config.ignore
                && self
                    .config
                    .is_source_allowed(&pid.identity, &pid.player_bus_name, &resolution)
        });

        debug!("All media players updated with new configuration");
        Ok(())
    }

    fn destroy_discord_clients(&mut self) {
        for presence in self.media_players.values_mut() {
            if let Err(e) = presence.destroy_discord_client() {
                warn!("Failed to destroy Discord client: {}", e.safe_reason());
                debug!("Failed to destroy Discord client: {e}");
            }
        }
    }

    fn has_changed_discord_socket(&self) -> bool {
        self.media_players.values().any(|presence| {
            presence
                .connected_socket()
                .is_some_and(|socket| discord::socket_changed(&socket))
        })
    }

    pub async fn update(&mut self) -> Result<(), MprisenceError> {
        self.pass_started = std::time::Instant::now();
        let result = self.update_pass().await;
        for presence in self.media_players.values() {
            presence.clear_snapshot();
        }
        result
    }

    async fn update_pass(&mut self) -> Result<(), MprisenceError> {
        trace!("Starting Discord presence update cycle");

        let discord_running = discord::is_discord_running();
        if !discord_running {
            trace!("Discord is not running, destroying all Discord clients");
            self.destroy_discord_clients();
            self.sync_dbus_state(false);
            return Ok(());
        }
        if self.has_changed_discord_socket() {
            info!("Discord IPC socket changed, reconnecting");
            self.destroy_discord_clients();
        }

        trace!("Scanning for active media players");

        let cfg = self.loaded.clone();
        let selected =
            player::listing::select_active_players(&cfg).map_err(MprisenceError::Discovery)?;
        for warning in selected.warnings {
            warn!("Skipping MPRIS player after discovery failure: {}", warning);
        }
        if let Some(dbus) = &self.dbus {
            let mut source_ids = HashMap::new();
            for p in selected
                .shown
                .values()
                .flatten()
                .chain(selected.hidden.iter())
                .chain(selected.suppressed.iter())
            {
                let md = p.get_metadata().ok();
                let key: SourceKey = (
                    p.identity().to_string(),
                    player::canonical_player_bus_name(p.bus_name()),
                    md.as_ref().and_then(|m| m.url()).map(str::to_string),
                    md.as_ref().and_then(|m| m.title()).map(str::to_string),
                );
                let id = self.source_ids.remove(&key).unwrap_or_else(|| {
                    crate::players::source_id_for_live(
                        &cfg,
                        &key.0,
                        &key.1,
                        key.2.as_deref(),
                        key.3.as_deref(),
                    )
                });
                source_ids.insert(key, id);
            }
            dbus.record_seen_players(source_ids.values().cloned());
            self.source_ids = source_ids;
            let mut sig_parts: Vec<String> = selected
                .shown
                .values()
                .flatten()
                .map(|p| {
                    let status = p.get_playback_status().ok();
                    let blocked = player::listing::is_streaming_blocked(&cfg, p);
                    format!("s:{}:{status:?}:{blocked}", p.bus_name())
                })
                .chain(
                    selected
                        .hidden
                        .iter()
                        .map(|p| format!("h:{}", p.bus_name())),
                )
                .chain(
                    selected
                        .suppressed
                        .iter()
                        .map(|p| format!("x:{}", p.bus_name())),
                )
                .chain(
                    selected
                        .stalled
                        .iter()
                        .map(|p| format!("z:{}:{}", p.bus_name, p.confirmed)),
                )
                .collect();
            sig_parts.sort_unstable();
            dbus.update_players_signature(sig_parts.join(","));
        }
        // A player that has only just stopped answering may be busy, so it
        // keeps its activity until a probe confirms otherwise.
        let waiting: HashSet<String> = selected
            .stalled
            .iter()
            .filter(|p| !p.confirmed)
            .map(|p| p.unique_name.clone())
            .collect();
        let candidates = selected.shown;

        // Phase 1.6: presence-key migration. When URL-merge changes the
        // post-merge norm_id of an existing logical player (e.g. plasma
        // begins or ceases to expose a tab the native bus also reports),
        // re-key the existing Presence so its Discord IPC client, listener
        // thread, and cached playback state survive instead of being torn
        // down and reconstructed.
        {
            let existing: HashMap<SmolStr, SmolStr> = self
                .media_players
                .iter()
                .filter(|(_, p)| !waiting.contains(p.player_id().unique_name.as_str()))
                .map(|(k, p)| (k.clone(), p.player_id().player_bus_name.clone()))
                .collect();

            let buckets: Vec<BucketSummary> = candidates
                .iter()
                .map(|(norm_id, players)| {
                    let ids: Vec<PlayerIdentifier> =
                        players.iter().map(PlayerIdentifier::from).collect();
                    let mut bus_names: Vec<SmolStr> =
                        ids.iter().map(|id| id.player_bus_name.clone()).collect();
                    bus_names.sort_unstable();
                    let winner_idx = select_richest_player(players, None);
                    BucketSummary {
                        norm_id: norm_id.clone(),
                        bus_names,
                        winner_bus: ids[winner_idx].player_bus_name.clone(),
                    }
                })
                .collect();

            let (migrations, drops) = compute_presence_migrations(&existing, &buckets);

            for d in drops {
                if let Some(mut p) = self.media_players.remove(&d.key) {
                    warn!(
                        "Dropping duplicate presence '{}' (superseded by '{}')",
                        d.key, d.superseded_by
                    );
                    if let Err(e) = p.destroy_discord_client() {
                        warn!(
                            "Failed to destroy Discord client for {}: {}",
                            d.key,
                            e.safe_reason()
                        );
                        debug!("Failed to destroy Discord client for {}: {e}", d.key);
                    }
                    p.stop_listener();
                }
                self.dedup_selection.remove(&d.key);
            }

            for m in migrations {
                if let Some(presence) = self.media_players.remove(&m.from_key) {
                    debug!(
                        "Migrating presence '{}' -> '{}' (URL-merge bucket rename)",
                        m.from_key, m.to_key
                    );
                    self.media_players.insert(m.to_key.clone(), presence);
                }
                if let Some(sel) = self.dedup_selection.remove(&m.from_key) {
                    self.dedup_selection.insert(m.to_key, sel);
                }
            }
        }

        // Phase 2: for each identity group select one winner and update/create
        // the corresponding Presence.  This ensures at most one Discord IPC
        // connection per logical player identity.
        let mut current_norm_ids = HashSet::new();
        let mut duplicate_norm_ids = HashSet::new();

        for (norm_id, mut group) in candidates {
            current_norm_ids.insert(norm_id.clone());

            let current_bus = self
                .media_players
                .get(&norm_id)
                .map(|presence| presence.player_id().player_bus_name.clone());

            let ids: Vec<PlayerIdentifier> = group.iter().map(PlayerIdentifier::from).collect();

            // A group has >1 player only when several native bus names expose
            // the same player (e.g. mpd + playerctld, or plasma + native
            // browser). Bridge groups are always single-element.
            let winner_idx = if group.len() > 1 {
                select_richest_player(&group, current_bus.as_deref())
            } else {
                select_winner_idx(&ids, current_bus.as_deref())
            };

            if ids.len() > 1 {
                duplicate_norm_ids.insert(norm_id.clone());

                let mut bus_names: Vec<&str> =
                    ids.iter().map(|id| id.player_bus_name.as_str()).collect();
                bus_names.sort_unstable();

                let buses_signature = bus_names.join(", ");
                let winner_bus = SmolStr::new(ids[winner_idx].player_bus_name.as_str());

                let next = DedupSelection {
                    buses_signature: buses_signature.clone(),
                    winner_bus: winner_bus.clone(),
                };

                match self.dedup_selection.get(&norm_id) {
                    None => {
                        warn!(
                            "Duplicate MPRIS bus names detected for '{}': [{}] - selecting '{}'",
                            ids[0].identity, buses_signature, winner_bus
                        );
                        self.dedup_selection.insert(norm_id.clone(), next);
                    }
                    Some(prev)
                        if prev.buses_signature != buses_signature
                            || prev.winner_bus != winner_bus =>
                    {
                        warn!(
                            "Dedup selection changed for '{}': [{}] - now selecting '{}'",
                            ids[0].identity, buses_signature, winner_bus
                        );
                        self.dedup_selection.insert(norm_id.clone(), next);
                    }
                    Some(_) => {}
                }
            }

            let winner_player = group.remove(winner_idx);
            let winner_id = &ids[winner_idx];

            trace!("Processing player {}", winner_id);

            if let Some(presence) = self.media_players.get_mut(&norm_id) {
                if let Err(e) = presence.initialize_discord_client() {
                    warn!(
                        "Failed to initialize Discord client for {}: {}",
                        winner_id.identity,
                        e.safe_reason()
                    );
                    debug!(
                        "Failed to initialize Discord client for {}: {e}",
                        winner_id.identity
                    );
                }
                // In event-driven mode, signals drive most Discord updates. The discovery
                // tick still calls presence.update() so that position jumps (seeks on
                // players that don't emit Seeked) are caught by the has_position_jump
                // check inside update(). The internal diff logic prevents unnecessary
                // Discord pushes when nothing has changed.
                if let Err(e) = presence.update(winner_player).await {
                    warn!(
                        "Failed to update presence for {}: {}",
                        winner_id.identity,
                        e.safe_reason()
                    );
                    debug!("Failed to update presence for {}: {e}", winner_id.identity);
                }
            } else {
                debug!("New media player detected: {}", winner_id.identity);
                let mut presence = Presence::new(
                    winner_player,
                    self.template_manager.clone(),
                    self.cover_manager.clone(),
                    self.config.clone(),
                    self.artwork_ready.clone(),
                    self.discord_status_changed.clone(),
                );
                if let Err(e) = presence.initialize_discord_client() {
                    warn!(
                        "Failed to initialize Discord client for new player {}: {}",
                        winner_id.identity,
                        e.safe_reason()
                    );
                    debug!(
                        "Failed to initialize Discord client for new player {}: {e}",
                        winner_id.identity
                    );
                }
                // Always do the initial Discord push when a new player is discovered,
                // even in event-driven mode - signals only fire on *changes*, so the
                // current state must be pushed once at creation time.
                if let Err(e) = presence.update_from_current_state().await {
                    warn!(
                        "Failed to set initial presence for {}: {}",
                        winner_id.identity,
                        e.safe_reason()
                    );
                    debug!(
                        "Failed to set initial presence for {}: {e}",
                        winner_id.identity
                    );
                }
                self.media_players.insert(norm_id, presence);
            }
        }

        // Phase 3: remove entries whose player has gone away or been reconfigured.
        self.media_players.retain(|norm_id, presence| {
            if !current_norm_ids.contains(norm_id)
                && waiting.contains(presence.player_id().unique_name.as_str())
            {
                return true;
            }
            let (identity, player_bus_name) = {
                let pid = presence.player_id();
                (pid.identity.clone(), pid.player_bus_name.clone())
            };
            // Use URL-aware config to respect web_player overrides (e.g. SoundCloud
            // un-ignoring a browser that is ignored by default).
            // Also try title-suffix inference for players without xesam:url.
            let url = presence.current_url();
            let title = presence.current_title();
            let resolution = self.config.resolve_source(
                &identity,
                &player_bus_name,
                url.as_deref(),
                title.as_deref(),
            );
            let allowed = self
                .config
                .is_source_allowed(&identity, &player_bus_name, &resolution);
            let keep = current_norm_ids.contains(norm_id) && !resolution.config.ignore && allowed;
            if !keep {
                let reason = if !current_norm_ids.contains(norm_id) {
                    "player no longer exists"
                } else if resolution.config.ignore {
                    "player is now ignored"
                } else {
                    "player is not in the allowed list"
                };
                debug!(
                    "Media player removed from tracking: {} ({})",
                    identity, reason
                );
                if let Err(e) = presence.destroy_discord_client() {
                    warn!(
                        "Failed to destroy Discord client for {}: {}",
                        identity,
                        e.safe_reason()
                    );
                    debug!("Failed to destroy Discord client for {identity}: {e}");
                }
            }
            keep
        });

        self.dedup_selection.retain(|norm_id, _| {
            current_norm_ids.contains(norm_id) && duplicate_norm_ids.contains(norm_id)
        });
        self.sync_dbus_state(discord_running);

        Ok(())
    }

    pub async fn run(&mut self) -> Result<(), MprisenceError> {
        info!("Starting mprisence service");
        if self.config.event_driven() {
            info!(
                "Run mode: event-driven (D-Bus signal monitoring, fallback poll={}ms)",
                self.config.fallback_poll_interval()
            );
            self.run_event_driven().await
        } else {
            info!("Run mode: polling (interval={}ms)", self.config.interval());
            self.run_polling().await
        }
    }

    async fn publish_ready_artwork(&mut self) {
        for presence in self.media_players.values_mut() {
            if let Err(err) = presence.publish_ready_artwork().await {
                warn!("Failed to publish resolved activity: {}", err.safe_reason());
                debug!("Failed to publish resolved activity: {err}");
            }
        }
        self.sync_dbus_state(discord::is_discord_running());
    }

    /// When a presence has something to send that the last pass could not.
    fn next_wake(&self) -> Option<std::time::Instant> {
        self.media_players
            .values()
            .filter(|presence| !presence.is_stalled())
            .filter_map(|presence| presence.next_wake(self.pass_started))
            .min()
    }

    async fn run_polling(&mut self) -> Result<(), MprisenceError> {
        let mut interval = tokio::time::interval(Duration::from_millis(self.config.interval()));
        let mut cache_cleanup_interval = tokio::time::interval(Duration::from_secs(6 * 60 * 60));
        let mut shutdown_handle = ShutdownHandle::new();
        let shutdown = shutdown_handle.wait();
        tokio::pin!(shutdown);

        loop {
            let wake = self.next_wake();
            tokio::select! {
                _ = wake_at(wake) => {
                    if let Err(e) = self.update().await {
                        error!("Failed to update presence: {}", e.safe_reason());
                        debug!("Failed to update presence: {e}");
                    }
                }
                _ = &mut shutdown => {
                    info!("Shutting down mprisence");
                    self.destroy_discord_clients();
                    self.sync_dbus_state(false);
                    break;
                }
                _ = self.artwork_ready.notified() => self.publish_ready_artwork().await,
                _ = self.discord_status_changed.notified() => self.sync_dbus_state(discord::is_discord_running()),
                _ = interval.tick() => {
                    trace!("Running periodic presence update");
                    if let Err(e) = self.update().await {
                        error!("Failed to update presence: {}", e.safe_reason());
                        debug!("Failed to update presence: {e}");
                    }
                },
                _ = cache_cleanup_interval.tick() => {
                    debug!("Starting periodic cache cleanup");
                    match cover::clean_cache().await {
                        Ok(_) => debug!("Cache cleanup completed successfully"),
                        Err(e) => {
                            error!("Cache cleanup failed: {}", e.safe_reason());
                            debug!("Cache cleanup failed: {e}");
                        }
                    }
                },
                Ok(change) = self.config_rx.recv() => {
                    match change {
                        config::ConfigChange::Reloaded => {
                            debug!("Configuration change detected");
                            if self.config.event_driven() {
                                warn!("event_driven flag flipped at runtime; restart mprisence to switch modes");
                            }
                            interval = tokio::time::interval(Duration::from_millis(self.config.interval()));

                            let mut failed = None;
                            if let Err(e) = self.handle_config_change().await {
                                error!(
                                    "Failed to handle configuration change: {}",
                                    e.safe_reason()
                                );
                                debug!("Failed to handle configuration change: {e}");
                                failed = Some(self.config.apply_error(&e.to_string()));
                            } else if let Err(e) = self.update().await {
                                error!(
                                    "Failed to refresh players after config reload: {}",
                                    e.safe_reason()
                                );
                                debug!("Failed to refresh players after config reload: {e}");
                            }
                            if let Some(dbus) = &self.dbus {
                                dbus.update_config_error(failed);
                            }
                        },
                        config::ConfigChange::Error(e) => {
                            error!("Configuration error: {}", e);
                            if let Some(dbus) = &self.dbus {
                                let info = self.config.last_error().unwrap_or((e, None));
                                dbus.update_config_error(Some(info));
                            }
                        }
                    }
                },
                else => {
                    warn!("All event sources have closed, initiating shutdown");
                    break;
                }
            }
        }

        Ok(())
    }

    async fn run_event_driven(&mut self) -> Result<(), MprisenceError> {
        let (event_tx, mut event_rx) = mpsc::channel::<PlayerEvent>(64);

        let mut fallback_poll_interval =
            tokio::time::interval(Duration::from_millis(self.config.fallback_poll_interval()));
        let mut cache_cleanup_interval = tokio::time::interval(Duration::from_secs(6 * 60 * 60));

        // Install SIGTERM handler before initial discovery so a stop during startup
        // still clears Discord activity and exits cleanly.
        let mut shutdown_handle = ShutdownHandle::new();

        // Prime once so listeners attach to whatever is already running.
        debug!("fallback poll (initial)");
        if let Err(e) = self.update().await {
            error!("Initial discovery failed: {}", e.safe_reason());
            debug!("Initial discovery failed: {e}");
        }
        self.ensure_listeners(&event_tx);

        let shutdown = shutdown_handle.wait();
        tokio::pin!(shutdown);

        loop {
            let wake = self.next_wake();
            tokio::select! {
                _ = wake_at(wake) => {
                    if let Err(e) = self.update().await {
                        error!("Failed to update presence: {}", e.safe_reason());
                        debug!("Failed to update presence: {e}");
                    }
                }
                _ = &mut shutdown => {
                    info!("Shutting down mprisence");
                    self.destroy_discord_clients();
                    self.sync_dbus_state(false);
                    break;
                }
                _ = self.artwork_ready.notified() => self.publish_ready_artwork().await,
                _ = self.discord_status_changed.notified() => self.sync_dbus_state(discord::is_discord_running()),
                Some(evt) = event_rx.recv() => {
                    // Collapse bursts from one listener before re-reading MPRIS state.
                    let (evt, deferred) = events::drain_latest_refresh(evt, &mut event_rx);
                    self.handle_player_event(evt, &event_tx).await;
                    for deferred_evt in deferred {
                        self.handle_player_event(deferred_evt, &event_tx).await;
                    }
                    // Don't reset the fallback poll timer here - doing so starves
                    // the discovery poll when events arrive faster than the poll
                    // interval (e.g. every 1s from YT/SC). Without a self-healing
                    // poll, players whose listeners die (PlayerShutDown from bridge
                    // pruning stale sources) are never re-discovered and disappear
                    // from Discord until a service restart.
                    // The fallback poll fires every fallback_poll_interval ms
                    // regardless of event flow - this is intentional.
                    // fallback_poll_interval.reset();
                },
                _ = fallback_poll_interval.tick() => {
                    trace!("fallback poll tick");
                    if let Err(e) = self.update().await {
                        error!("Failed to refresh players: {}", e.safe_reason());
                        debug!("Failed to refresh players: {e}");
                    }
                    self.ensure_listeners(&event_tx);
                },
                _ = cache_cleanup_interval.tick() => {
                    debug!("Starting periodic cache cleanup");
                    match cover::clean_cache().await {
                        Ok(_) => debug!("Cache cleanup completed successfully"),
                        Err(e) => {
                            error!("Cache cleanup failed: {}", e.safe_reason());
                            debug!("Cache cleanup failed: {e}");
                        }
                    }
                },
                Ok(change) = self.config_rx.recv() => {
                    match change {
                        config::ConfigChange::Reloaded => {
                            debug!("Configuration change detected");
                            if !self.config.event_driven() {
                                warn!("event_driven flag flipped to false at runtime; restart mprisence to switch back to polling mode");
                            }
                            fallback_poll_interval = tokio::time::interval(
                                Duration::from_millis(self.config.fallback_poll_interval()),
                            );
                            let mut failed = None;
                            if let Err(e) = self.handle_config_change().await {
                                error!(
                                    "Failed to handle configuration change: {}",
                                    e.safe_reason()
                                );
                                debug!("Failed to handle configuration change: {e}");
                                failed = Some(self.config.apply_error(&e.to_string()));
                            } else if let Err(e) = self.update().await {
                                error!(
                                    "Failed to refresh players after config reload: {}",
                                    e.safe_reason()
                                );
                                debug!("Failed to refresh players after config reload: {e}");
                            }
                            self.ensure_listeners(&event_tx);
                            if let Some(dbus) = &self.dbus {
                                dbus.update_config_error(failed);
                            }
                        },
                        config::ConfigChange::Error(e) => {
                            error!("Configuration error: {}", e);
                            if let Some(dbus) = &self.dbus {
                                let info = self.config.last_error().unwrap_or((e, None));
                                dbus.update_config_error(Some(info));
                            }
                        }
                    }
                },
                else => {
                    warn!("All event sources have closed, initiating shutdown");
                    break;
                }
            }
        }

        Ok(())
    }

    fn ensure_listeners(&mut self, tx: &mpsc::Sender<PlayerEvent>) {
        for (norm_id, presence) in self.media_players.iter_mut() {
            presence.ensure_listener(tx.clone(), norm_id.clone());
        }
    }

    async fn handle_player_event(&mut self, evt: PlayerEvent, tx: &mpsc::Sender<PlayerEvent>) {
        let PlayerEvent {
            norm_id,
            listener_generation,
            kind,
        } = evt;
        trace!("dispatch event to {}: {:?}", norm_id, kind);

        let outcome = match self.media_players.get_mut(&norm_id) {
            Some(presence) => {
                if !presence.listener_generation_matches(listener_generation) {
                    trace!(
                        "ignoring stale listener event for {} (generation {})",
                        norm_id,
                        listener_generation
                    );
                    return;
                }
                let handled = presence.handle_event(kind).await;
                presence.clear_snapshot();
                match handled {
                    Ok(outcome) => outcome,
                    Err(e) => {
                        warn!("handle_event failed for {}: {}", norm_id, e.safe_reason());
                        debug!("handle_event failed for {norm_id}: {e}");
                        EventOutcome::Continue
                    }
                }
            }
            None => {
                trace!("event for unknown presence {} (already removed)", norm_id);
                return;
            }
        };

        if matches!(outcome, EventOutcome::ShouldRemove) {
            debug!(
                "removing presence {} (listener reported termination)",
                norm_id
            );
            if let Some(mut presence) = self.media_players.remove(&norm_id) {
                presence.stop_listener();
                if let Err(e) = presence.destroy_discord_client() {
                    warn!(
                        "Failed to destroy Discord client for {}: {}",
                        norm_id,
                        e.safe_reason()
                    );
                    debug!("Failed to destroy Discord client for {norm_id}: {e}");
                }
            }
            // Do NOT trigger immediate rediscovery here. The D-Bus name may
            // linger briefly after the player signals shutdown, causing a
            // spurious re-detection that opens a new Discord IPC connection.
            // That second connection interferes with Discord's activity cleanup
            // from the first connection, leaving a stale rich presence.
            // Instead, let the normal fallback_poll_interval tick (default 5s)
            // handle re-detection - by then the name will be fully gone, or
            // if the player genuinely restarted it will be picked up cleanly.
            self.ensure_listeners(tx);
        }
        self.sync_dbus_state(discord::is_discord_running());
    }
}

struct ShutdownHandle {
    #[cfg(unix)]
    term: Option<tokio::signal::unix::Signal>,
}

impl ShutdownHandle {
    fn new() -> Self {
        #[cfg(unix)]
        let term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        Self {
            #[cfg(unix)]
            term,
        }
    }

    async fn wait(&mut self) {
        #[cfg(unix)]
        if let Some(term) = self.term.as_mut() {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn wake_at(at: Option<std::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}
