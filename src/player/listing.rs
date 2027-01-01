use std::{collections::HashMap, time::Duration};

use mpris::PlaybackStatus;
use smol_str::SmolStr;

use crate::{
    config::schema::{Config, PlayerConfig, PlayerConfigMatch, SourceRoute, WebPlayerConfig},
    player::{
        bridge_browser, canonical_player_bus_name, is_mprisence_web_bridge_bus,
        is_playerctld_no_active_error, merge_url_duplicates, select_richest_player,
        should_suppress_native,
        stall::{self, StalledPlayer},
        BridgedSource, Player, PlayerFinder,
    },
    utils::normalize_player_identity,
};

pub struct SelectionResult {
    pub shown: HashMap<SmolStr, Vec<Player>>,
    pub suppressed: Vec<Player>,
    pub hidden: Vec<Player>,
    pub stalled: Vec<StalledPlayer>,
    pub warnings: Vec<String>,
}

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

fn group_key(bus_name: &str, identity: &str) -> SmolStr {
    if is_mprisence_web_bridge_bus(bus_name) {
        SmolStr::new(bus_name)
    } else {
        SmolStr::new(normalize_player_identity(identity))
    }
}

pub(crate) fn resolve_player(
    config: &Config,
    identity: &str,
    bus_name: &str,
    url: Option<&str>,
    title: Option<&str>,
) -> (crate::config::schema::SourceResolution, bool) {
    let is_bridge = is_mprisence_web_bridge_bus(bus_name);
    let known_web = is_bridge || super::is_browser_source(bus_name, identity);
    let (cfg_id, cfg_bus) = if is_bridge {
        (super::BRIDGE_CONFIG_KEY, super::BRIDGE_CONFIG_KEY)
    } else {
        (identity, bus_name)
    };
    let resolution = config.resolve_classified_source(cfg_id, cfg_bus, url, title, known_web);
    let match_keys: Vec<String> = resolution
        .player_matches
        .iter()
        .map(|m| m.config_key.clone())
        .collect();
    let allowed = config.is_source_allowed(
        identity,
        bus_name,
        &match_keys,
        resolution.web_player_key.as_deref(),
    );
    (resolution, allowed)
}

/// Whether the player's current track is kept off Discord for being online.
pub(crate) fn is_streaming_blocked(config: &Config, player: &Player) -> bool {
    let metadata = player.get_metadata().ok();
    let url = metadata.as_ref().and_then(|m| m.url());
    let title = metadata.as_ref().and_then(|m| m.title());
    let bus = canonical_player_bus_name(player.bus_name());
    let (resolution, _) = resolve_player(config, player.identity(), &bus, url, title);
    resolution.config.blocks_streaming(url)
}

