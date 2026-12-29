use std::{collections::HashMap, time::Duration};

use mpris::PlaybackStatus;
use smol_str::SmolStr;

use crate::{
    config::schema::{Config, PlayerConfig, PlayerConfigMatch, SourceRoute, WebPlayerConfig},
    player::{
        bridge_browser, canonical_player_bus_name, is_mprisence_web_bridge_bus,
        is_playerctld_no_active_error, merge_url_duplicates, select_richest_player,
        should_suppress_native, Player, PlayerFinder,
    },
    utils::normalize_player_identity,
};

pub struct ListedPlayer {
    pub id: String,
    pub player_bus_name: String,
    pub identity: String,
    pub status: Option<PlaybackStatus>,
    pub title: Option<String>,
    pub artists: Option<Vec<String>>,
    pub album: Option<String>,
    pub length: Option<Duration>,
    pub url: Option<String>,
    pub web_player_match: Option<(String, WebPlayerConfig)>,
    pub player_matches: Vec<PlayerConfigMatch>,
    pub route: SourceRoute,
    pub config: PlayerConfig,
    pub allowed: bool,
    pub is_duplicate: bool,
    pub is_suppressed: bool,
}

pub fn discover_players(config: &Config) -> Result<(Vec<ListedPlayer>, Vec<String>), String> {
    let mut finder = PlayerFinder::new().map_err(|e| e.to_string())?;
    finder.set_player_timeout_ms(5000);

    let iter_players = finder.iter_players().map_err(|e| e.to_string())?;
    let mut candidates: HashMap<SmolStr, Vec<Player>> = HashMap::new();
    let mut warnings = Vec::new();

    for player in iter_players {
        match player {
            Ok(player) => {
                let bus = canonical_player_bus_name(player.bus_name());
                let key = if is_mprisence_web_bridge_bus(&bus) {
                    SmolStr::new(bus)
                } else {
                    SmolStr::new(normalize_player_identity(player.identity()))
                };
                candidates.entry(key).or_default().push(player);
            }
            Err(err) if is_playerctld_no_active_error(err.client_error()) => {
                log::debug!("Skipping playerctld proxy without an active player");
            }
            Err(err) => warnings.push(err.to_string()),
        }
    }

    let candidates = merge_url_duplicates(candidates);
    let bridged_sources: Vec<(String, String)> = candidates
        .values()
        .flatten()
        .filter(|p| is_mprisence_web_bridge_bus(p.bus_name()))
        .filter_map(|p| {
            let metadata = p.get_metadata().ok()?;
            let browser = bridge_browser(&metadata)?;
            let url = metadata.url().map(|s| s.to_string())?;
            Some((browser, url))
        })
        .collect();

    let mut entries = Vec::new();
    for (_key, group) in candidates {
        let winner_idx = if group.len() > 1 {
            select_richest_player(&group, None)
        } else {
            0
        };
        let group_suppressed = !bridged_sources.is_empty()
            && group.iter().all(|p| {
                let canon = canonical_player_bus_name(p.bus_name());
                let native_url = p
                    .get_metadata()
                    .ok()
                    .and_then(|m| m.url().map(|s| s.to_string()));
                should_suppress_native(&canon, native_url.as_deref(), &bridged_sources)
            });

        for (idx, mut player) in group.into_iter().enumerate() {
            player.set_dbus_timeout_ms(5000);
            let identity = player.identity().to_string();
            let player_bus_name = canonical_player_bus_name(player.bus_name());
            let id = normalize_player_identity(&identity);
            let status = player.get_playback_status().ok();

            let (title, artists, album, length, url) = match player.get_metadata() {
                Ok(metadata) => (
                    metadata.title().map(str::to_string),
                    metadata
                        .artists()
                        .map(|values| values.into_iter().map(str::to_string).collect()),
                    metadata.album_name().map(str::to_string),
                    metadata
                        .length()
                        .map(|value| Duration::from_micros(value.as_micros() as u64)),
                    metadata.url().map(str::to_string),
                ),
                Err(_) => (None, None, None, None, None),
            };

            let is_bridge = is_mprisence_web_bridge_bus(&player_bus_name);
            let known_web = is_bridge || super::is_browser_source(&player_bus_name, &identity);
            let (cfg_id, cfg_bus) = if is_bridge {
                (super::BRIDGE_CONFIG_KEY, super::BRIDGE_CONFIG_KEY)
            } else {
                (identity.as_str(), player_bus_name.as_str())
            };
            let resolution = config.resolve_classified_source(
                cfg_id,
                cfg_bus,
                url.as_deref(),
                title.as_deref(),
                known_web,
            );
            let match_keys: Vec<String> = resolution
                .player_matches
                .iter()
                .map(|m| m.config_key.clone())
                .collect();
            let allowed = config.is_source_allowed(
                &identity,
                &player_bus_name,
                &match_keys,
                resolution.web_player_key.as_deref(),
            );
            let web_player_match = resolution
                .web_player_key
                .as_ref()
                .and_then(|_| config.matched_web_player_for_url(url.as_deref()));

            entries.push(ListedPlayer {
                id,
                player_bus_name,
                identity,
                status,
                title,
                artists,
                album,
                length,
                url,
                web_player_match,
                player_matches: resolution.player_matches,
                route: resolution.route,
                config: resolution.config,
                allowed,
                is_duplicate: idx != winner_idx,
                is_suppressed: group_suppressed,
            });
        }
    }

    entries.sort_by(|a, b| {
        a.identity
            .to_lowercase()
            .cmp(&b.identity.to_lowercase())
            .then_with(|| a.player_bus_name.cmp(&b.player_bus_name))
    });
    Ok((entries, warnings))
}
