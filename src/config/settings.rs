use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike};

use crate::{
    config::Problem,
    config::{
        config_error_with_line,
        edit::{
            self, edit_config_atomic, fold_single_pattern, load_config_fresh,
            remove_keeping_comments, replace_value_keeping_decor, Removal,
        },
        load_config_from_file, load_default_config,
        schema::{
            validate_pattern, Config, PlayerConfigLayer, WebPlayerConfigLayer,
            MIN_ARTWORK_TIMEOUT_MS,
        },
        undo,
    },
    template,
    utils::normalize_player_identity,
};
use url::Url;

const SECRET_PATHS: &[&[&str]] = &[
    &["cover", "provider", "imgbb", "api_key"],
    &["cover", "provider", "catbox", "user_hash"],
];
const VALID_COVER_PROVIDERS: &[&str] = &["catbox", "musicbrainz", "imgbb"];
const VALID_LITTER_HOURS: &[u64] = &[1, 12, 24, 72];
const IMGBB_MIN_EXPIRATION: u64 = 60;
const IMGBB_MAX_EXPIRATION: u64 = 15_552_000;

#[derive(Debug, Clone, Serialize)]
pub struct SettingEntry {
    pub path: Vec<String>,
    pub value: Value,
    pub default: Value,
    pub modified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_set: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsOutput {
    pub format: u8,
    pub settings: Vec<SettingEntry>,
    pub config_error: Option<String>,
    pub config_error_line: Option<usize>,
}

pub fn is_secret_path(path: &[String]) -> bool {
    SECRET_PATHS.iter().any(|secret| {
        secret.len() == path.len()
            && secret
                .iter()
                .zip(path.iter())
                .all(|(a, b)| *a == b.as_str())
    })
}

/// Reads secret values directly from `config.toml` for local redaction.
/// When the file cannot be parsed as TOML, falls back to scanning quoted
/// assignments for the known secret keys.
pub fn read_secret_values(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut secrets = Vec::new();
    if let Ok(root) = toml::from_str::<toml::Value>(&text) {
        for secret_path in SECRET_PATHS {
            let value = secret_path
                .iter()
                .try_fold(&root, |cur, key| cur.get(*key))
                .and_then(toml::Value::as_str)
                .filter(|value| !value.is_empty());
            if let Some(value) = value {
                secrets.push(value.to_string());
            }
        }
    } else {
        for line in text.lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for key in ["api_key", "user_hash"] {
                if let Some(value) = scan_quoted_assignment(line, key) {
                    if !value.is_empty() {
                        secrets.push(value);
                    }
                }
            }
        }
    }
    secrets.sort();
    secrets.dedup();
    secrets
}

fn scan_quoted_assignment(line: &str, key: &str) -> Option<String> {
    let mut rest = line;
    while let Some(at) = rest.find(key) {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + key.len()..];
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            rest = after;
            continue;
        }
        let after = after.trim_start();
        let Some(after) = after.strip_prefix('=') else {
            rest = after;
            continue;
        };
        let after = after.trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            rest = after;
            continue;
        };
        let inner = &after[1..];
        let mut value = String::new();
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' && quote == '"' {
                if let Some(escaped) = chars.next() {
                    value.push(escaped);
                }
            } else if ch == quote {
                return Some(value);
            } else {
                value.push(ch);
            }
        }
        return None;
    }
    None
}

fn read_user_toml(path: &Path) -> Result<toml::Value, String> {
    if !path.exists() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("Could not read config.toml: {e}"))?;
    toml::from_str(&text).map_err(|e| Problem::syntax(&text, e.message(), e.span()).file_message())
}

pub(crate) fn user_has_path(user: &toml::Value, path: &[String]) -> bool {
    let mut cur = user;
    for (idx, seg) in path.iter().enumerate() {
        let Some(table) = cur.as_table() else {
            return false;
        };
        let is_map_key = idx == 1 && matches!(path[0].as_str(), "player" | "web_player");
        let next = if is_map_key {
            let norm = normalize_player_identity(seg);
            table
                .iter()
                .find(|(k, _)| normalize_player_identity(k) == norm)
                .map(|(_, v)| v)
        } else {
            table.get(seg)
        };
        match next {
            Some(v) => cur = v,
            None => return false,
        }
    }
    true
}

/// A `match_patterns` path. It and `match_pattern` are one setting.
fn is_pattern_list(path: &[String]) -> bool {
    matches!(path, [section, _, field]
        if matches!(section.as_str(), "player" | "web_player") && field == "match_patterns")
}

fn single_pattern(path: &[String]) -> Vec<String> {
    [&path[..2], &["match_pattern".to_string()]].concat()
}

fn both_patterns(entry: &Map<String, Value>) -> Value {
    let single = entry.get("match_pattern").and_then(Value::as_str);
    let list = entry.get("match_patterns").and_then(Value::as_array);
    let mut patterns: Vec<&str> = Vec::new();
    for pattern in single
        .into_iter()
        .chain(list.into_iter().flatten().filter_map(Value::as_str))
    {
        if !pattern.is_empty() && !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }
    patterns.into()
}

