use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike};

use crate::{
    config::{
        edit::{edit_config_atomic, load_config_fresh},
        load_default_config,
        schema::{
            validate_pattern, Config, PlayerConfigLayer, WebPlayerConfigLayer,
            MIN_ARTWORK_TIMEOUT_MS,
        },
    },
    template,
    utils::normalize_player_identity,
};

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

fn read_user_toml(path: &Path) -> Result<toml::Value, String> {
    if !path.exists() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("Could not read config.toml: {e}"))?;
    toml::from_str(&text).map_err(|e| format!("config.toml has a syntax error: {e}"))
}

fn user_has_path(user: &toml::Value, path: &[String]) -> bool {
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
            let ev = eff_map.get(field).cloned().unwrap_or(Value::Null);
            let dv = def_map.get(field).cloned().unwrap_or(Value::Null);
            let res_field = resolved_val
                .as_ref()
                .and_then(|v| v.as_object())
                .and_then(|m| m.get(field))
                .cloned()
                .unwrap_or_else(|| ev.clone());
            push_entry(path, ev, dv, Some(res_field), user, out);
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
    if raw.contains("Figment error")
        || raw.contains("invalid type")
        || raw.contains("unknown variant")
    {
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

fn file_header_comment(doc: &DocumentMut) -> Option<String> {
    let raw = doc.to_string();
    let end = raw.find("\n\n")? + 2;
    let head = &raw[..end];
    (head.contains('#')
        && head
            .lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#')))
    .then(|| head.to_string())
}

fn remove_path_and_prune(doc: &mut DocumentMut, path: &[String]) {
    let header = file_header_comment(doc);
    fn inner(table: &mut dyn TableLike, path: &[String], idx: usize) {
        let key = resolve_map_key_like(table, idx, path);
        if idx + 1 == path.len() {
            table.remove(&key);
            return;
        }
        let is_empty = match table.get_mut(&key).and_then(Item::as_table_like_mut) {
            Some(child) => {
                inner(child, path, idx + 1);
                child.is_empty()
            }
            None => false,
        };
        if is_empty {
            table.remove(&key);
        }
    }
    inner(doc.as_table_mut(), path, 0);
    if let Some(hdr) = header {
        let rest = doc.to_string();
        if !rest.contains(&hdr) {
            if rest.trim().is_empty() {
                doc.set_trailing(hdr);
            } else if let Ok(rebuilt) = format!("{hdr}{rest}").parse::<DocumentMut>() {
                *doc = rebuilt;
            }
        }
    }
}

pub fn set_setting(cfg_path: &Path, path: &[String], value_json: &str) -> Result<(), String> {
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    let is_layer_entry = validate_path(path, &defaults)?;
    let value: Value = serde_json::from_str(value_json)
        .map_err(|_| "Invalid JSON value for setting.".to_string())?;

    if value.is_null() {
        if is_secret_path(path) || is_layer_entry {
            return reset_setting(cfg_path, path);
        }
        return Err(format!("'{}' cannot be null.", path.join(".")));
    }
    validate_setting_value(path, &value)?;

    let item = json_to_toml_item(&value)?;
    edit_config_atomic(cfg_path, |doc| {
        let mut table: &mut dyn TableLike = doc.as_table_mut();
        for (idx, _) in path[..path.len() - 1].iter().enumerate() {
            let key = resolve_map_key_like(table, idx, path);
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
        let leaf = resolve_map_key_like(table, path.len() - 1, path);
        if let Some(existing) = table.get_mut(&leaf) {
            *existing = item;
        } else {
            table.insert(&leaf, item);
        }
        Ok(())
    })
    .map_err(|e| friendly_config_error(path, e))
}

pub fn reset_setting(cfg_path: &Path, path: &[String]) -> Result<(), String> {
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    validate_path(path, &defaults)?;
    edit_config_atomic(cfg_path, |doc| {
        remove_path_and_prune(doc, path);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
        );
        assert!(doc.to_string().contains("# keep this comment"), "{doc:?}");
    }
}
