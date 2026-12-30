use std::collections::{HashMap, HashSet};

use mpris::PlaybackStatus;
use serde::Serialize;

use crate::config::undo;
use crate::{
    autostart,
    config::{
        edit::{
            add_source_entry, add_source_entry_with_details, allow_and_show_entry, config_path,
            edit_config_atomic, insert_source_entry, load_config_fresh, parse_website_host,
            set_source_ignore, SourceKind,
        },
        schema::{
            is_regex_pattern, is_wildcard_pattern, matches_normalized_pattern, parse_match_target,
            Config, PlayerMatchTarget, SourceRoute,
        },
        settings::{validate_app_id, validate_icon, validate_name},
    },
    metadata::MetadataSource,
    player::{
        is_mprisence_web_bridge_bus, is_proxy_bus_name,
        listing::{discover_players, ListedPlayer},
        BRIDGE_CONFIG_KEY,
    },
    service,
    utils::normalize_player_identity,
};

pub const BLOCKED_ALLOWED_PLAYERS: &str = "Blocked by allowed_players in config.toml.";
pub const BLOCKED_WEB_DISABLED: &str = "Turned off by web_player_enabled = false in config.toml.";
pub const BLOCKED_STREAMING: &str =
    "Online music is turned off by allow_streaming = false in config.toml.";
pub const PER_TAB_NAME: &str =
    "That name belongs to one browser tab and changes with the next one. Add the website instead.";
const BRIDGE_ENTRY_NAME: &str = "Browser extension";

#[derive(Serialize)]
pub struct StatusInfo {
    pub format: u8,
    pub running: bool,
    pub autostart: bool,
    pub config_path: String,
    pub version: &'static str,
}