/// Takes `path` out of `value`, with every table that leaves empty.
pub(crate) fn remove_empty(value: &mut toml::Value, path: &[String]) {
    fn walk(value: &mut toml::Value, path: &[String], idx: usize) {
        let Some(table) = value.as_table_mut() else {
            return;
        };
        let map_key = idx == 1 && matches!(path[0].as_str(), "player" | "web_player");
        let found: Vec<String> = table
            .keys()
            .filter(|k| {
                **k == path[idx]
                    || map_key
                        && normalize_player_identity(k) == normalize_player_identity(&path[idx])
            })
            .cloned()
            .collect();
        for key in found {
            if idx + 1 < path.len() {
                let Some(child) = table.get_mut(&key) else {
                    continue;
                };
                walk(child, path, idx + 1);
                if child.as_table().is_some_and(|t| !t.is_empty()) {
                    continue;
                }
            }
            table.remove(&key);
        }
    }
    walk(value, path, 0);
}

fn collect_global_entries(
    prefix: &mut Vec<String>,
    eff: &Value,
    def: &Value,
    user: &toml::Value,
    out: &mut Vec<SettingEntry>,
) {
    let (Some(eff_map), Some(def_map)) = (eff.as_object(), def.as_object()) else {
        return;
    };
    let mut keys: Vec<&String> = def_map.keys().collect();
    keys.sort();
    for key in keys {
        if prefix.is_empty() && matches!(key.as_str(), "player" | "web_player") {
            continue;
        }
        prefix.push(key.clone());
        let eff_v = eff_map.get(key).unwrap_or(&Value::Null);
        let def_v = &def_map[key];
        if def_v.is_object() {
            collect_global_entries(prefix, eff_v, def_v, user, out);
        } else {
            push_entry(
                prefix.clone(),
                eff_v.clone(),
                def_v.clone(),
                None,
                user,
                out,
            );
        }
        prefix.pop();
    }
}

fn collect_map_entries<T: Serialize + Default>(
    section: &str,
    effective: &std::collections::HashMap<String, T>,
    bundled: &std::collections::HashMap<String, T>,
    resolved_fn: impl Fn(&str) -> Option<Value>,
    user: &toml::Value,
    out: &mut Vec<SettingEntry>,
) {
    let empty_layer = serde_json::to_value(T::default()).unwrap_or(Value::Object(Map::new()));
    let mut keys: Vec<String> = effective.keys().cloned().collect();
    if !keys.iter().any(|k| k == "default") {
        keys.push("default".to_string());
    }
    keys.sort();

    for key in keys {
        let eff_val = effective
            .get(&key)
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or_else(|| empty_layer.clone());
        let def_val = bundled
            .get(&key)
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or_else(|| empty_layer.clone());
        let resolved_val = resolved_fn(&key);
        let (Some(eff_map), Some(def_map)) = (eff_val.as_object(), def_val.as_object()) else {
            continue;
        };
        let mut fields: Vec<&String> = def_map.keys().collect();
        fields.sort();
        for field in fields {
            let path = vec![section.to_string(), key.clone(), field.clone()];
            let own_list = is_pattern_list(&path)
                && (user_has_path(user, &path) || user_has_path(user, &single_pattern(&path)));
            let ev = if own_list {
                both_patterns(eff_map)
            } else {
                eff_map.get(field).cloned().unwrap_or(Value::Null)
            };
            let dv = def_map.get(field).cloned().unwrap_or(Value::Null);
            let res_field = resolved_val
                .as_ref()
                .filter(|_| !own_list)
                .and_then(|v| v.as_object())
                .and_then(|m| m.get(field))
                .cloned()
                .unwrap_or_else(|| ev.clone());
            push_entry(path, ev, dv, Some(res_field), user, out);
            if let Some(entry) = out.last_mut().filter(|_| own_list) {
                entry.modified = true;
            }
        }
    }
}

fn push_entry(
    path: Vec<String>,
    eff: Value,
    def: Value,
    effective: Option<Value>,
    user: &toml::Value,
    out: &mut Vec<SettingEntry>,
) {
    let modified = user_has_path(user, &path);
    if is_secret_path(&path) {
        let is_set = eff.as_str().is_some_and(|s| !s.is_empty());
        out.push(SettingEntry {
            path,
            value: Value::Null,
            default: Value::Null,
            modified,
            effective: None,
            secret: true,
            is_set: Some(is_set),
        });
    } else {
        out.push(SettingEntry {
            path,
            value: eff,
            default: def,
            modified,
            effective,
            secret: false,
            is_set: None,
        });
    }
}

pub fn get_settings(path: &Path) -> Result<SettingsOutput, String> {
    let cfg = load_config_fresh(path)?;
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    let user = read_user_toml(path)?;
    Ok(build_settings(&cfg, &defaults, &user))
}

pub fn get_settings_with_fallback(
    path: &Path,
    fallback: &Config,
) -> Result<SettingsOutput, String> {
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    match load_config_from_file(path) {
        Ok(cfg) => match read_user_toml(path) {
            Ok(user) => Ok(build_settings(&cfg, &defaults, &user)),
            Err(err) => {
                let mut out = build_settings(
                    fallback,
                    &defaults,
                    &toml::Value::Table(toml::map::Map::new()),
                );
                out.config_error = Some(err);
                Ok(out)
            }
        },
        Err(err) => {
            let (msg, line) = config_error_with_line(path, &err);
            let mut out = build_settings(
                fallback,
                &defaults,
                &toml::Value::Table(toml::map::Map::new()),
            );
            out.config_error = Some(msg);
            out.config_error_line = line;
            Ok(out)
        }
    }
}

