use serde::Serialize;

use crate::{
    config::schema::{
        is_regex_pattern, is_wildcard_pattern, matches_normalized_pattern, parse_match_target,
        url_host_for_match, validate_pattern, web_pattern_score, Config, PlayerMatchTarget,
        SourceRoute,
    },
    player::listing::ListedPlayer,
    players,
    utils::normalize_player_identity,
};

#[derive(Debug, Clone, Serialize)]
pub struct PatternMatchItem {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub matched_on: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatternTestOutput {
    pub format: u8,
    pub valid: bool,
    pub mode: &'static str,
    pub error: Option<String>,
    pub matches: Vec<PatternMatchItem>,
}

pub fn pattern_mode(pattern: &str) -> &'static str {
    let trimmed = pattern.trim();
    let body = trimmed
        .strip_prefix("identity:")
        .or_else(|| trimmed.strip_prefix("bus:"))
        .or_else(|| trimmed.strip_prefix("player:"))
        .or_else(|| trimmed.strip_prefix("web_player:"))
        .unwrap_or(trimmed);
    if is_regex_pattern(body) {
        "regex"
    } else if is_wildcard_pattern(body) {
        "wildcard"
    } else {
        "plain"
    }
}

pub fn test_pattern(
    cfg: &Config,
    live: &[ListedPlayer],
    kind: &str,
    pattern: &str,
) -> Result<PatternTestOutput, String> {
    let kind_norm = kind.trim();
    if !matches!(kind_norm, "player" | "website" | "allowed_players") {
        return Err("Kind must be 'player', 'website', or 'allowed_players'.".to_string());
    }
    let trimmed = pattern.trim();
    let mode = pattern_mode(trimmed);
    if let Err(err) = validate_pattern(trimmed) {
        return Ok(PatternTestOutput {
            format: 1,
            valid: false,
            mode,
            error: Some(err),
            matches: Vec::new(),
        });
    }

    let items = players::list_players_with_builtins(cfg, live);
    let mut matches = Vec::new();

    match kind_norm {
        "player" => {
            let (target, body) = parse_match_target(trimmed);
            for entry in live
                .iter()
                .filter(|e| !e.is_duplicate && !e.is_suppressed && e.route == SourceRoute::Native)
            {
                let norm_id = normalize_player_identity(&entry.identity);
                let norm_bus = normalize_player_identity(&entry.player_bus_name);
                let matched_on = match target {
                    Some(PlayerMatchTarget::Identity) => {
                        matches_normalized_pattern(body, &norm_id).then_some("identity")
                    }
                    Some(PlayerMatchTarget::Bus) => {
                        matches_normalized_pattern(body, &norm_bus).then_some("bus")
                    }
                    Some(PlayerMatchTarget::Any) | None => {
                        if matches_normalized_pattern(body, &norm_bus) {
                            Some("bus")
                        } else if matches_normalized_pattern(body, &norm_id) {
                            Some("identity")
                        } else {
                            None
                        }
                    }
                };
                if let Some(on) = matched_on {
                    let id = players::source_id_for_listed(cfg, live, entry);
                    let name = items
                        .iter()
                        .find(|i| i.id == id)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| entry.identity.clone());
                    if !matches.iter().any(|m: &PatternMatchItem| m.id == id) {
                        matches.push(PatternMatchItem {
                            id,
                            name,
                            kind: "player",
                            matched_on: on,
                        });
                    }
                }
            }
        }
        "website" => {
            let compiled = match Config::try_compile_pattern(trimmed) {
                Ok(c) => c,
                Err(err) => {
                    return Ok(PatternTestOutput {
                        format: 1,
                        valid: false,
                        mode,
                        error: Some(err),
                        matches: Vec::new(),
                    });
                }
            };
            for entry in live.iter().filter(|e| {
                !e.is_duplicate
                    && !e.is_suppressed
                    && matches!(e.route, SourceRoute::WebPlayer | SourceRoute::UnmatchedWeb)
            }) {
                let matched = entry.url.as_deref().is_some_and(|u| {
                    let host = url_host_for_match(u);
                    web_pattern_score(&compiled, trimmed, &host).is_some()
                });
                if matched {
                    let id = players::source_id_for_listed(cfg, live, entry);
                    let name = items
                        .iter()
                        .find(|i| i.id == id)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| entry.identity.clone());
                    if !matches.iter().any(|m: &PatternMatchItem| m.id == id) {
                        matches.push(PatternMatchItem {
                            id,
                            name,
                            kind: "website",
                            matched_on: "url",
                        });
                    }
                }
            }
        }
        "allowed_players" => {
            let mut single_cfg = cfg.clone();
            single_cfg.allowed_players = vec![trimmed.to_string()];
            for entry in live.iter().filter(|e| !e.is_duplicate && !e.is_suppressed) {
                let pkeys: Vec<String> = entry
                    .player_matches
                    .iter()
                    .map(|m| m.config_key.clone())
                    .collect();
                let wkey = entry.web_player_match.as_ref().map(|(k, _)| k.as_str());
                if single_cfg.is_source_allowed(
                    &entry.identity,
                    &entry.player_bus_name,
                    &pkeys,
                    wkey,
                ) {
                    let id = players::source_id_for_listed(cfg, live, entry);
                    let item_kind = if matches!(
                        entry.route,
                        SourceRoute::WebPlayer | SourceRoute::UnmatchedWeb
                    ) {
                        "website"
                    } else {
                        "player"
                    };
                    let name = items
                        .iter()
                        .find(|i| i.id == id)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| entry.identity.clone());
                    if !matches.iter().any(|m: &PatternMatchItem| m.id == id) {
                        matches.push(PatternMatchItem {
                            id,
                            name,
                            kind: item_kind,
                            matched_on: "allowed_players",
                        });
                    }
                }
            }
        }
        _ => unreachable!(),
    }

    Ok(PatternTestOutput {
        format: 1,
        valid: true,
        mode,
        error: None,
        matches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_default_config;
    use crate::config::schema::{PlayerConfig, PlayerConfigMatch};

    fn fake_native(identity: &str, bus: &str, key: &str) -> ListedPlayer {
        ListedPlayer {
            id: normalize_player_identity(identity),
            player_bus_name: bus.to_string(),
            identity: identity.to_string(),
            status: None,
            title: Some("Song".to_string()),
            artists: None,
            album: None,
            length: None,
            url: None,
            web_player_match: None,
            player_matches: vec![PlayerConfigMatch {
                config_key: key.to_string(),
                target: PlayerMatchTarget::Any,
                pattern: key.to_string(),
                matched_value: key.to_string(),
                legacy: false,
            }],
            route: SourceRoute::Native,
            config: PlayerConfig::default(),
            allowed: true,
            is_duplicate: false,
            is_suppressed: false,
        }
    }

    #[test]
    fn tests_plain_wildcard_regex_and_invalid_patterns() {
        let cfg = load_default_config().unwrap();
        let live = vec![
            fake_native("VLC Media Player", "vlc", "vlc"),
            fake_native("mpv", "mpv", "mpv"),
        ];

        let plain = test_pattern(&cfg, &live, "player", "vlc").unwrap();
        assert!(plain.valid && plain.mode == "plain");
        assert_eq!(plain.matches.len(), 1);
        assert_eq!(plain.matches[0].id, "player:vlc");

        let wild = test_pattern(&cfg, &live, "player", "bus:mp*").unwrap();
        assert!(wild.valid && wild.mode == "wildcard");
        assert_eq!(wild.matches.len(), 1);
        assert_eq!(wild.matches[0].id, "player:mpv");

        let re = test_pattern(&cfg, &live, "player", "identity:re:^vlc").unwrap();
        assert!(re.valid && re.mode == "regex");
        assert_eq!(re.matches.len(), 1);

        let bad = test_pattern(&cfg, &live, "player", "re:[unclosed").unwrap();
        assert!(!bad.valid && bad.mode == "regex" && bad.error.is_some());
        assert!(bad.matches.is_empty());

        let allowed = test_pattern(&cfg, &live, "allowed_players", "player:vlc").unwrap();
        assert!(allowed.valid && allowed.matches.len() == 1);
        assert_eq!(allowed.matches[0].id, "player:vlc");

        let mut web = fake_native("Chromium", "chromium", "chromium");
        web.route = SourceRoute::WebPlayer;
        web.url = Some("https://music.youtube.com/watch?v=1".to_string());
        web.web_player_match = Some(("youtube_music".to_string(), Default::default()));
        let web_live = vec![web];

        let sub = test_pattern(&cfg, &web_live, "website", "youtube.com").unwrap();
        assert!(sub.valid && sub.mode == "plain");
        assert_eq!(sub.matches.len(), 1);
        assert_eq!(sub.matches[0].id, "web:youtube_music");

        let web_wild = test_pattern(&cfg, &web_live, "website", "*.youtube.com").unwrap();
        assert!(web_wild.valid && web_wild.mode == "wildcard");
        assert_eq!(web_wild.matches.len(), 1);

        let web_re = test_pattern(&cfg, &web_live, "website", "re:^music\\.youtube").unwrap();
        assert!(web_re.valid && web_re.mode == "regex");
        assert_eq!(web_re.matches.len(), 1);

        let web_miss = test_pattern(&cfg, &web_live, "website", "soundcloud.com").unwrap();
        assert!(web_miss.valid && web_miss.matches.is_empty());

        assert!(test_pattern(&cfg, &live, "bogus", "vlc").is_err());

        for kind in ["player", "website", "allowed_players"] {
            let empty = test_pattern(&cfg, &live, kind, "").unwrap();
            assert!(!empty.valid, "expected invalid for empty {kind}");
            assert!(empty.error.is_some(), "expected error for empty {kind}");
            assert!(empty.matches.is_empty());

            let ws = test_pattern(&cfg, &live, kind, "   ").unwrap();
            assert!(!ws.valid, "expected invalid for whitespace {kind}");
            assert!(ws.error.is_some());
            assert!(ws.matches.is_empty());

            let bad_re = test_pattern(&cfg, &live, kind, "re:[unclosed").unwrap();
            assert!(!bad_re.valid, "expected invalid regex for {kind}");
            assert!(bad_re.error.is_some());
            assert!(bad_re.matches.is_empty());
        }
    }
}