#[derive(Serialize)]
pub struct PlayersOutput {
    pub format: u8,
    pub players: Vec<PlayerItem>,
    pub config_error: Option<String>,
    pub config_error_line: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetShownResult {
    pub key: String,
    pub id: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddSourceResult {
    pub key: String,
    pub id: String,
    pub created: bool,
    pub already_exists: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AllowAndShowResult {
    pub key: String,
    pub id: String,
    pub added_rule: Option<String>,
    pub message: String,
    /// What `config::undo::undo` takes.
    #[serde(skip)]
    pub undo: Option<String>,
}

#[derive(Serialize)]
pub struct PlayerItem {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub title: Option<String>,
    pub state: Option<&'static str>,
    pub shown: bool,
    pub running: bool,
    pub no_details: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_since_start: Option<bool>,
    pub blocked_reason: Option<&'static str>,
    pub blocked_option: Option<&'static str>,
    /// Why a ticked, playing player is not on Discord.
    pub not_shown_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built_in: Option<bool>,
}

pub fn get_status() -> StatusInfo {
    StatusInfo {
        format: 1,
        running: service::is_running(),
        autostart: autostart::status().enabled(),
        config_path: config_path().display().to_string(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

fn count_player_key_hits(entries: &[ListedPlayer]) -> HashMap<String, usize> {
    let mut hits: HashMap<String, usize> = HashMap::new();
    let mut bridge_keys = HashSet::new();
    for entry in entries
        .iter()
        .filter(|e| !e.is_duplicate && !e.is_suppressed)
    {
        if entry.route == SourceRoute::Native {
            if let Some(last) = entry.player_matches.last() {
                // Every tab of the browser extension is the same source.
                if is_mprisence_web_bridge_bus(&entry.player_bus_name)
                    && !bridge_keys.insert(&last.config_key)
                {
                    continue;
                }
                *hits.entry(last.config_key.clone()).or_default() += 1;
            }
        }
    }
    hits
}

pub fn source_id_for_listed(
    cfg: &Config,
    entries: &[ListedPlayer],
    entry: &ListedPlayer,
) -> String {
    let player_key_hits = count_player_key_hits(entries);
    entry_source_id(cfg, entry, &player_key_hits)
}

pub fn source_id_for_live(
    cfg: &Config,
    identity: &str,
    bus_name: &str,
    url: Option<&str>,
    title: Option<&str>,
) -> String {
    let (resolution, allowed) =
        crate::player::listing::resolve_player(cfg, identity, bus_name, url, title);
    let web_player_match = resolution.web_player_key.as_ref().map(|key| {
        let wp = cfg
            .effective_web_player_configs()
            .remove(key)
            .unwrap_or_default();
        (key.clone(), wp)
    });
    let synthetic = ListedPlayer {
        id: normalize_player_identity(identity),
        player_bus_name: bus_name.to_string(),
        identity: identity.to_string(),
        status: None,
        title: title.map(str::to_string),
        artists: None,
        album: None,
        length: None,
        url: url.map(str::to_string),
        web_player_match,
        player_matches: resolution.player_matches,
        route: resolution.route,
        config: resolution.config,
        allowed,
        is_duplicate: false,
        is_suppressed: false,
    };
    entry_source_id(cfg, &synthetic, &HashMap::new())
}

fn entry_source_id(
    cfg: &Config,
    entry: &ListedPlayer,
    player_key_hits: &HashMap<String, usize>,
) -> String {
    if is_undetected_website(cfg, entry) {
        return website_of(cfg, entry).id;
    }
    match entry.route {
        SourceRoute::WebPlayer => {
            let Some(key) = web_key_for_entry(cfg, entry) else {
                let host = entry
                    .url
                    .as_deref()
                    .and_then(|u| parse_website_host(u).ok())
                    .unwrap_or_else(|| entry.identity.clone());
                return format!("new-web:{host}");
            };
            if is_shared_web_key(cfg, &key) {
                let host = entry
                    .url
                    .as_deref()
                    .and_then(|u| parse_website_host(u).ok())
                    .unwrap_or_else(|| entry.identity.clone());
                format!("new-web:{host}")
            } else {
                format!("web:{key}")
            }
        }
        SourceRoute::UnmatchedWeb => {
            let host = entry
                .url
                .as_deref()
                .and_then(|u| parse_website_host(u).ok())
                .unwrap_or_else(|| entry.identity.clone());
            format!("new-web:{host}")
        }
        SourceRoute::Native => native_item_id(cfg, entry, player_key_hits),
    }
}

/// A browser extension source that stays off Discord while websites are not detected.
/// Its bus name changes with every tab, so it is listed as the website it plays.
fn is_undetected_website(cfg: &Config, entry: &ListedPlayer) -> bool {
    !cfg.web_player_enabled
        && is_mprisence_web_bridge_bus(&entry.player_bus_name)
        && entry
            .player_matches
            .iter()
            .all(|m| is_shared_player_key(cfg, &m.config_key, &HashMap::new()))
        && (!entry.allowed
            || entry.config.ignore
            || entry.config.blocks_streaming(entry.url.as_deref()))
}

struct Website {
    id: String,
    key: Option<String>,
    name: String,
}

fn website_of(cfg: &Config, entry: &ListedPlayer) -> Website {
    let url = entry.url.as_deref();
    if let Some((key, web)) = cfg
        .web_player_entry_for_url(url)
        .filter(|(key, _)| !is_shared_web_key(cfg, key))
    {
        return Website {
            id: format!("web:{key}"),
            name: web.name.unwrap_or_else(|| key.clone()),
            key: Some(key),
        };
    }
    let host = url.and_then(|u| parse_website_host(u).ok());
    let title = entry.title.clone().filter(|t| !t.trim().is_empty());
    Website {
        id: format!("new-web:{}", host.as_deref().unwrap_or("unknown")),
        key: None,
        name: host.or(title).unwrap_or_else(|| "Website".to_string()),
    }
}

fn entry_has_details(entry: &ListedPlayer) -> bool {
    entry.title.as_deref().is_some_and(|t| !t.trim().is_empty())
        || entry
            .artists
            .as_ref()
            .is_some_and(|list| list.iter().any(|a| !a.trim().is_empty()))
        || entry.album.as_deref().is_some_and(|a| !a.trim().is_empty())
}

pub fn list_players(cfg: &Config, entries: &[ListedPlayer]) -> Vec<PlayerItem> {
    let active: Vec<&ListedPlayer> = entries
        .iter()
        .filter(|e| !e.is_duplicate && !e.is_suppressed)
        .collect();

    let player_key_hits = count_player_key_hits(entries);

    let web_configs = cfg.effective_web_player_configs();
    let player_configs = cfg.effective_player_configs();
    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut active_player_keys = HashSet::new();
    let mut active_web_keys = HashSet::new();

    for entry in active {
        let undetected = is_undetected_website(cfg, entry);
        let (blocked_reason, blocked_option) = if undetected {
            (Some(BLOCKED_WEB_DISABLED), Some("web_player_enabled"))
        } else if !entry.allowed {
            (Some(BLOCKED_ALLOWED_PLAYERS), Some("allowed_players"))
        } else if entry.route != SourceRoute::UnmatchedWeb
            && entry.config.blocks_streaming(entry.url.as_deref())
        {
            (Some(BLOCKED_STREAMING), Some("allow_streaming"))
        } else {
            (None, None)
        };
        let shown = !undetected && !entry.config.ignore && entry.allowed;
        let tagged_title = entry.title.clone().filter(|t| !t.trim().is_empty());
        let title = tagged_title.or_else(|| {
            entry
                .url
                .as_deref()
                .and_then(MetadataSource::local_file_name)
        });
        let state = match entry.status {
            Some(PlaybackStatus::Playing) => Some("playing"),
            Some(PlaybackStatus::Paused) => Some("paused"),
            Some(PlaybackStatus::Stopped) => Some("stopped"),
            None => None,
        };

        let no_details = title.is_none() && !entry_has_details(entry);

        let (id, kind, name) = match entry.route {
            _ if undetected => {
                let site = website_of(cfg, entry);
                active_web_keys.extend(site.key);
                (site.id, "website", site.name)
            }
            SourceRoute::WebPlayer => {
                let Some(key) = web_key_for_entry(cfg, entry) else {
                    continue;
                };
                let id = entry_source_id(cfg, entry, &player_key_hits);
                if id.starts_with("web:") {
                    active_web_keys.insert(key.clone());
                }
                let name = entry
                    .config
                    .name
                    .clone()
                    .or_else(|| web_configs.get(&key).and_then(|w| w.name.clone()))
                    .unwrap_or(key);
                (id, "website", name)
            }
            SourceRoute::UnmatchedWeb => {
                let host = entry
                    .url
                    .as_deref()
                    .and_then(|u| parse_website_host(u).ok())
                    .unwrap_or_else(|| entry.identity.clone());
                (format!("new-web:{host}"), "website", host)
            }
            SourceRoute::Native => {
                let name = entry.config.name.clone().unwrap_or_else(|| {
                    if is_mprisence_web_bridge_bus(&entry.player_bus_name) {
                        website_of(cfg, entry).name
                    } else {
                        entry.identity.clone()
                    }
                });
                let id = entry_source_id(cfg, entry, &player_key_hits);
                if let Some(key) = id.strip_prefix("player:") {
                    active_player_keys.insert(key.to_string());
                }
                (id, "player", name)
            }
        };

        if seen_ids.insert(id.clone()) {
            items.push(PlayerItem {
                id,
                name,
                kind,
                title,
                state,
                shown,
                running: true,
                no_details,
                seen_since_start: None,
                blocked_reason,
                blocked_option,
                not_shown_reason: None,
                built_in: None,
            });
        }
    }

    for key in cfg.user_player.keys() {
        if key == "default"
            || active_player_keys.contains(key)
            || is_shared_player_key(cfg, key, &player_key_hits)
        {
            continue;
        }
        let resolved = player_configs.get(key);
        let name = resolved
            .and_then(|c| c.name.clone())
            .unwrap_or_else(|| key.clone());
        let allowed = closed_player_allowed(cfg, key);
        let (blocked_reason, blocked_option) = if !allowed {
            (Some(BLOCKED_ALLOWED_PLAYERS), Some("allowed_players"))
        } else {
            (None, None)
        };
        items.push(PlayerItem {
            id: format!("player:{key}"),
            name,
            kind: "player",
            title: None,
            state: None,
            shown: !resolved.is_some_and(|c| c.ignore) && allowed,
            running: false,
            no_details: false,
            seen_since_start: None,
            blocked_reason,
            blocked_option,
            not_shown_reason: None,
            built_in: None,
        });
    }

    for key in cfg.user_web_player.keys() {
        if key == "default" || active_web_keys.contains(key) || is_shared_web_key(cfg, key) {
            continue;
        }
        let resolved = web_configs.get(key);
        let name = resolved
            .and_then(|c| c.name.clone())
            .unwrap_or_else(|| key.clone());
        let allowed = closed_website_allowed(cfg, key);
        let (blocked_reason, blocked_option) = if !cfg.web_player_enabled {
            (Some(BLOCKED_WEB_DISABLED), Some("web_player_enabled"))
        } else if !allowed {
            (Some(BLOCKED_ALLOWED_PLAYERS), Some("allowed_players"))
        } else {
            (None, None)
        };
        items.push(PlayerItem {
            id: format!("web:{key}"),
            name,
            kind: "website",
            title: None,
            state: None,
            shown: !resolved.is_some_and(|c| c.ignore) && cfg.web_player_enabled && allowed,
            running: false,
            no_details: false,
            seen_since_start: None,
            blocked_reason,
            blocked_option,
            not_shown_reason: None,
            built_in: None,
        });
    }

    items.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    items
}

pub fn list_players_with_builtins(cfg: &Config, entries: &[ListedPlayer]) -> Vec<PlayerItem> {
    list_players_with_builtins_and_seen(cfg, entries, None)
}

pub fn list_players_with_builtins_and_seen(
    cfg: &Config,
    entries: &[ListedPlayer],
    seen_since_start: Option<&HashSet<String>>,
) -> Vec<PlayerItem> {
    let mut items = list_players(cfg, entries);
    let mut present: HashSet<String> = HashSet::new();
    for item in &mut items {
        present.insert(item.id.clone());
        let is_built_in = if let Some(k) = item.id.strip_prefix("player:") {
            cfg.bundled_player.contains_key(k)
        } else if let Some(k) = item.id.strip_prefix("web:") {
            cfg.bundled_web_player.contains_key(k)
        } else {
            false
        };
        item.built_in = Some(is_built_in);
        if let Some(seen) = seen_since_start {
            if !is_built_in && (item.id.starts_with("player:") || item.id.starts_with("web:")) {
                item.seen_since_start = Some(item.running || seen.contains(&item.id));
            }
        }
    }
    let player_configs = cfg.effective_player_configs();
    let web_configs = cfg.effective_web_player_configs();

    let push_builtins = |items: &mut Vec<PlayerItem>, keys: Vec<String>, is_web: bool| {
        for key in keys {
            let id = if is_web {
                format!("web:{key}")
            } else {
                format!("player:{key}")
            };
            if key == "default" || present.contains(&id) {
                continue;
            }
            let (name, ignored, allowed) = if is_web {
                let r = web_configs.get(&key);
                (
                    r.and_then(|c| c.name.clone())
                        .unwrap_or_else(|| key.clone()),
                    r.is_some_and(|c| c.ignore),
                    closed_website_allowed(cfg, &key),
                )
            } else {
                let r = player_configs.get(&key);
                (
                    r.and_then(|c| c.name.clone())
                        .unwrap_or_else(|| key.clone()),
                    r.is_some_and(|c| c.ignore),
                    closed_player_allowed(cfg, &key),
                )
            };
            let (blocked_reason, blocked_option) = if is_web && !cfg.web_player_enabled {
                (Some(BLOCKED_WEB_DISABLED), Some("web_player_enabled"))
            } else if !allowed {
                (Some(BLOCKED_ALLOWED_PLAYERS), Some("allowed_players"))
            } else {
                (None, None)
            };
            items.push(PlayerItem {
                id,
                name,
                kind: if is_web { "website" } else { "player" },
                title: None,
                state: None,
                shown: !ignored && (!is_web || cfg.web_player_enabled) && allowed,
                running: false,
                no_details: false,
                seen_since_start: None,
                blocked_reason,
                blocked_option,
                not_shown_reason: None,
                built_in: Some(true),
            });
        }
    };

    push_builtins(
        &mut items,
        cfg.bundled_player.keys().cloned().collect(),
        false,
    );
    push_builtins(
        &mut items,
        cfg.bundled_web_player.keys().cloned().collect(),
        true,
    );
    items.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    items
}

/// Puts each reason, keyed by id, on the rows the user expects to see on Discord.
pub fn set_not_shown_reasons(items: &mut [PlayerItem], reasons: &HashMap<String, &'static str>) {
    for item in items {
        if item.shown && item.state == Some("playing") && item.blocked_option.is_none() {
            item.not_shown_reason = reasons.get(&item.id).copied();
        }
    }
}

pub fn remove_entry(kind: &str, key: &str) -> Result<Option<String>, String> {
    let source_kind = match kind {
        "player" => SourceKind::Player,
        "website" => SourceKind::Website,
        _ => return Err("Kind must be 'player' or 'website'.".to_string()),
    };
    let norm = normalize_player_identity(key.trim());
    if norm.is_empty() {
        return Err("Specify an entry key.".to_string());
    }
    if norm == "default" {
        return Err("Cannot remove the default entry.".to_string());
    }
    let path = config_path();
    let cfg = load_config_fresh(&path)?;
    let (is_bundled, is_user) = match source_kind {
        SourceKind::Player => (
            cfg.bundled_player.contains_key(&norm),
            cfg.user_player.contains_key(&norm),
        ),
        SourceKind::Website => (
            cfg.bundled_web_player.contains_key(&norm),
            cfg.user_web_player.contains_key(&norm),
        ),
    };
    if is_bundled {
        return Err("Cannot remove a built-in entry; hide it instead.".to_string());
    }
    if !is_user {
        return Err(format!("Could not find user entry '{key}'."));
    }
    crate::config::edit::remove_source_entry(&path, source_kind, &norm)
}

pub fn set_player_enabled(input: &str, enabled: bool) -> Result<String, String> {
    set_player_enabled_with_key(input, enabled).map(|r| r.message)
}

pub fn set_player_enabled_with_key(input: &str, enabled: bool) -> Result<SetShownResult, String> {
    let target_id = input.trim();
    if target_id.is_empty() {
        return Err("Specify a player or website id.".to_string());
    }
    let path = config_path();
    let cfg = load_config_fresh(&path)?;
    let live = discover_players(&cfg).map(|(l, _)| l).unwrap_or_default();
    let resolved_id = resolve_target_id(&cfg, &live, target_id)?;

    if let Some((kind, raw_key)) = resolved_id
        .strip_prefix("player:")
        .map(|k| (SourceKind::Player, k))
        .or_else(|| {
            resolved_id
                .strip_prefix("web:")
                .map(|k| (SourceKind::Website, k))
        })
    {
        let norm = normalize_player_identity(raw_key);
        let exists = match kind {
            SourceKind::Player => {
                cfg.bundled_player.contains_key(&norm) || cfg.user_player.contains_key(&norm)
            }
            SourceKind::Website => {
                cfg.bundled_web_player.contains_key(&norm)
                    || cfg.user_web_player.contains_key(&norm)
            }
        };
        if !exists {
            let label = if kind == SourceKind::Player {
                "player"
            } else {
                "website"
            };
            return Err(format!("Could not find {label} '{raw_key}'."));
        }
        if enabled {
            match kind {
                SourceKind::Player => ensure_player_allowed(&cfg, &live, &norm)?,
                SourceKind::Website => ensure_web_allowed(&cfg, &live, Some(&norm))?,
            }
        }
        set_source_ignore(&path, kind, &norm, !enabled)?;
        let prefix = if kind == SourceKind::Player {
            "player"
        } else {
            "web"
        };
        return Ok(SetShownResult {
            id: format!("{prefix}:{norm}"),
            message: done_word(enabled, &norm),
            key: norm,
        });
    }

    if let Some(pattern) = resolved_id.strip_prefix("new-player:") {
        refuse_per_tab_name(&cfg, pattern)?;
        let (identity, bus) = split_player_pattern(pattern);
        let live_match = live
            .iter()
            .find(|e| new_player_id(&e.identity, &e.player_bus_name) == resolved_id);
        let real_id = live_match.map_or(identity, |e| e.identity.as_str());
        let real_bus = live_match.map_or(bus, |e| e.player_bus_name.as_str());
        let bridge = is_mprisence_web_bridge_bus(real_bus);
        let res = if bridge {
            cfg.resolve_player_config(BRIDGE_CONFIG_KEY, BRIDGE_CONFIG_KEY)
        } else {
            cfg.resolve_player_config(real_id, real_bus)
        };
        let hits = count_player_key_hits(&live);

        if let Some(last) = res
            .matches
            .last()
            .filter(|m| !is_shared_player_key(&cfg, &m.config_key, &hits))
        {
            if enabled {
                ensure_player_allowed(&cfg, &live, &last.config_key)?;
            }
            set_source_ignore(&path, SourceKind::Player, &last.config_key, !enabled)?;
            return Ok(SetShownResult {
                id: format!("player:{}", last.config_key),
                message: done_word(enabled, &last.config_key),
                key: last.config_key.clone(),
            });
        }

        if enabled && !cfg.is_source_allowed(real_id, real_bus, &[], None) {
            return Err(BLOCKED_ALLOWED_PLAYERS.to_string());
        }
        if !enabled && res.config.ignore {
            return Ok(SetShownResult {
                key: String::new(),
                id: resolved_id.clone(),
                message: format!("{pattern} is already hidden."),
            });
        }
        let name = new_entry_name(live_match, pattern);
        let bundled: HashSet<String> = cfg.bundled_player.keys().cloned().collect();
        let slug = add_source_entry(
            &path,
            SourceKind::Player,
            &name,
            pattern,
            !enabled,
            true,
            &bundled,
        )?;
        return Ok(SetShownResult {
            id: format!("player:{slug}"),
            message: done_word(enabled, &slug),
            key: slug,
        });
    }

    if let Some(raw_host) = resolved_id.strip_prefix("new-web:") {
        let host = parse_website_host(raw_host)?;
        if enabled {
            ensure_web_allowed(&cfg, &live, None)?;
        }
        let probe = format!("https://{host}/");
        let existing = cfg
            .matched_web_player_for_url(Some(&probe))
            .filter(|(k, _)| !is_shared_web_key(&cfg, k));
        if let Some((key, _)) = existing {
            if enabled {
                ensure_web_allowed(&cfg, &live, Some(&key))?;
            }
            set_source_ignore(&path, SourceKind::Website, &key, !enabled)?;
            return Ok(SetShownResult {
                id: format!("web:{key}"),
                message: done_word(enabled, &key),
                key,
            });
        }
        let currently_shown = cfg
            .matched_web_player_for_url(Some(&probe))
            .is_some_and(|(_, wp)| !wp.ignore);
        if !enabled && !currently_shown {
            return Ok(SetShownResult {
                key: String::new(),
                id: resolved_id.clone(),
                message: format!("{host} is already hidden."),
            });
        }
        let bundled: HashSet<String> = cfg.bundled_web_player.keys().cloned().collect();
        let slug = add_source_entry(
            &path,
            SourceKind::Website,
            &host,
            &host,
            !enabled,
            false,
            &bundled,
        )?;
        return Ok(SetShownResult {
            id: format!("web:{slug}"),
            message: done_word(enabled, &slug),
            key: slug,
        });
    }

    Err(format!("Could not find player or website '{target_id}'."))
}

pub fn allow_and_show_player(input: &str) -> Result<AllowAndShowResult, String> {
    let target_id = input.trim();
    if target_id.is_empty() {
        return Err("Specify a player or website id.".to_string());
    }
    let path = config_path();
    let cfg = load_config_fresh(&path)?;
    let live = discover_players(&cfg).map(|(l, _)| l).unwrap_or_default();
    let resolved_id = resolve_target_id(&cfg, &live, target_id)?;

    if let Some((kind, raw_key)) = resolved_id
        .strip_prefix("player:")
        .map(|k| (SourceKind::Player, k))
        .or_else(|| {
            resolved_id
                .strip_prefix("web:")
                .map(|k| (SourceKind::Website, k))
        })
    {
        let norm = normalize_player_identity(raw_key);
        let exists = match kind {
            SourceKind::Player => {
                cfg.bundled_player.contains_key(&norm) || cfg.user_player.contains_key(&norm)
            }
            SourceKind::Website => {
                cfg.bundled_web_player.contains_key(&norm)
                    || cfg.user_web_player.contains_key(&norm)
            }
        };
        if !exists {
            let label = if kind == SourceKind::Player {
                "player"
            } else {
                "website"
            };
            return Err(format!("Could not find {label} '{raw_key}'."));
        }
        if kind == SourceKind::Website && !cfg.web_player_enabled {
            return Err(BLOCKED_WEB_DISABLED.to_string());
        }
        let is_blocked = match kind {
            SourceKind::Player => ensure_player_allowed(&cfg, &live, &norm).is_err(),
            SourceKind::Website => ensure_web_allowed(&cfg, &live, Some(&norm)).is_err(),
        };
        let rule = is_blocked.then(|| {
            if kind == SourceKind::Player {
                format!("player:{norm}")
            } else {
                format!("web_player:{norm}")
            }
        });
        let mut changed = norm.clone();
        let (before, after) = edit_config_atomic(&path, |doc| {
            changed = allow_and_show_entry(doc, kind, &norm, rule.as_deref())?;
            Ok(())
        })?;
        let entry = [kind.table_name(), changed.as_str(), "ignore"];
        let written = allow_paths(&entry, rule.is_some());
        let prefix = if kind == SourceKind::Player {
            "player"
        } else {
            "web"
        };
        let message = match &rule {
            Some(r) => format!("Allowed ({r}) and enabled {norm}."),
            None => done_word(true, &norm),
        };
        return Ok(AllowAndShowResult {
            id: format!("{prefix}:{norm}"),
            key: norm,
            added_rule: rule,
            message,
            undo: undo::record(&before, &after, &written),
        });
    }

    if let Some(pattern) = resolved_id.strip_prefix("new-player:") {
        refuse_per_tab_name(&cfg, pattern)?;
        let (identity, bus) = split_player_pattern(pattern);
        let live_match = live
            .iter()
            .find(|e| new_player_id(&e.identity, &e.player_bus_name) == resolved_id);
        let real_id = live_match.map_or(identity, |e| e.identity.as_str());
        let real_bus = live_match.map_or(bus, |e| e.player_bus_name.as_str());
        let name = new_entry_name(live_match, pattern);
        let bundled: HashSet<String> = cfg.bundled_player.keys().cloned().collect();
        let needs_rule = !cfg.is_source_allowed(real_id, real_bus, &[], None);
        let mut slug = String::new();
        let mut added_rule = None;
        let (before, after) = edit_config_atomic(&path, |doc| {
            let s = insert_source_entry(
                doc,
                SourceKind::Player,
                &name,
                pattern,
                false,
                true,
                None,
                None,
                &bundled,
            )?;
            let rule = needs_rule.then(|| format!("player:{s}"));
            allow_and_show_entry(doc, SourceKind::Player, &s, rule.as_deref())?;
            slug = s;
            added_rule = rule;
            Ok(())
        })?;
        let message = match &added_rule {
            Some(r) => format!("Allowed ({r}) and enabled {slug}."),
            None => done_word(true, &slug),
        };
        let entry = [SourceKind::Player.table_name(), slug.as_str()];
        let written = allow_paths(&entry, added_rule.is_some());
        return Ok(AllowAndShowResult {
            id: format!("player:{slug}"),
            key: slug,
            added_rule,
            message,
            undo: undo::record(&before, &after, &written),
        });
    }

    if let Some(raw_host) = resolved_id.strip_prefix("new-web:") {
        let host = parse_website_host(raw_host)?;
        if !cfg.web_player_enabled {
            return Err(BLOCKED_WEB_DISABLED.to_string());
        }
        let bundled: HashSet<String> = cfg.bundled_web_player.keys().cloned().collect();
        let needs_rule =
            !cfg.allowed_players.is_empty() && !cfg.is_source_allowed("", "", &[], None);
        let mut slug = String::new();
        let mut added_rule = None;
        let (before, after) = edit_config_atomic(&path, |doc| {
            let s = insert_source_entry(
                doc,
                SourceKind::Website,
                &host,
                &host,
                false,
                false,
                None,
                None,
                &bundled,
            )?;
            let rule = needs_rule.then(|| format!("web_player:{s}"));
            allow_and_show_entry(doc, SourceKind::Website, &s, rule.as_deref())?;
            slug = s;
            added_rule = rule;
            Ok(())
        })?;
        let message = match &added_rule {
            Some(r) => format!("Allowed ({r}) and enabled {slug}."),
            None => done_word(true, &slug),
        };
        let entry = [SourceKind::Website.table_name(), slug.as_str()];
        let written = allow_paths(&entry, added_rule.is_some());
        return Ok(AllowAndShowResult {
            id: format!("web:{slug}"),
            key: slug,
            added_rule,
            message,
            undo: undo::record(&before, &after, &written),
        });
    }

    Err(format!("Could not find player or website '{target_id}'."))
}

/// What `allow_and_show` wrote, so undo can tell whether it was changed since.
fn allow_paths(entry: &[&str], added_rule: bool) -> Vec<Vec<String>> {
    let entry = entry.iter().map(|k| k.to_string()).collect();
    let rule = added_rule.then(|| vec!["allowed_players".to_string()]);
    std::iter::once(entry).chain(rule).collect()
}

pub fn add_source(
    raw_name: &str,
    player: Option<&str>,
    website: Option<&str>,
) -> Result<String, String> {
    let result = add_source_with_details(raw_name, player, website, None, None)?;
    if result.already_exists {
        let path = config_path();
        let cfg = load_config_fresh(&path)?;
        let live = discover_players(&cfg).map(|(l, _)| l).unwrap_or_default();
        if player.is_some() {
            ensure_player_allowed(&cfg, &live, &result.key)?;
            set_source_ignore(&path, SourceKind::Player, &result.key, false)?;
            return Ok(format!("{} already exists; turned it on.", result.key));
        }
        let host = website
            .map(parse_website_host)
            .transpose()?
            .unwrap_or_default();
        ensure_web_allowed(&cfg, &live, Some(&result.key))?;
        set_source_ignore(&path, SourceKind::Website, &result.key, false)?;
        return Ok(format!(
            "{} already matches {host}; turned it on.",
            result.key
        ));
    }
    if let Some(raw_website) = website {
        let host = parse_website_host(raw_website)?;
        let path = config_path();
        let cfg = load_config_fresh(&path)?;
        let live = discover_players(&cfg).map(|(l, _)| l).unwrap_or_default();
        let site_seen = live.iter().any(|e| {
            e.url
                .as_deref()
                .and_then(|u| parse_website_host(u).ok())
                .is_some_and(|h| h == host)
        });
        if !site_seen {
            return Ok(format!(
                "{}\nMost websites also need the browser extension with \"Other websites\" turned on.",
                result.message
            ));
        }
    }
    Ok(result.message)
}

pub fn add_source_with_details(
    raw_name: &str,
    player: Option<&str>,
    website: Option<&str>,
    icon: Option<&str>,
    app_id: Option<&str>,
) -> Result<AddSourceResult, String> {
    let name = raw_name.trim();
    validate_name(name).map_err(|_| "Enter a name.".to_string())?;
    let icon = icon.map(str::trim).filter(|s| !s.is_empty());
    let app_id = app_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(icon_val) = icon {
        validate_icon(icon_val)?;
    }
    if let Some(app_id_val) = app_id {
        validate_app_id(app_id_val)?;
    }

    let path = config_path();
    let cfg = load_config_fresh(&path)?;

    if let Some(raw_player) = player {
        let target = raw_player.trim();
        if target.is_empty() {
            return Err("Enter a player name.".to_string());
        }
        refuse_per_tab_name(&cfg, target)?;
        let norm = normalize_player_identity(target);
        let no_hits = HashMap::new();
        let existing = cfg
            .resolve_player_config(target, target)
            .matches
            .last()
            .filter(|m| !is_shared_player_key(&cfg, &m.config_key, &no_hits))
            .map(|m| m.config_key.clone())
            .or_else(|| {
                (!is_shared_player_key(&cfg, &norm, &no_hits)
                    && (cfg.bundled_player.contains_key(&norm)
                        || cfg.user_player.contains_key(&norm)))
                .then_some(norm)
            });
        if let Some(key) = existing {
            return Ok(AddSourceResult {
                id: format!("player:{key}"),
                message: format!("{key} already exists (player:{key})."),
                key,
                created: false,
                already_exists: true,
            });
        }
        let bundled: HashSet<String> = cfg.bundled_player.keys().cloned().collect();
        let slug = add_source_entry_with_details(
            &path,
            SourceKind::Player,
            name,
            target,
            false,
            true,
            icon,
            app_id,
            &bundled,
        )?;
        return Ok(AddSourceResult {
            id: format!("player:{slug}"),
            message: format!("Added {name} ({slug})."),
            key: slug,
            created: true,
            already_exists: false,
        });
    }

    if let Some(raw_website) = website {
        let host = parse_website_host(raw_website)?;
        let probe = format!("https://{host}/");
        if let Some((key, _)) = cfg
            .matched_web_player_for_url(Some(&probe))
            .filter(|(k, _)| !is_shared_web_key(&cfg, k))
        {
            return Ok(AddSourceResult {
                id: format!("web:{key}"),
                message: format!("{key} already matches {host} (web:{key})."),
                key,
                created: false,
                already_exists: true,
            });
        }
        let bundled: HashSet<String> = cfg.bundled_web_player.keys().cloned().collect();
        let slug = add_source_entry_with_details(
            &path,
            SourceKind::Website,
            name,
            &host,
            false,
            false,
            icon,
            app_id,
            &bundled,
        )?;
        return Ok(AddSourceResult {
            id: format!("web:{slug}"),
            message: format!("Added {name} ({slug})."),
            key: slug,
            created: true,
            already_exists: false,
        });
    }

    Err("Specify --player or --website.".to_string())
}

fn refuse_per_tab_name(cfg: &Config, pattern: &str) -> Result<(), String> {
    let (_, name) = parse_match_target(pattern.trim());
    let name = normalize_player_identity(name);
    let name = name
        .strip_prefix("org.mpris.mediaplayer2.")
        .unwrap_or(&name);
    let per_tab = name.starts_with(&format!("{BRIDGE_CONFIG_KEY}."))
        && !is_wildcard_pattern(name)
        && !is_regex_pattern(name);
    match (per_tab, cfg.web_player_enabled) {
        (false, _) => Ok(()),
        (true, false) => Err(BLOCKED_WEB_DISABLED.to_string()),
        (true, true) => Err(PER_TAB_NAME.to_string()),
    }
}

fn new_entry_name(live: Option<&ListedPlayer>, pattern: &str) -> String {
    match live {
        Some(e) if is_mprisence_web_bridge_bus(&e.player_bus_name) => BRIDGE_ENTRY_NAME.to_string(),
        Some(e) => e.identity.clone(),
        None if pattern.ends_with(BRIDGE_CONFIG_KEY) => BRIDGE_ENTRY_NAME.to_string(),
        None => pattern
            .split_once(':')
            .map_or(pattern, |(_, v)| v)
            .to_string(),
    }
}

fn done_word(enabled: bool, label: &str) -> String {
    if enabled {
        format!("Enabled {label}.")
    } else {
        format!("Disabled {label}.")
    }
}

fn allowed_players_only_scoped_keys(cfg: &Config) -> bool {
    cfg.allowed_players
        .iter()
        .all(|p| p.starts_with("player:") || p.starts_with("web_player:"))
}

/// What a browser may call itself or its bus.
const BROWSERS: &[&str] = &[
    "firefox",
    "mozilla_firefox",
    "librewolf",
    "floorp",
    "waterfox",
    "zen",
    "chromium",
    "helium",
    "chrome",
    "google-chrome",
    "google_chrome",
    "brave",
    "vivaldi",
    "edge",
    "microsoft-edge",
    "microsoft_edge",
    "opera",
    "plasma-browser-integration",
];

/// Whether `allowed_players` lets through a website that is not open, in any browser it
/// could play in or as a tab the browser extension publishes under the site's name.
fn closed_website_allowed(cfg: &Config, key: &str) -> bool {
    let allowed = |identity: &str, bus: &str, resolved_as: &str| {
        let keys: Vec<String> = cfg
            .resolve_player_config(resolved_as, resolved_as)
            .matches
            .into_iter()
            .map(|m| m.config_key)
            .collect();
        cfg.is_source_allowed(identity, bus, &keys, Some(key))
    };
    let site = cfg
        .effective_web_player_configs()
        .get(key)
        .and_then(|c| c.name.clone())
        .unwrap_or_else(|| key.to_string());
    let tab = format!("{BRIDGE_CONFIG_KEY}.web.{key}.p0");
    BROWSERS
        .iter()
        .any(|browser| allowed(browser, browser, browser))
        || allowed(&site, &tab, BRIDGE_CONFIG_KEY)
}

/// Whether `allowed_players` lets through a player that is not open, going by its key and
/// match patterns. A player is not called blocked when those leave its names unknown:
/// a rule and one of its patterns are both wildcards or regular expressions, or a rule
/// asks for an `identity:` or `bus:` name that none of its patterns gives.
fn closed_player_allowed(cfg: &Config, key: &str) -> bool {
    let keys = [key.to_string()];
    if cfg.is_source_allowed("", "", &keys, None) {
        return true;
    }
    let mut unknown_names = false;
    let mut named = Vec::new();
    let patterns = cfg
        .merged_player
        .get(key)
        .map(|layer| layer.effective_patterns())
        .unwrap_or_default();
    for pattern in std::iter::once(key).chain(patterns) {
        let (target, name) = parse_match_target(pattern);
        if is_wildcard_pattern(name) || is_regex_pattern(name) {
            // A name can be tried against the pattern, two patterns cannot be compared.
            for rule in &cfg.allowed_players {
                let (_, rule) = parse_match_target(rule);
                if rule.starts_with("player:") || rule.starts_with("web_player:") {
                    continue;
                }
                if is_wildcard_pattern(rule) || is_regex_pattern(rule) {
                    unknown_names = true;
                } else if matches_normalized_pattern(name, &normalize_player_identity(rule)) {
                    return true;
                }
            }
            continue;
        }
        named.extend(target);
        let identity = if target == Some(PlayerMatchTarget::Bus) {
            ""
        } else {
            name
        };
        let bus = if target == Some(PlayerMatchTarget::Identity) {
            ""
        } else {
            name
        };
        if cfg.is_source_allowed(identity, bus, &keys, None) {
            return true;
        }
    }
    unknown_names |= cfg.allowed_players.iter().any(|rule| {
        parse_match_target(rule)
            .0
            .is_some_and(|t| !named.contains(&t))
    });
    unknown_names && !allowed_players_only_scoped_keys(cfg)
}

fn ensure_player_allowed(cfg: &Config, live: &[ListedPlayer], key: &str) -> Result<(), String> {
    if cfg.allowed_players.is_empty() {
        return Ok(());
    }
    if let Some(entry) = live
        .iter()
        .find(|e| e.player_matches.iter().any(|m| m.config_key == key))
    {
        return if entry.allowed {
            Ok(())
        } else {
            Err(BLOCKED_ALLOWED_PLAYERS.to_string())
        };
    }
    if !closed_player_allowed(cfg, key) {
        return Err(BLOCKED_ALLOWED_PLAYERS.to_string());
    }
    Ok(())
}

fn ensure_web_allowed(
    cfg: &Config,
    live: &[ListedPlayer],
    key: Option<&str>,
) -> Result<(), String> {
    if !cfg.web_player_enabled {
        return Err(BLOCKED_WEB_DISABLED.to_string());
    }
    if cfg.allowed_players.is_empty() {
        return Ok(());
    }
    if let Some(k) = key {
        if let Some(entry) = live
            .iter()
            .find(|e| web_key_for_entry(cfg, e).as_deref() == Some(k))
        {
            return if entry.allowed {
                Ok(())
            } else {
                Err(BLOCKED_ALLOWED_PLAYERS.to_string())
            };
        }
        if !closed_website_allowed(cfg, k) {
            return Err(BLOCKED_ALLOWED_PLAYERS.to_string());
        }
    }
    Ok(())
}

fn is_shared_pattern(raw: &str) -> bool {
    let body = raw
        .strip_prefix("identity:")
        .or_else(|| raw.strip_prefix("bus:"))
        .unwrap_or(raw);
    if is_proxy_bus_name(body)
        || (!body.is_empty() && body.contains('*') && body.chars().all(|c| matches!(c, '*' | '?')))
    {
        return true;
    }
    let Some(re) = body
        .strip_prefix("re:")
        .or_else(|| body.strip_prefix('/').and_then(|s| s.strip_suffix('/')))
    else {
        return false;
    };
    let mut s = re.trim();
    while let Some(inner) = s
        .strip_prefix('^')
        .or_else(|| s.strip_suffix('$'))
        .or_else(|| s.strip_prefix("(?:").and_then(|t| t.strip_suffix(')')))
        .or_else(|| s.strip_prefix('(').and_then(|t| t.strip_suffix(')')))
    {
        s = inner;
    }
    matches!(s, "" | ".*" | ".+" | ".*?" | ".+?")
}

fn is_shared_player_key(cfg: &Config, key: &str, hits: &HashMap<String, usize>) -> bool {
    hits.get(key).copied().unwrap_or(0) > 1
        || is_shared_pattern(key)
        || cfg
            .merged_player
            .get(key)
            .is_some_and(|l| l.effective_patterns().into_iter().any(is_shared_pattern))
}

fn is_shared_web_key(cfg: &Config, key: &str) -> bool {
    is_shared_pattern(key)
        || cfg
            .merged_web_player
            .get(key)
            .is_some_and(|l| l.effective_patterns().into_iter().any(is_shared_pattern))
}

fn bundled_key_wins(cfg: &Config, identity: &str, bus: &str, bundled_key: &str) -> bool {
    let mut trial = cfg.clone();
    trial
        .user_player
        .entry(bundled_key.to_string())
        .or_default()
        .ignore = Some(true);
    trial.rebuild_merged_player();
    trial.precompile_patterns();
    trial
        .resolve_player_config(identity, bus)
        .matches
        .last()
        .is_some_and(|m| m.config_key == bundled_key)
}

fn native_item_id(
    cfg: &Config,
    entry: &ListedPlayer,
    player_key_hits: &HashMap<String, usize>,
) -> String {
    let shared = |key: &str| is_shared_player_key(cfg, key, player_key_hits);
    if let Some(last) = entry.player_matches.last() {
        if !shared(&last.config_key) {
            return format!("player:{}", last.config_key);
        }
        if let Some(bundled) = entry.player_matches.iter().rev().find(|m| {
            cfg.bundled_player.contains_key(&m.config_key)
                && !shared(&m.config_key)
                && bundled_key_wins(cfg, &entry.identity, &entry.player_bus_name, &m.config_key)
        }) {
            return format!("player:{}", bundled.config_key);
        }
    }
    new_player_id(&entry.identity, &entry.player_bus_name)
}

fn new_player_id(identity: &str, bus_name: &str) -> String {
    if is_mprisence_web_bridge_bus(bus_name) {
        format!("new-player:bus:{BRIDGE_CONFIG_KEY}")
    } else if is_proxy_bus_name(bus_name) {
        format!(
            "new-player:identity:{}",
            normalize_player_identity(identity)
        )
    } else {
        format!("new-player:bus:{}", normalize_player_identity(bus_name))
    }
}

fn split_player_pattern(pattern: &str) -> (&str, &str) {
    if let Some(val) = pattern.strip_prefix("identity:") {
        (val, "")
    } else if let Some(val) = pattern.strip_prefix("bus:") {
        ("", val)
    } else {
        (pattern, pattern)
    }
}

fn web_key_for_entry(cfg: &Config, entry: &ListedPlayer) -> Option<String> {
    entry
        .web_player_match
        .as_ref()
        .map(|(k, _)| k.clone())
        .or_else(|| {
            entry
                .url
                .as_deref()
                .and_then(|u| cfg.matched_web_player_for_url(Some(u)))
                .map(|(k, _)| k)
        })
        .or_else(|| {
            cfg.matched_web_player_for_title(entry.title.as_deref())
                .map(|(k, _, _)| k)
        })
}

fn resolve_target_id(cfg: &Config, live: &[ListedPlayer], input: &str) -> Result<String, String> {
    if ["player:", "web:", "new-player:", "new-web:"]
        .iter()
        .any(|p| input.starts_with(p))
    {
        return Ok(input.to_string());
    }
    let norm = normalize_player_identity(input);
    let items = list_players(cfg, live);
    if let Some(found) = items.into_iter().find(|item| {
        normalize_player_identity(&item.name) == norm
            || item.id.split_once(':').is_some_and(|(_, k)| k == norm)
    }) {
        return Ok(found.id);
    }
    if cfg.bundled_player.contains_key(&norm) || cfg.user_player.contains_key(&norm) {
        return Ok(format!("player:{norm}"));
    }
    if cfg.bundled_web_player.contains_key(&norm) || cfg.user_web_player.contains_key(&norm) {
        return Ok(format!("web:{norm}"));
    }
    Err(format!("Could not find player or website '{input}'."))
}

#[cfg(test)]
mod tests {
    use super::is_shared_pattern;

    #[test]
    fn a_closed_player_is_blocked_by_what_its_settings_say() {
        let mut cfg = crate::config::load_default_config().unwrap();
        cfg.precompile_patterns();
        let mut blocked = |allowed: &str, id: &str| {
            cfg.allowed_players = vec![allowed.to_string()];
            super::list_players_with_builtins(&cfg, &[])
                .into_iter()
                .find(|item| item.id == id)
                .unwrap()
                .blocked_option
                .is_some()
        };

        assert!(!blocked("vlc", "player:vlc"));
        assert!(blocked("vlc", "player:amberol"));
        assert!(!blocked("VLC Media Player", "player:vlc"));
        // Amberol's settings do not say what it calls itself or its bus.
        assert!(!blocked("identity:vlc*", "player:amberol"));
        assert!(!blocked("bus:vlc", "player:amberol"));
        assert!(!blocked("*amber*", "player:amberol"));
        assert!(blocked("*amber*", "player:vlc"));
        assert!(!blocked("re:^vlc_.*", "player:vlc"));
        assert!(blocked("re:^vlc_.*", "player:amberol"));

        // Its own pattern is a wildcard, so only another pattern could overlap it.
        assert!(blocked("vlc", "player:youtube_music"));
        assert!(blocked("player:vlc", "player:youtube_music"));
        assert!(!blocked("my_youtube_music", "player:youtube_music"));
        assert!(!blocked("*music*", "player:youtube_music"));

        // A website is let through by its name or by a browser it could play in.
        assert!(blocked("vlc", "web:soundcloud"));
        assert!(blocked("player:vlc", "web:soundcloud"));
        assert!(blocked("*mpv*", "web:soundcloud"));
        assert!(!blocked("web_player:soundcloud", "web:soundcloud"));
        assert!(!blocked("Mozilla Firefox", "web:soundcloud"));
        assert!(!blocked("Helium", "web:soundcloud"));
        assert!(!blocked("bus:chrom*", "web:soundcloud"));
        assert!(!blocked("bus:mprisence_web.*", "web:soundcloud"));
        assert!(!blocked("SoundCloud", "web:soundcloud"));

        // `players list` leaves out the built-in ones and reads the added ones the same way.
        cfg.allowed_players = vec!["vlc".to_string()];
        cfg.user_web_player
            .insert("nts".to_string(), Default::default());
        let listed = super::list_players(&cfg, &[]);
        assert_eq!(listed[0].blocked_option, Some("allowed_players"));
        assert!(!listed[0].shown);
    }

    #[test]
    fn a_closed_website_agrees_with_the_same_site_open_in_a_browser() {
        for (allowed, entry, expected) in [
            ("player:firefox", None, false),
            ("player:firefox", Some("firefox"), true),
            ("player:my_browser", None, false),
            ("player:my_browser", Some("my_browser"), true),
            ("Mozilla Firefox", None, true),
            ("bus:firefox", None, true),
            ("vlc", None, false),
        ] {
            let mut cfg = crate::config::load_default_config().unwrap();
            cfg.allowed_players = vec![allowed.to_string()];
            if let Some(entry) = entry {
                let layer = crate::config::schema::PlayerConfigLayer {
                    match_patterns: Some(vec!["firefox".to_string()]),
                    ..Default::default()
                };
                cfg.user_player.insert(entry.to_string(), layer);
                cfg.rebuild_merged_player();
            }
            cfg.precompile_patterns();
            let (_, open) = crate::player::listing::resolve_player(
                &cfg,
                "Mozilla Firefox",
                "firefox",
                Some("https://soundcloud.com/a/b"),
                None,
            );
            let closed = super::list_players_with_builtins(&cfg, &[])
                .into_iter()
                .find(|item| item.id == "web:soundcloud")
                .unwrap();
            assert_eq!(open, expected, "open {allowed} {entry:?}");
            assert_eq!(
                closed.blocked_option.is_none(),
                expected,
                "{allowed} {entry:?}"
            );
        }
    }

    fn bridge_tab(cfg: &super::Config, bus: &str, url: &str) -> super::ListedPlayer {
        let title = Some("Off Song".to_string());
        let (resolution, allowed) =
            crate::player::listing::resolve_player(cfg, "Chromium", bus, Some(url), None);
        super::ListedPlayer {
            id: "chromium".to_string(),
            player_bus_name: bus.to_string(),
            identity: "Chromium".to_string(),
            status: Some(super::PlaybackStatus::Playing),
            title,
            artists: None,
            album: None,
            length: None,
            url: Some(url.to_string()),
            web_player_match: None,
            player_matches: resolution.player_matches,
            route: resolution.route,
            config: resolution.config,
            allowed,
            is_duplicate: false,
            is_suppressed: false,
        }
    }

    struct ConfigFile(std::path::PathBuf);

    impl ConfigFile {
        fn new(text: &str) -> Self {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("mprisence-players-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("config.toml");
            std::fs::write(&path, text).unwrap();
            Self(path)
        }

        fn load(&self) -> super::Config {
            super::load_config_fresh(&self.0).unwrap()
        }
    }

    impl Drop for ConfigFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn config(text: &str) -> super::Config {
        ConfigFile::new(text).load()
    }

    const TAB: &str = "mprisence_web.generic.pc09ba7e225a51516";
    const OTHER_TAB: &str = "mprisence_web.generic.p000000000000001";

    #[test]
    fn an_extension_tab_is_a_blocked_website_while_websites_are_off() {
        let cfg = config("web_player_enabled = false\n");
        let tabs = [
            bridge_tab(&cfg, TAB, "https://www.radio.test/live"),
            bridge_tab(&cfg, OTHER_TAB, "https://radio.test/other"),
        ];
        let items = super::list_players(&cfg, &tabs);
        assert_eq!(items.len(), 1);
        let row = &items[0];
        assert_eq!(
            (row.id.as_str(), row.name.as_str(), row.kind),
            ("new-web:radio.test", "radio.test", "website")
        );
        assert_eq!(row.blocked_option, Some("web_player_enabled"));
        assert!(!row.shown);
        assert_eq!(
            super::source_id_for_live(&cfg, "Chromium", TAB, tabs[0].url.as_deref(), None),
            row.id
        );
    }

    #[test]
    fn a_known_site_keeps_its_one_row_while_websites_are_off() {
        let cfg = config("web_player_enabled = false\n[web_player.soundcloud]\nignore = false\n");
        let tab = bridge_tab(&cfg, TAB, "https://soundcloud.com/forss/flickermood");
        let items = super::list_players(&cfg, &[tab]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "web:soundcloud");
        assert_eq!(items[0].name, "SoundCloud");
        assert_eq!(items[0].blocked_option, Some("web_player_enabled"));
        assert!(items[0].running);
    }

    #[test]
    fn a_tab_that_reaches_discord_anyway_keeps_a_name_every_tab_matches() {
        let cfg = config("web_player_enabled = false\n[player.default]\nignore_unmatched = false\nallow_streaming = true\n");
        let tabs = [
            bridge_tab(&cfg, TAB, "https://radio.test/live"),
            bridge_tab(&cfg, OTHER_TAB, "https://radio.test/other"),
        ];
        let items = super::list_players(&cfg, &tabs);
        assert_eq!(items[0].id, "new-player:bus:mprisence_web");
        assert_eq!(items[0].name, "radio.test");
        assert_eq!(items[0].blocked_option, None);
        assert!(items[0].shown);
    }

    #[test]
    fn an_entry_for_the_extension_covers_every_tab() {
        let cfg = config(
            "web_player_enabled = false\n[player.browser_extension]\nname = \"Browser extension\"\n\
             match_patterns = [\"bus:mprisence_web\"]\nallow_streaming = true\n",
        );
        let tabs = [
            bridge_tab(&cfg, TAB, "https://radio.test/live"),
            bridge_tab(&cfg, OTHER_TAB, "https://other.test/"),
        ];
        let items = super::list_players(&cfg, &tabs);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "player:browser_extension");
    }

    #[test]
    fn a_per_tab_bus_name_is_never_written() {
        for off in [true, false] {
            let cfg = config(&format!("web_player_enabled = {}\n", !off));
            let expected = if off {
                super::BLOCKED_WEB_DISABLED
            } else {
                super::PER_TAB_NAME
            };
            for name in [
                TAB.to_string(),
                format!("bus:{TAB}"),
                format!("org.mpris.MediaPlayer2.{TAB}"),
            ] {
                assert_eq!(
                    super::refuse_per_tab_name(&cfg, &name),
                    Err(expected.to_string()),
                    "{name}"
                );
            }
            for name in ["bus:mprisence_web", "mprisence_web.youtube.*", "vlc"] {
                assert_eq!(super::refuse_per_tab_name(&cfg, name), Ok(()), "{name}");
            }
        }
    }

    #[test]
    fn dead_per_tab_entries_still_load_and_can_be_removed() {
        let entry = |key: &str, tab: &str| {
            format!(
                "[player.{key}]\nmatch_patterns = [\"bus:{tab}\"]\nname = \"Chromium\"\n\
                 ignore = false\nallow_streaming = true\n"
            )
        };
        let text = format!(
            "web_player_enabled = false\n{}{}",
            entry("chromium", TAB),
            entry("chromium_2", OTHER_TAB)
        );
        let file = ConfigFile::new(&text);
        let (path, cfg) = (&file.0, file.load());
        let items = super::list_players(&cfg, &[]);
        assert!(items.iter().any(|i| i.id == "player:chromium_2"));
        for key in ["chromium", "chromium_2"] {
            crate::config::edit::remove_source_entry(path, super::SourceKind::Player, key).unwrap();
        }
        assert!(file.load().user_player.is_empty());
    }

    #[test]
    fn reports_no_details_and_seen_since_start() {
        use super::{HashMap, HashSet, ListedPlayer, SourceRoute};
        use crate::config::load_default_config;
        use crate::config::schema::{
            PlayerConfig, PlayerConfigLayer, PlayerConfigMatch, PlayerMatchTarget,
        };

        let mut cfg = load_default_config().unwrap();
        cfg.user_player.insert(
            "my_unseen_app".to_string(),
            PlayerConfigLayer {
                name: Some("Unseen App".to_string()),
                ..Default::default()
            },
        );
        cfg.user_player.insert(
            "my_seen_app".to_string(),
            PlayerConfigLayer {
                name: Some("Seen App".to_string()),
                ..Default::default()
            },
        );
        cfg.rebuild_merged_player();
        cfg.precompile_patterns();

        let empty_live = vec![ListedPlayer {
            id: "vlc".to_string(),
            player_bus_name: "vlc".to_string(),
            identity: "VLC Media Player".to_string(),
            status: None,
            title: None,
            artists: None,
            album: None,
            length: None,
            url: None,
            web_player_match: None,
            player_matches: vec![PlayerConfigMatch {
                config_key: "vlc".to_string(),
                target: PlayerMatchTarget::Any,
                pattern: "vlc".to_string(),
                matched_value: "vlc".to_string(),
                legacy: false,
            }],
            route: SourceRoute::Native,
            config: PlayerConfig::default(),
            allowed: true,
            is_duplicate: false,
            is_suppressed: false,
        }];
        let mut seen = HashSet::new();
        seen.insert("player:my_seen_app".to_string());
        let items = super::list_players_with_builtins_and_seen(&cfg, &empty_live, Some(&seen));
        let by_id: HashMap<_, _> = items.into_iter().map(|i| (i.id.clone(), i)).collect();
        assert!(by_id["player:vlc"].no_details);
        assert_eq!(by_id["player:vlc"].seen_since_start, None);
        assert_eq!(by_id["player:my_unseen_app"].seen_since_start, Some(false));
        assert_eq!(by_id["player:my_seen_app"].seen_since_start, Some(true));
    }

    #[test]
    fn a_reason_is_only_put_on_a_ticked_playing_row_without_a_block() {
        let cfg = crate::config::load_default_config().unwrap();
        let mut items = super::list_players_with_builtins(&cfg, &[]);
        items.truncate(4);
        let reasons: std::collections::HashMap<_, _> =
            items.iter().map(|i| (i.id.clone(), "stalled")).collect();
        for item in &mut items {
            item.shown = true;
            item.state = Some("playing");
            item.blocked_option = None;
        }
        items[1].shown = false;
        items[2].state = Some("paused");
        items[3].blocked_option = Some("allow_streaming");
        super::set_not_shown_reasons(&mut items, &reasons);
        let set: Vec<_> = items.iter().map(|i| i.not_shown_reason).collect();
        assert_eq!(set, [Some("stalled"), None, None, None]);
    }

    #[test]
    fn streaming_is_reported_only_for_a_web_address_that_is_turned_off() {
        use super::{ListedPlayer, SourceRoute};
        use crate::config::load_default_config;
        use crate::config::schema::PlayerConfig;

        let cfg = load_default_config().unwrap();
        let blocked = |allow_streaming: bool, url: &str| {
            let entry = ListedPlayer {
                id: "my_app".to_string(),
                player_bus_name: "my_app".to_string(),
                identity: "My App".to_string(),
                status: None,
                title: None,
                artists: None,
                album: None,
                length: None,
                url: Some(url.to_string()),
                web_player_match: None,
                player_matches: vec![],
                route: SourceRoute::Native,
                config: PlayerConfig {
                    allow_streaming,
                    ..PlayerConfig::default()
                },
                allowed: true,
                is_duplicate: false,
                is_suppressed: false,
            };
            super::list_players(&cfg, &[entry])
                .into_iter()
                .find(|item| item.running)
                .unwrap()
                .blocked_option
        };

        let web = "https://open.spotify.com/track/1";
        assert_eq!(blocked(false, web), Some("allow_streaming"));
        assert_eq!(blocked(true, web), None);
        assert_eq!(blocked(false, "file:///music/a.flac"), None);
    }

    #[test]
    fn source_id_for_live_resolves_title_matched_website() {
        use crate::config::load_default_config;

        let cfg = load_default_config().unwrap();
        let id = super::source_id_for_live(
            &cfg,
            "Chromium",
            "chromium",
            None,
            Some("My Song | YouTube Music"),
        );
        assert_eq!(id, "web:youtube_music");
    }

    #[test]
    fn shared_pattern_only_matches_catch_alls() {
        for p in [
            "*",
            "**",
            "?*",
            "identity:*",
            "bus:*",
            "re:.*",
            "re:^.*$",
            "identity:re:.+",
            "bus:/^.*$/",
            "re:(?:.*)",
            "playerctld",
            "bus:playerctld",
        ] {
            assert!(is_shared_pattern(p), "expected shared: {p}");
        }
        for p in [
            "vlc",
            "*youtube_music*",
            "identity:re:.*mpdris2.*",
            "bus:*mpdris2*",
            "re:^foo.*bar$",
            "*.example.com",
        ] {
            assert!(!is_shared_pattern(p), "expected specific: {p}");
        }
    }
}