pub fn build_settings(cfg: &Config, defaults: &Config, user: &toml::Value) -> SettingsOutput {
    let eff_val = serde_json::to_value(cfg).unwrap_or(Value::Object(Map::new()));
    let def_val = serde_json::to_value(defaults).unwrap_or(Value::Object(Map::new()));
    let player_resolved = cfg.effective_player_configs();
    let web_resolved = cfg.effective_web_player_configs();
    let mut settings = Vec::new();
    let mut prefix = Vec::new();
    collect_global_entries(&mut prefix, &eff_val, &def_val, user, &mut settings);
    collect_map_entries(
        "player",
        &cfg.merged_player,
        &cfg.bundled_player,
        |key| {
            let p = if key == "default" {
                cfg.resolve_default_player_base().0
            } else {
                player_resolved.get(key)?.clone()
            };
            serde_json::to_value(p).ok()
        },
        user,
        &mut settings,
    );
    collect_map_entries(
        "web_player",
        &cfg.merged_web_player,
        &cfg.bundled_web_player,
        |key| {
            let wp = web_resolved.get(key)?.clone();
            let mut val = serde_json::to_value(wp.clone().into_player_config()).ok()?;
            if let Some(m) = val.as_object_mut() {
                m.insert(
                    "match_patterns".to_string(),
                    serde_json::to_value(&wp.match_patterns).unwrap_or(Value::Null),
                );
                m.insert(
                    "title_suffix".to_string(),
                    serde_json::to_value(&wp.title_suffix).unwrap_or(Value::Null),
                );
            }
            Some(val)
        },
        user,
        &mut settings,
    );
    SettingsOutput {
        format: 1,
        settings,
        config_error: None,
        config_error_line: None,
    }
}

fn validate_path(path: &[String], defaults: &Config) -> Result<bool, String> {
    if path.is_empty() {
        return Err("Setting path cannot be empty.".to_string());
    }
    let joined = path.join(".");
    if matches!(path[0].as_str(), "player" | "web_player") {
        if path.len() != 3 || path[1].trim().is_empty() {
            return Err(format!("Unknown setting '{joined}'."));
        }
        let template = if path[0] == "player" {
            serde_json::to_value(PlayerConfigLayer::default())
        } else {
            serde_json::to_value(WebPlayerConfigLayer::default())
        }
        .map_err(|e| e.to_string())?;
        let valid = template
            .as_object()
            .is_some_and(|m| m.contains_key(&path[2]));
        return if valid {
            Ok(true)
        } else {
            Err(format!("Unknown setting '{joined}'."))
        };
    }
    let def_val = serde_json::to_value(defaults).map_err(|e| e.to_string())?;
    let mut cur = &def_val;
    for seg in path {
        let Some(next) = cur.as_object().and_then(|m| m.get(seg)) else {
            return Err(format!("Unknown setting '{joined}'."));
        };
        cur = next;
    }
    if cur.is_object() {
        return Err(format!("'{joined}' is a section, not a setting."));
    }
    Ok(false)
}

pub fn validate_app_id(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("Application ID cannot be empty. Remove the key to clear it.".to_string());
    }
    if !value.chars().all(|c| c.is_ascii_digit()) {
        return Err("Application ID must contain only digits.".to_string());
    }
    Ok(())
}

pub fn validate_name(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("Name cannot be empty. Remove the key to clear it.".to_string());
    }
    Ok(())
}

pub fn validate_icon(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("Icon cannot be empty. Remove the key to clear it.".to_string());
    }
    if value.chars().any(char::is_whitespace) {
        return Err(
            "Icon must be an http:// or https:// link, or a Discord asset name.".to_string(),
        );
    }
    if value.contains("://") {
        let parsed = Url::parse(value).map_err(|_| {
            "Icon must be a valid http:// or https:// link, or a Discord asset name.".to_string()
        })?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err("Icon link must start with http:// or https://.".to_string());
        }
        return Ok(());
    }
    let valid_asset = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !valid_asset {
        return Err(
            "Icon must be an http:// or https:// link, or a Discord asset name using letters, digits, underscores, or hyphens.".to_string(),
        );
    }
    Ok(())
}

