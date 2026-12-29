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

pub struct SelectionResult {
    pub shown: HashMap<SmolStr, Vec<Player>>,
    pub suppressed: Vec<Player>,
    pub hidden: Vec<Player>,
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

fn resolve_player(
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
                warnings.push(err.to_string());
                continue;
            }
        };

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
    let bridged_sources: Vec<(String, String)> = merged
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

    let mut shown = HashMap::new();
    let mut suppressed = Vec::new();
    for (key, players) in merged {
        let drop_group = !bridged_sources.is_empty()
            && players.iter().all(|p| {
                let canon = canonical_player_bus_name(p.bus_name());
                let native_url = p
                    .get_metadata()
                    .ok()
                    .and_then(|m| m.url().map(|s| s.to_string()));
                should_suppress_native(&canon, native_url.as_deref(), &bridged_sources)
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
        warnings,
    })
}

fn to_listed(
    config: &Config,
    mut player: Player,
    is_duplicate: bool,
    is_suppressed: bool,
) -> ListedPlayer {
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

    let (resolution, allowed) = resolve_player(
        config,
        &identity,
        &player_bus_name,
        url.as_deref(),
        title.as_deref(),
    );
    let web_player_match = resolution
        .web_player_key
        .as_ref()
        .and_then(|_| config.matched_web_player_for_url(url.as_deref()));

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
    use crate::config::parse_config_str;

    #[test]
    fn hidden_source_does_not_shadow_shown_source_sharing_url() {
        let cfg = parse_config_str(
            r#"
[player.hidden_player]
match_patterns = ["bus:hidden_app"]
ignore = true

[player.shown_player]
match_patterns = ["bus:shown_app"]
ignore = false
"#,
        )
        .unwrap();
        let url = Some("https://example.com/stream");
        let (hidden_res, hidden_allowed) =
            resolve_player(&cfg, "Shared Name", "hidden_app", url, Some("Track"));
        let (shown_res, shown_allowed) =
            resolve_player(&cfg, "Shared Name", "shown_app", url, Some("Track"));

        assert!(!hidden_allowed || hidden_res.config.ignore);
        assert!(shown_allowed && !shown_res.config.ignore);
        // Only the shown candidate enters grouping/merging.
        let keys: Vec<SmolStr> = [
            ("hidden_app", hidden_res.config.ignore),
            ("shown_app", shown_res.config.ignore),
        ]
        .into_iter()
        .filter(|(_, ignored)| !ignored)
        .map(|(bus, _)| group_key(bus, "Shared Name"))
        .collect();
        assert_eq!(keys.len(), 1);
    }
}