fn normalized_title(title: Option<&str>, suffix: Option<&str>) -> Option<String> {
    let title = title?;
    let stripped = match suffix {
        Some(s) => title.strip_suffix(s).map(str::trim_end).unwrap_or(title),
        None => title,
    };
    let trimmed = stripped.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Single source of truth for which live players are shown on Discord.
/// Filters ignored and disallowed players before merging URL duplicates and
/// suppressing bridged native browser endpoints.
pub fn select_active_players(config: &Config) -> Result<SelectionResult, String> {
    let mut finder = PlayerFinder::new().map_err(|e| e.to_string())?;
    finder.set_player_timeout_ms(5000);

    let iter_players = finder.iter_players().map_err(|e| e.to_string())?;
    let mut shown_candidates: HashMap<SmolStr, Vec<Player>> = HashMap::new();
    let mut hidden = Vec::new();
    let mut warnings = Vec::new();

    for player in iter_players {
        let player = match player {
            Ok(p) => p,
            Err(err) if is_playerctld_no_active_error(err.client_error()) => {
                log::debug!("Skipping playerctld proxy without an active player");
                continue;
            }
            Err(err) => {
                log::debug!("Skipping MPRIS player after discovery failure: {err}");
                warnings.push(err.safe_reason());
                continue;
            }
        };

        player.take_snapshot();
        if stall::is_stalled(player.unique_name()) {
            continue;
        }
        let bus = canonical_player_bus_name(player.bus_name());
        let identity = player.identity();
        let metadata = player.get_metadata().ok();
        let url = metadata
            .as_ref()
            .and_then(|m| m.url().map(|s| s.to_string()));
        let title = metadata
            .as_ref()
            .and_then(|m| m.title().map(|s| s.to_string()));
        let (resolution, allowed) =
            resolve_player(config, identity, &bus, url.as_deref(), title.as_deref());

        if !allowed || resolution.config.ignore {
            hidden.push(player);
            continue;
        }

        let key = group_key(&bus, identity);
        shown_candidates.entry(key).or_default().push(player);
    }

    let merged = merge_url_duplicates(shown_candidates);
    let bridged_sources: Vec<BridgedSource> = merged
        .values()
        .flatten()
        .filter(|p| is_mprisence_web_bridge_bus(p.bus_name()))
        .filter_map(|p| {
            let metadata = p.get_metadata().ok()?;
            let browser = bridge_browser(&metadata)?;
            let url = metadata.url().map(|s| s.to_string())?;
            let raw_title = metadata.title().map(|s| s.to_string());
            let (resolution, _) = resolve_player(
                config,
                p.identity(),
                &canonical_player_bus_name(p.bus_name()),
                Some(&url),
                raw_title.as_deref(),
            );
            let title = normalized_title(raw_title.as_deref(), resolution.title_suffix.as_deref());
            Some(BridgedSource {
                browser,
                url,
                title,
            })
        })
        .collect();

    let mut shown = HashMap::new();
    let mut suppressed = Vec::new();
    for (key, players) in merged {
        let drop_group = !bridged_sources.is_empty()
            && players.iter().all(|p| {
                let canon = canonical_player_bus_name(p.bus_name());
                let metadata = p.get_metadata().ok();
                let native_url = metadata
                    .as_ref()
                    .and_then(|m| m.url().map(|s| s.to_string()));
                let native_raw_title = metadata
                    .as_ref()
                    .and_then(|m| m.title().map(|s| s.to_string()));
                let (resolution, _) = resolve_player(
                    config,
                    p.identity(),
                    &canon,
                    native_url.as_deref(),
                    native_raw_title.as_deref(),
                );
                let native_title = normalized_title(
                    native_raw_title.as_deref(),
                    resolution.title_suffix.as_deref(),
                );
                should_suppress_native(
                    &canon,
                    native_url.as_deref(),
                    native_title.as_deref(),
                    &bridged_sources,
                )
            });
        if drop_group {
            suppressed.extend(players);
        } else {
            shown.insert(key, players);
        }
    }

    Ok(SelectionResult {
        shown,
        suppressed,
        hidden,
        stalled: stall::stalled_players(),
        warnings,
    })
}

fn resolve_listed_player(
    config: &Config,
    identity: &str,
    bus_name: &str,
    url: Option<&str>,
    title: Option<&str>,
) -> (
    crate::config::schema::SourceResolution,
    Option<(String, WebPlayerConfig)>,
    bool,
) {
    let (resolution, allowed) = resolve_player(config, identity, bus_name, url, title);
    let web_player_match = resolution
        .web_player_key
        .as_ref()
        .map(|key| (key.clone(), config.resolve_web_player_config(key)));
    (resolution, web_player_match, allowed)
}

fn to_listed(
    config: &Config,
    player: Player,
    is_duplicate: bool,
    is_suppressed: bool,
) -> ListedPlayer {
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

    let (resolution, web_player_match, allowed) = resolve_listed_player(
        config,
        &identity,
        &player_bus_name,
        url.as_deref(),
        title.as_deref(),
    );

    ListedPlayer {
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
        is_duplicate,
        is_suppressed,
    }
}

/// A row for a player that is open but cannot be read right now.
fn to_stalled(
    config: &Config,
    bus_name: &str,
    identity: String,
    status: Option<PlaybackStatus>,
) -> ListedPlayer {
    let player_bus_name = canonical_player_bus_name(bus_name);
    let (resolution, web_player_match, allowed) =
        resolve_listed_player(config, &identity, &player_bus_name, None, None);
    ListedPlayer {
        id: normalize_player_identity(&identity),
        player_bus_name,
        identity,
        status,
        title: None,
        artists: None,
        album: None,
        length: None,
        url: None,
        web_player_match,
        player_matches: resolution.player_matches,
        route: resolution.route,
        config: resolution.config,
        allowed,
        is_duplicate: false,
        is_suppressed: false,
    }
}

pub fn discover_players(config: &Config) -> Result<(Vec<ListedPlayer>, Vec<String>), String> {
    let selected = select_active_players(config)?;
    let mut entries = Vec::new();

    for (_key, group) in selected.shown {
        let winner_idx = if group.len() > 1 {
            select_richest_player(&group, None)
        } else {
            0
        };
        for (idx, player) in group.into_iter().enumerate() {
            entries.push(to_listed(config, player, idx != winner_idx, false));
        }
    }

    for player in selected.suppressed {
        entries.push(to_listed(config, player, false, true));
    }

    let mut hidden_groups: HashMap<SmolStr, Vec<Player>> = HashMap::new();
    for player in selected.hidden {
        let bus = canonical_player_bus_name(player.bus_name());
        let key = group_key(&bus, player.identity());
        hidden_groups.entry(key).or_default().push(player);
    }
    for (_key, group) in hidden_groups {
        let winner_idx = if group.len() > 1 {
            select_richest_player(&group, None)
        } else {
            0
        };
        for (idx, player) in group.into_iter().enumerate() {
            entries.push(to_listed(config, player, idx != winner_idx, false));
        }
    }

    for stalled in selected.stalled {
        if let Some(identity) = stalled.identity {
            let status = stalled.status.and_then(|s| s.parse().ok());
            entries.push(to_stalled(config, &stalled.bus_name, identity, status));
        }
    }

    entries.sort_by(|a, b| {
        a.identity
            .to_lowercase()
            .cmp(&b.identity.to_lowercase())
            .then_with(|| a.player_bus_name.cmp(&b.player_bus_name))
    });
    Ok((entries, selected.warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::WebPlayerConfigLayer;

    #[test]
    fn resolve_listed_player_preserves_web_player_match_for_url_less_title_match() {
        let mut cfg = Config::default();
        cfg.web_player_enabled = true;
        cfg.user_web_player.insert(
            "custom_radio".into(),
            WebPlayerConfigLayer {
                match_patterns: Some(vec!["custom.radio.test".into()]),
                name: Some("Custom Radio".into()),
                ignore: Some(false),
                ..Default::default()
            },
        );
        cfg.user_web_player.insert(
            "suffix_only".into(),
            WebPlayerConfigLayer {
                match_patterns: Some(vec![]),
                name: Some("Suffix Radio".into()),
                title_suffix: Some(" | Suffix Radio".into()),
                ignore: Some(false),
                ..Default::default()
            },
        );
        cfg.rebuild_merged_web_player();
        cfg.precompile_patterns();

        let (resolution, web_match, allowed) = resolve_listed_player(
            &cfg,
            "Chromium",
            "chromium",
            None,
            Some("Custom Radio Show | Custom Radio"),
        );
        assert!(allowed);
        assert_eq!(resolution.route, SourceRoute::WebPlayer);
        assert_eq!(resolution.web_player_key.as_deref(), Some("custom_radio"));
        assert_eq!(
            web_match
                .as_ref()
                .map(|(k, v)| (k.as_str(), v.name.as_deref())),
            Some(("custom_radio", Some("Custom Radio")))
        );

        let (foreign_res, foreign_match, _) = resolve_listed_player(
            &cfg,
            "Chromium",
            "chromium",
            Some("https://other.example/watch"),
            Some("Custom Radio Show | Custom Radio"),
        );
        assert_eq!(foreign_res.route, SourceRoute::UnmatchedWeb);
        assert!(foreign_match.is_none());

        let (title_only_res, title_only_match, _) = resolve_listed_player(
            &cfg,
            "Firefox",
            "firefox",
            Some("https://other.example/stream"),
            Some("Night Mix | Suffix Radio"),
        );
        assert_eq!(title_only_res.route, SourceRoute::WebPlayer);
        assert_eq!(
            title_only_match
                .as_ref()
                .map(|(k, v)| (k.as_str(), v.name.as_deref())),
            Some(("suffix_only", Some("Suffix Radio")))
        );
    }
}