fn validate_setting_value(path: &[String], value: &Value) -> Result<(), String> {
    let joined = path.join(".");
    let segs: Vec<&str> = path.iter().map(String::as_str).collect();
    match segs.as_slice() {
        ["interval"] | ["fallback_poll_interval"] => {
            let n = value
                .as_u64()
                .ok_or_else(|| format!("{joined} must be a whole number of milliseconds."))?;
            if n == 0 {
                return Err(format!("{joined} must be at least 1 ms."));
            }
        }
        ["template", "details" | "state" | "large_text" | "small_text"] => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("{joined} must be a text template."))?;
            template::validate_template(s)
                .map_err(|e| format!("{joined} has an invalid template: {e}"))?;
        }
        ["cover", "artwork_timeout_ms"] => {
            let n = value
                .as_u64()
                .ok_or_else(|| format!("{joined} must be a whole number of milliseconds."))?;
            if n < MIN_ARTWORK_TIMEOUT_MS {
                return Err(format!(
                    "cover.artwork_timeout_ms must be at least {MIN_ARTWORK_TIMEOUT_MS} ms."
                ));
            }
        }
        ["cover", "provider", "provider"] => {
            let arr = value
                .as_array()
                .ok_or_else(|| format!("{joined} must be a list of provider names."))?;
            for item in arr {
                let name = item
                    .as_str()
                    .ok_or_else(|| format!("{joined} must contain only provider names."))?;
                if !VALID_COVER_PROVIDERS.contains(&name) {
                    return Err(format!(
                        "Unknown cover provider '{name}'. Allowed values: catbox, musicbrainz, imgbb."
                    ));
                }
            }
        }
        ["cover", "provider", "catbox", "litter_hours"] => {
            let n = value
                .as_u64()
                .ok_or_else(|| format!("{joined} must be 1, 12, 24, or 72."))?;
            if !VALID_LITTER_HOURS.contains(&n) {
                return Err(
                    "cover.provider.catbox.litter_hours must be 1, 12, 24, or 72.".to_string(),
                );
            }
        }
        ["cover", "provider", "musicbrainz", "min_score"] => {
            let n = value
                .as_u64()
                .ok_or_else(|| format!("{joined} must be a whole number from 0 to 100."))?;
            if n > 100 {
                return Err(
                    "cover.provider.musicbrainz.min_score must be between 0 and 100.".to_string(),
                );
            }
        }
        ["cover", "provider", "imgbb", "expiration"] => {
            let n = value.as_u64().ok_or_else(|| {
                format!(
                    "{joined} must be 0 or between {IMGBB_MIN_EXPIRATION} and {IMGBB_MAX_EXPIRATION} seconds."
                )
            })?;
            if n != 0 && !(IMGBB_MIN_EXPIRATION..=IMGBB_MAX_EXPIRATION).contains(&n) {
                return Err(format!(
                    "cover.provider.imgbb.expiration must be 0 or between {IMGBB_MIN_EXPIRATION} and {IMGBB_MAX_EXPIRATION} seconds."
                ));
            }
        }
        ["cover", "cache", "max_size_mb" | "max_entries" | "ttl_hours"] => {
            let n = value
                .as_u64()
                .ok_or_else(|| format!("{joined} must be a positive whole number."))?;
            if n == 0 {
                return Err(format!("{joined} must be greater than zero."));
            }
        }
        ["allowed_players"] => {
            let arr = value
                .as_array()
                .ok_or_else(|| format!("{joined} must be a list of player patterns."))?;
            for item in arr {
                let p = item
                    .as_str()
                    .ok_or_else(|| format!("{joined} must contain only text patterns."))?;
                validate_pattern(p).map_err(|e| format!("{joined}: {e}"))?;
            }
        }
        ["player" | "web_player", key, field] => {
            if *segs[0] == *"player" {
                validate_pattern(key).map_err(|e| format!("{joined}: {e}"))?;
            }
            match *field {
                "match_pattern" => {
                    let p = value
                        .as_str()
                        .ok_or_else(|| format!("{joined} must be a text pattern."))?;
                    validate_pattern(p).map_err(|e| format!("{joined}: {e}"))?;
                }
                "match_patterns" => {
                    let arr = value
                        .as_array()
                        .ok_or_else(|| format!("{joined} must be a list of text patterns."))?;
                    for item in arr {
                        let p = item
                            .as_str()
                            .ok_or_else(|| format!("{joined} must contain only text patterns."))?;
                        validate_pattern(p).map_err(|e| format!("{joined}: {e}"))?;
                    }
                }
                "app_id" => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| format!("{joined} must be text containing only digits."))?;
                    validate_app_id(s)?;
                }
                "name" => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| format!("{joined} must be text."))?;
                    validate_name(s)?;
                }
                "icon" => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| format!("{joined} must be an http:// or https:// link, or a Discord asset name."))?;
                    validate_icon(s)?;
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

fn friendly_config_error(path: &[String], raw: String) -> String {
    let joined = path.join(".");
    if is_secret_path(path) {
        return format!("Could not update '{joined}'.");
    }
    if raw.starts_with(edit::REJECTED) {
        let hint = match path.last().map(String::as_str) {
            Some("default") if path.first().map(String::as_str) == Some("activity_type") => {
                "must be listening, watching, playing, or competing"
            }
            Some("override_activity_type") => "must be listening, watching, playing, or competing",
            Some("status_display_type") => "must be name, state, or details",
            Some("while_artwork_loads") => "must be icon, previous, or hidden",
            _ if raw.contains("expected bool") || raw.contains("boolean") => {
                "must be true or false"
            }
            _ if raw.contains("expected u64")
                || raw.contains("expected usize")
                || raw.contains("expected u8")
                || raw.contains("integer") =>
            {
                "must be a whole number in range"
            }
            _ if raw.contains("sequence") => "must be a list of strings",
            _ if raw.contains("string") => "must be text",
            _ => "has an invalid value",
        };
        return format!("{joined} {hint}.");
    }
    raw
}

fn json_to_toml_item(value: &Value) -> Result<Item, String> {
    match value {
        Value::Bool(b) => Ok(toml_edit::value(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(toml_edit::value(i))
            } else if let Some(u) = n.as_u64() {
                let i = i64::try_from(u).map_err(|_| "Number is out of range.".to_string())?;
                Ok(toml_edit::value(i))
            } else {
                Err("Expected an integer value.".to_string())
            }
        }
        Value::String(s) => Ok(toml_edit::value(s.as_str())),
        Value::Array(items) => {
            let mut arr = Array::new();
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err("Expected an array of strings.".to_string());
                };
                arr.push(s);
            }
            Ok(Item::Value(arr.into()))
        }
        Value::Null | Value::Object(_) => Err("Unsupported value type.".to_string()),
    }
}

fn resolve_map_key_like(table: &dyn TableLike, idx: usize, path: &[String]) -> String {
    if idx == 1 && matches!(path[0].as_str(), "player" | "web_player") {
        let norm = normalize_player_identity(&path[1]);
        table
            .iter()
            .find(|(k, _)| normalize_player_identity(k) == norm)
            .map(|(k, _)| k.to_string())
            .unwrap_or(norm)
    } else {
        path[idx].clone()
    }
}

pub(crate) fn keys_in(doc: &DocumentMut, path: &[String]) -> Vec<String> {
    let mut table: Option<&dyn TableLike> = Some(doc.as_table());
    let mut keys = Vec::with_capacity(path.len());
    for idx in 0..path.len() {
        let key = table.map_or_else(|| path[idx].clone(), |t| resolve_map_key_like(t, idx, path));
        table = table.and_then(|t| t.get(&key)?.as_table_like());
        keys.push(key);
    }
    keys
}

fn remove_path_and_prune(doc: &mut DocumentMut, path: &[String]) -> Result<(), String> {
    remove_keeping_comments(doc, &keys_in(doc, path), Removal::Setting).map(|_| ())
}

fn reset_path(doc: &mut DocumentMut, path: &[String]) -> Result<(), String> {
    if is_pattern_list(path) {
        remove_path_and_prune(doc, &single_pattern(path))?;
    }
    remove_path_and_prune(doc, path)
}

pub(crate) enum PreparedChange {
    Set(Vec<String>, Item),
    Reset(Vec<String>),
}

pub(crate) fn prepare_setting(
    path: &[String],
    value_json: &str,
    defaults: &Config,
) -> Result<PreparedChange, String> {
    let is_layer_entry = validate_path(path, defaults)?;
    let value: Value = serde_json::from_str(value_json)
        .map_err(|_| "Invalid JSON value for setting.".to_string())?;

    if value.is_null() {
        if is_secret_path(path) || is_layer_entry {
            return Ok(PreparedChange::Reset(path.to_vec()));
        }
        return Err(format!("'{}' cannot be null.", path.join(".")));
    }
    validate_setting_value(path, &value)?;
    let item = json_to_toml_item(&value)?;
    Ok(PreparedChange::Set(path.to_vec(), item))
}

pub(crate) fn apply_prepared_change(
    doc: &mut DocumentMut,
    change: PreparedChange,
) -> Result<(), String> {
    match change {
        PreparedChange::Reset(path) => reset_path(doc, &path),
        PreparedChange::Set(path, item) => {
            if is_pattern_list(&path) {
                let single = keys_in(doc, &single_pattern(&path));
                fold_single_pattern(doc, &single)?;
            }
            let mut table: &mut dyn TableLike = doc.as_table_mut();
            for (idx, _) in path[..path.len() - 1].iter().enumerate() {
                let key = resolve_map_key_like(table, idx, &path);
                if !table.contains_key(&key) {
                    let mut child = Table::new();
                    child.set_implicit(true);
                    table.insert(&key, Item::Table(child));
                }
                table = table
                    .get_mut(&key)
                    .and_then(Item::as_table_like_mut)
                    .ok_or_else(|| {
                        format!(
                            "'{}' in config.toml is not a table.",
                            path[..=idx].join(".")
                        )
                    })?;
            }
            let leaf = resolve_map_key_like(table, path.len() - 1, &path);
            if let Some(existing) = table.get_mut(&leaf) {
                replace_value_keeping_decor(existing, item);
            } else {
                table.insert(&leaf, item);
            }
            Ok(())
        }
    }
}

/// The paths a change to `path` writes.
pub(crate) fn touched(path: &[String]) -> Vec<Vec<String>> {
    let mut paths = vec![path.to_vec()];
    if is_pattern_list(path) {
        paths.push(single_pattern(path));
    }
    paths
}

/// Returns what `undo::undo` needs to take the change back.
fn recorded(
    cfg_path: &Path,
    paths: &[&[String]],
    mutate: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let (before, after) = edit_config_atomic(cfg_path, mutate)?;
    let paths: Vec<Vec<String>> = paths.iter().flat_map(|path| touched(path)).collect();
    Ok(undo::record(&before, &after, &paths))
}

pub fn set_setting(
    cfg_path: &Path,
    path: &[String],
    value_json: &str,
) -> Result<Option<String>, String> {
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    let change = prepare_setting(path, value_json, &defaults)?;
    recorded(cfg_path, &[path], |doc| apply_prepared_change(doc, change))
        .map_err(|e| friendly_config_error(path, e))
}

pub fn set_settings(
    cfg_path: &Path,
    changes: &[(Vec<String>, String)],
) -> Result<Option<String>, String> {
    if changes.is_empty() {
        return Ok(None);
    }
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    let mut prepared = Vec::with_capacity(changes.len());
    for (path, value_json) in changes {
        prepared.push(prepare_setting(path, value_json, &defaults)?);
    }
    let paths: Vec<&[String]> = changes.iter().map(|(path, _)| path.as_slice()).collect();
    recorded(cfg_path, &paths, |doc| {
        for change in prepared {
            apply_prepared_change(doc, change)?;
        }
        Ok(())
    })
    .map_err(|e| {
        if changes.len() == 1 {
            friendly_config_error(&changes[0].0, e)
        } else if e.starts_with(edit::REJECTED) {
            "One or more settings have invalid values.".to_string()
        } else {
            e
        }
    })
}

pub fn reset_setting(cfg_path: &Path, path: &[String]) -> Result<Option<String>, String> {
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    validate_path(path, &defaults)?;
    recorded(cfg_path, &[path], |doc| reset_path(doc, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_config;
    use std::collections::HashSet;

    fn collect_leaf_paths(prefix: &mut Vec<String>, val: &Value, out: &mut HashSet<Vec<String>>) {
        let Some(map) = val.as_object() else {
            return;
        };
        for (k, v) in map {
            prefix.push(k.clone());
            if v.is_object() {
                collect_leaf_paths(prefix, v, out);
            } else {
                out.insert(prefix.clone());
            }
            prefix.pop();
        }
    }

    #[test]
    fn validates_app_id_name_and_icon() {
        assert!(validate_app_id("1121632048155742288").is_ok());
        assert!(validate_app_id("").is_err());
        assert!(validate_app_id("  ").is_err());
        assert!(validate_app_id("abc123").is_err());
        assert!(validate_app_id("123 456").is_err());

        assert!(validate_name("My Player").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("   ").is_err());

        assert!(validate_icon("https://example.com/icon.png").is_ok());
        assert!(validate_icon("http://example.com/icon.png").is_ok());
        assert!(validate_icon("my_asset-1").is_ok());
        assert!(validate_icon("").is_err());
        assert!(validate_icon("ftp://example.com/icon.png").is_err());
        assert!(validate_icon("file:///tmp/icon.png").is_err());
        assert!(validate_icon("bad icon name").is_err());
        assert!(validate_icon("path/to/icon").is_err());
    }

    #[test]
    fn batch_set_settings_validates_all_before_writing() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-batch-test-{unique}"));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let original = "interval = 2000 # keep comment\n";
        std::fs::write(&cfg, original).unwrap();

        let err = set_settings(
            &cfg,
            &[
                (vec!["interval".into()], "3500".into()),
                (
                    vec!["player".into(), "vlc".into(), "app_id".into()],
                    "\"not-digits\"".into(),
                ),
            ],
        )
        .unwrap_err();
        assert!(err.to_lowercase().contains("digit"), "{err}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);

        set_settings(
            &cfg,
            &[
                (vec!["interval".into()], "3500".into()),
                (vec!["event_driven".into()], "false".into()),
            ],
        )
        .unwrap();
        let updated = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            updated.contains("interval = 3500 # keep comment"),
            "{updated}"
        );
        assert!(updated.contains("event_driven = false"), "{updated}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_settings_covers_every_schema_field() {
        let mut cfg = load_default_config().unwrap();
        let defaults = cfg.clone();
        cfg.rebuild_merged_player();
        cfg.rebuild_merged_web_player();
        let out = build_settings(&cfg, &defaults, &toml::Value::Table(Default::default()));
        let reported: HashSet<Vec<String>> = out.settings.into_iter().map(|s| s.path).collect();

        let mut expected = HashSet::new();
        let val = serde_json::to_value(&cfg).unwrap();
        if let Some(map) = val.as_object() {
            for (k, v) in map {
                if matches!(k.as_str(), "player" | "web_player") {
                    continue;
                }
                let mut p = vec![k.clone()];
                if v.is_object() {
                    collect_leaf_paths(&mut p, v, &mut expected);
                } else {
                    expected.insert(p);
                }
            }
        }
        for key in cfg.merged_player.keys() {
            let layer = serde_json::to_value(PlayerConfigLayer::default()).unwrap();
            let mut p = vec!["player".to_string(), key.clone()];
            collect_leaf_paths(&mut p, &layer, &mut expected);
        }
        for key in cfg.merged_web_player.keys() {
            let layer = serde_json::to_value(WebPlayerConfigLayer::default()).unwrap();
            let mut p = vec!["web_player".to_string(), key.clone()];
            collect_leaf_paths(&mut p, &layer, &mut expected);
        }

        for path in &expected {
            assert!(reported.contains(path), "missing setting path: {path:?}");
        }
    }

    #[test]
    fn secrets_are_never_returned() {
        let mut cfg = load_default_config().unwrap();
        let defaults = cfg.clone();
        cfg.cover.provider.imgbb.api_key = Some("super-secret-imgbb".to_string());
        cfg.cover.provider.catbox.user_hash = Some("super-secret-catbox".to_string());
        let out = build_settings(&cfg, &defaults, &toml::Value::Table(Default::default()));
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("super-secret-imgbb"));
        assert!(!json.contains("super-secret-catbox"));
        let imgbb = out
            .settings
            .iter()
            .find(|s| s.path == ["cover", "provider", "imgbb", "api_key"])
            .unwrap();
        assert!(imgbb.secret && imgbb.is_set == Some(true) && imgbb.value.is_null());
    }

    #[test]
    fn reset_keeps_file_header_comment_even_when_emptied() {
        let mut doc: DocumentMut = "# keep this comment\n\n[cover.provider]\nprovider = []\n"
            .parse()
            .unwrap();
        remove_path_and_prune(
            &mut doc,
            &["cover".into(), "provider".into(), "provider".into()],
        )
        .unwrap();
        assert!(doc.to_string().contains("# keep this comment"), "{doc:?}");
    }

    fn path_of(dotted: &str) -> Vec<String> {
        dotted.split('.').map(String::from).collect()
    }

    fn reset_text(text: &str, dotted: &str) -> String {
        let (_dir, path) = temp_config(text);
        reset_setting(&path, &path_of(dotted)).unwrap();
        std::fs::read_to_string(&path).unwrap()
    }

    #[test]
    fn reset_takes_only_the_line_of_its_key() {
        for (before, key, after) in [
            (
                "# top\ninterval = 5 # mine\n# about events\nevent_driven = false # keep\n",
                "interval",
                "# top\n# about events\nevent_driven = false # keep\n",
            ),
            (
                "interval = 5\n# above\nevent_driven = false # gone\n# below\n",
                "event_driven",
                "interval = 5\n# above\n# below\n",
            ),
            (
                "interval = 5\n\n# the player\n[player.vlc] # header\n# inside\nignore = true\n# after\n\n[time]\nshow = false\n",
                "player.vlc.ignore",
                "interval = 5\n\n# the player\n# inside\n# after\n\n[time]\nshow = false\n",
            ),
            (
                "[player.vlc]\n# one\nignore = true\n# two\nshow_icon = true\n",
                "player.vlc.show_icon",
                "[player.vlc]\n# one\nignore = true\n# two\n",
            ),
            (
                "[player]\nvlc = { ignore = true, show_icon = true } # v\n",
                "player.vlc.show_icon",
                "[player]\nvlc = { ignore = true } # v\n",
            ),
            (
                "[player]\n# v\nvlc = { ignore = true } # gone\n# end\n",
                "player.vlc.ignore",
                "# v\n# end\n",
            ),
            (
                "# a\nplayer.vlc.ignore = true # b\n# c\n",
                "player.vlc.ignore",
                "# a\n# c\n",
            ),
            (
                "[cover] # my covers\nartwork_timeout_ms = 900\n[cover.cache]\nttl_hours = 4\n",
                "cover.artwork_timeout_ms",
                "[cover] # my covers\n[cover.cache]\nttl_hours = 4\n",
            ),
        ] {
            assert_eq!(reset_text(before, key), after, "{before:?} {key}");
        }
    }

    #[test]
    fn set_then_reset_gives_back_the_same_file() {
        let files = [
            "",
            "# only a comment\n",
            "# header\n\n# more\n",
            "interval = 5 # mine\n",
            "# top\n\ninterval = 5\n\n# about vlc\n[player.vlc] # v\nignore = true\n# trailing note\n",
            "[cover.provider]\nprovider = [] # none\n\n# end\n",
            "[player.mpv]\nignore = true\n\n",
            "[cover]\nfile_names = [\"a\"]\n\n[cover.cache]\nttl_hours = 4\n",
            "[player]\nvlc = { ignore = true } # v\nmpv = {ignore = true}\n",
        ];
        let changes = [
            ("event_driven", "false"),
            ("player.vlc.show_icon", "true"),
            ("web_player.deezer.match_patterns", "[\"a.example\"]"),
            ("cover.artwork_timeout_ms", "900"),
            ("cover.provider.imgbb.expiration", "60"),
        ];
        for file in files {
            for (key, value) in changes {
                let (_dir, path) = temp_config(file);
                set_setting(&path, &path_of(key), value).unwrap();
                reset_setting(&path, &path_of(key)).unwrap();
                assert_eq!(
                    std::fs::read_to_string(&path).unwrap(),
                    file,
                    "{file:?} {key}"
                );
            }
        }
    }

    #[test]
    fn removing_an_entry_keeps_the_lines_around_it() {
        use crate::config::edit::{remove_source_entry, SourceKind};
        for (before, after) in [
            (
                "interval = 5\n\n# about mine\n[player.mine] # h\n# inside\nignore = true # i\n# after mine\n\n[player.other]\n# o\nignore = true\n",
                "interval = 5\n\n# about mine\n\n[player.other]\n# o\nignore = true\n",
            ),
            (
                "interval = 5\n\n# about mine\n\n[player.mine]\n# o\nignore = true\n",
                "interval = 5\n\n# about mine\n",
            ),
            (
                "[player]\n[player.mine]\nignore = true\n[player.other]\nignore = true\n",
                "[player]\n[player.other]\nignore = true\n",
            ),
            (
                "[player.mine]\nignore = true\n# icon = \"x\"\n\n[time]\n",
                "\n[time]\n",
            ),
            (
                "[player.mine]\n# only\n# comments\n\n[time]\n",
                "\n[time]\n",
            ),
            (
                "[time]\n\n[player.mine]\nignore = true\n# last\n",
                "[time]\n",
            ),
            (
                "[player.mine]\nignore = true\n# about time\n[time]\n",
                "# about time\n[time]\n",
            ),
            (
                "[player.mine]\nignore = true\n# in\nextra.a = 1\n\n# next\n[time]\n",
                "\n# next\n[time]\n",
            ),
            (
                "[player]\n# keep\nmine.ignore = true\nother.ignore = true\n",
                "[player]\n# keep\nother.ignore = true\n",
            ),
            (
                "player = { mine = { ignore = true }, other = {} }\n",
                "player = { other = {} }\n",
            ),
        ] {
            let (_dir, path) = temp_config(before);
            remove_source_entry(&path, SourceKind::Player, "mine").unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), after, "{before:?}");
        }
    }

    #[test]
    fn writing_the_list_takes_the_single_key_with_it() {
        for table in ["web_player.deezer", "player.vlc"] {
            let list = format!("{table}.match_patterns");
            for (before, after) in [
                (
                    "match_pattern = \"own\" # mine\nname = \"N\"\n",
                    "match_patterns = [] # mine\nname = \"N\"\n",
                ),
                (
                    "match_pattern = \"own\" # mine\nmatch_patterns = [\"two\"] # list\n",
                    "# mine\nmatch_patterns = [] # list\n",
                ),
                (
                    "match_patterns = [\"two\"]\n# above\nmatch_pattern = \"own\"\n",
                    "match_patterns = []\n# above\n",
                ),
            ] {
                let (_dir, path) = temp_config(&format!("[{table}]\n{before}"));
                set_setting(&path, &path_of(&list), "[]").unwrap();
                assert_eq!(
                    std::fs::read_to_string(&path).unwrap(),
                    format!("[{table}]\n{after}"),
                    "{before:?}"
                );
            }
        }
        let (_dir, path) = temp_config("[player]\nvlc = { match_pattern = \"own\" }\n");
        let batch = [(path_of("player.vlc.match_patterns"), "[\"a\"]".to_string())];
        set_settings(&path, &batch).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[player]\nvlc = { match_patterns = [\"a\"] }\n"
        );
        for (before, after) in [
            (
                "[player]\nvlc.match_pattern = \"x\" # mine\n",
                "[player]\nvlc.match_patterns = [\"y\"] # mine\n",
            ),
            (
                "[player]\nvlc.match_pattern = \"x\" # mine\nvlc.match_patterns = []\n",
                "[player]\n# mine\nvlc.match_patterns = [\"y\"]\n",
            ),
            (
                "[player]\nvlc = { match_pattern = \"x\", match_patterns = [] }\n",
                "[player]\nvlc = { match_patterns = [\"y\"] }\n",
            ),
            (
                "[player.VLC]\n  match_pattern = \"x\" # mine\n  match_patterns = []\n",
                "[player.VLC]\n  # mine\n  match_patterns = [\"y\"]\n",
            ),
        ] {
            let (_dir, path) = temp_config(before);
            set_setting(&path, &path_of("player.vlc.match_patterns"), "[\"y\"]").unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text.replace("{match", "{ match"), after, "{before:?}");
        }
    }

    #[test]
    fn resetting_the_list_resets_both_keys() {
        let both =
            "[web_player.deezer]\nmatch_pattern = \"a\"\nmatch_patterns = [\"b\"]\nname = \"N\"\n";
        assert_eq!(
            reset_text(both, "web_player.deezer.match_patterns"),
            "[web_player.deezer]\nname = \"N\"\n"
        );
        assert_eq!(
            reset_text(both, "web_player.deezer.match_pattern"),
            "[web_player.deezer]\nmatch_patterns = [\"b\"]\nname = \"N\"\n"
        );
        assert_eq!(
            reset_text(
                "[player.vlc]\nmatch_pattern = \"a\"\n",
                "player.vlc.match_patterns"
            ),
            ""
        );
        let (_dir, path) =
            temp_config("[player.vlc]\nmatch_pattern = \"a\"\nmatch_patterns = [\"b\"]\n");
        let batch = [(path_of("player.vlc.match_patterns"), "null".to_string())];
        set_settings(&path, &batch).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn the_list_counts_as_changed_when_either_key_is_set() {
        for table in ["web_player.deezer", "player.vlc"] {
            for (keys, value) in [
                ("match_pattern = \"own\"", vec!["own"]),
                (
                    "match_pattern = \"a\"\nmatch_patterns = [\"a\", \"b\"]",
                    vec!["a", "b"],
                ),
            ] {
                let (_dir, path) = temp_config(&format!("[{table}]\n{keys}\n"));
                let settings = get_settings(&path).unwrap().settings;
                let list = path_of(&format!("{table}.match_patterns"));
                let entry = settings.iter().find(|s| s.path == list).unwrap();
                assert!(entry.modified, "{table} {keys}");
                assert_eq!(entry.value, serde_json::json!(value), "{table} {keys}");
                assert_eq!(entry.effective, Some(serde_json::json!(value)), "{table}");
            }
        }
    }
}
