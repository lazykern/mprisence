//! Every option, changed through the app's own write path, with the service
//! stopped and running. One test, because the paths come from the environment.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Bus;
use dbus::blocking::Connection;
use mprisence::config::{
    edit::{config_path, load_config_fresh},
    Config, ConfigManager,
};
use mprisence::{dbus_api, service};
use mprisence_desktop::catalog::{has_no_control, lookup, Kind, Setting, SETTINGS};
use mprisence_desktop::store::{self, key, Change, Settings};
use serde_json::{json, Value};

/// Every concrete path the settings are tried on.
fn targets(settings: &Settings) -> Vec<(&'static Setting, Vec<String>)> {
    let mut out = Vec::new();
    for setting in SETTINGS.iter().filter(|s| !s.is_app()) {
        let keys: &[&str] = if setting.key.starts_with("player.*") {
            &["vlc", "default"]
        } else if setting.key.starts_with("web_player.*") {
            &["youtube_music", "default"]
        } else {
            &[""]
        };
        for name in keys {
            let path = key(&setting.key.replace('*', name));
            if !has_no_control(&path) && settings.entry(&path).is_some() {
                out.push((setting, path));
            }
        }
    }
    out
}

/// What to put in the file for an option nothing has set.
fn unset_value(setting: &Setting) -> Value {
    match setting.kind {
        Kind::Bool | Kind::Shown => json!(false),
        Kind::Choice(options) => {
            let first = options.iter().find(|(value, _)| !value.is_empty()).unwrap();
            serde_json::from_str(first.0).unwrap()
        }
        Kind::Patterns | Kind::Names => json!(["seed"]),
        _ => json!("123456789"),
    }
}

fn new_value(setting: &Setting, path: &[String], current: &Value) -> Value {
    let field = path.last().unwrap().as_str();
    match setting.kind {
        Kind::Bool | Kind::Shown => json!(!current.as_bool().unwrap_or(false)),
        Kind::Choice(options) => options
            .iter()
            .filter(|(value, _)| !value.is_empty())
            .map(|(value, _)| serde_json::from_str::<Value>(value).unwrap())
            .find(|value| value != current)
            .unwrap(),
        Kind::Number { scale, max, .. } => {
            let now = current.as_u64().unwrap();
            let up = now + scale;
            json!(if max.is_some_and(|max| up > max) {
                now - scale
            } else {
                up
            })
        }
        Kind::Expiry => json!(3600),
        Kind::Text => json!(match field {
            "app_id" => "123456789012345678",
            "icon" => "https://example.com/icon.png",
            "title_suffix" => " | Mine",
            _ => "My name",
        }),
        Kind::Template => json!("{{{title}}} \"{{{album}}}\""),
        Kind::Secret => json!("s3cret"),
        Kind::Names => json!(["sleeve", "art"]),
        Kind::Patterns => json!(["mine", "*other*"]),
        Kind::Providers => json!(["imgbb", "musicbrainz"]),
        Kind::Login | Kind::Tray | Kind::Restore => unreachable!(),
    }
}

/// The option as the file has it now, between comments that must survive.
fn seed(path: &[String], current: &Value) -> String {
    let (field, table) = path.split_last().unwrap();
    let old = toml::Value::try_from(current).unwrap().to_string();
    let header = if table.is_empty() {
        String::new()
    } else {
        format!("\n# the table\n[{}]\n", table.join("."))
    };
    let other = if field == "interval" {
        "fallback_poll_interval"
    } else {
        "interval"
    };
    format!("# top of the file\n{other} = 1234 # stays\n{header}# above the key\n{field} = {old} # beside the key\n")
}

fn read_toml(config: &Path, path: &[String]) -> Option<toml::Value> {
    let text = std::fs::read_to_string(config).unwrap();
    let mut value: toml::Value = toml::from_str(&text).unwrap();
    for part in path {
        value = value.get(part)?.clone();
    }
    Some(value)
}

fn change_every_option(conn: &Connection, config: &Path, settings: &Settings, mode: &str) {
    let targets = targets(settings);
    assert!(targets.len() > 55, "{}", targets.len());
    for (setting, path) in targets {
        let name = format!("{mode}: {}", path.join("."));
        let mut current = settings.current(&path);
        if current.is_null() {
            current = unset_value(setting);
        }
        let value = new_value(setting, &path, &current);
        std::fs::write(config, seed(&path, &current)).unwrap();

        store::write(Some(conn), config, &[Change::set(&path, value.clone())])
            .unwrap_or_else(|err| panic!("{name}: {err}"));

        let written = read_toml(config, &path).unwrap_or_else(|| panic!("{name}: not written"));
        assert_eq!(serde_json::to_value(written).unwrap(), value, "{name}");
        let text = std::fs::read_to_string(config).unwrap();
        for comment in [
            "# top of the file",
            "# stays",
            "# above the key",
            "# beside the key",
        ] {
            assert!(text.contains(comment), "{name} lost `{comment}`:\n{text}");
        }

        store::write(Some(conn), config, &[Change::reset(&path)])
            .unwrap_or_else(|err| panic!("{name} reset: {err}"));
        assert_eq!(read_toml(config, &path), None, "{name} reset");
        let text = std::fs::read_to_string(config).unwrap();
        for comment in ["# top of the file", "# stays"] {
            assert!(
                text.contains(comment),
                "{name} reset lost `{comment}`:\n{text}"
            );
        }
    }

    edit_a_single_address_as_the_list(conn, config, mode);

    // Two settings in one write.
    std::fs::write(config, "# top of the file\n").unwrap();
    let both = [
        Change::set(&key("time.show"), false),
        Change::set(&key("web_player.youtube_music.name"), "Tunes"),
    ];
    store::write(Some(conn), config, &both).unwrap_or_else(|err| panic!("{mode}: {err}"));
    assert_eq!(read_toml(config, &both[0].path), Some(false.into()));
    assert_eq!(read_toml(config, &both[1].path), Some("Tunes".into()));

    // A refused value leaves the file alone and says why.
    let before = std::fs::read_to_string(config).unwrap();
    let refused = [Change::set(&key("player.vlc.app_id"), "abc")];
    let reason = store::write(Some(conn), config, &refused).unwrap_err();
    assert!(reason.contains("digits"), "{mode}: {reason}");
    assert_eq!(std::fs::read_to_string(config).unwrap(), before);
}

fn matches(config: &Path, url: &str, identity: &str) -> (bool, bool) {
    let loaded = load_config_fresh(config).unwrap();
    let site = loaded.matched_web_player_for_url(Some(url));
    let player = loaded.resolve_player_config(identity, identity);
    (
        site.is_some_and(|(name, _)| name == "youtube_music"),
        player.matches.iter().any(|m| m.config_key == "vlc"),
    )
}

/// A `match_pattern` in the user's table is edited through `match_patterns`.
fn edit_a_single_address_as_the_list(conn: &Connection, config: &Path, mode: &str) {
    let seed = "[web_player.youtube_music]\nmatch_pattern = \"own.example\" # my site\n\n\
                [player.vlc]\nmatch_pattern = \"own_player\" # my player\n";
    let lists = [
        key("web_player.youtube_music.match_patterns"),
        key("player.vlc.match_patterns"),
    ];
    let read = || {
        store::read_service(conn)
            .or_else(|_| store::read_file(config))
            .unwrap()
    };
    let own = || matches(config, "https://own.example/x", "own_player");
    let text = || std::fs::read_to_string(config).unwrap();

    std::fs::write(config, seed).unwrap();
    assert_eq!(own(), (true, true), "{mode}");
    let before = read();
    for path in &lists {
        assert!(before.entry(path).unwrap().modified, "{mode}: {path:?}");
    }
    let undo: Vec<Change> = lists.iter().map(|p| before.inverse(p).unwrap()).collect();

    let empty: Vec<Change> = lists.iter().map(|p| Change::set(p, json!([]))).collect();
    store::write(Some(conn), config, &empty).unwrap();
    assert_eq!(own(), (false, false), "{mode}: {}", text());
    assert!(!text().contains("match_pattern ="), "{mode}: {}", text());
    assert!(text().contains("# my site") && text().contains("# my player"));

    store::write(Some(conn), config, &undo).unwrap();
    assert_eq!(own(), (true, true), "{mode}: {}", text());

    // Removing a player undoes through every changed key of its entry.
    std::fs::write(config, seed).unwrap();
    let before = read();
    let paths: Vec<Vec<String>> = before
        .entries()
        .filter(|e| e.modified && e.path.get(1).is_some_and(|k| k == "vlc"))
        .map(|e| e.path.clone())
        .collect();
    let undo: Vec<Change> = paths.iter().filter_map(|p| before.inverse(p)).collect();
    let reset: Vec<Change> = paths.iter().map(|p| Change::reset(p)).collect();
    store::write(Some(conn), config, &reset).unwrap();
    store::write(Some(conn), config, &undo).unwrap();
    assert!(own().1, "{mode}: {}", text());
    let player = text().split_once("[player.vlc]").unwrap().1.to_string();
    assert!(!player.contains("match_pattern ="), "{mode}: {player}");

    for seeded in [false, true] {
        if seeded {
            std::fs::write(config, seed).unwrap();
        }
        for path in &lists {
            store::write(Some(conn), config, &[Change::reset(path)]).unwrap();
            assert!(!read().entry(path).unwrap().modified, "{mode}: {path:?}");
        }
        assert_eq!(own(), (false, false), "{mode}: {}", text());
    }
}

#[test]
fn every_option_is_written_with_the_service_stopped_and_running() {
    let bus = Bus::start();
    let home = bus.dir.join("home");
    std::env::set_var("XDG_CONFIG_HOME", &home);
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
    let config = config_path();
    assert!(config.starts_with(&home), "{}", config.display());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();

    let conn = bus.connect();
    let stopped = store::read_file(&config).unwrap();
    change_every_option(&conn, &config, &stopped, "stopped");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    std::fs::write(&config, "").unwrap();
    let served = runtime
        .block_on(service::claim_bus_name())
        .owner()
        .expect("the service name on the private bus");
    let manager = Arc::new(ConfigManager::new_with_config(Config::default()));
    let _handle = runtime.block_on(async { dbus_api::start_server(served, manager) });

    let asked = Instant::now();
    let running = loop {
        match store::read_service(&conn) {
            Ok(settings) => break settings,
            Err(err) if asked.elapsed() > Duration::from_secs(5) => panic!("{err:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    for entry in running.entries() {
        assert!(
            lookup(&entry.path).is_some() || has_no_control(&entry.path),
            "the service lists `{}`",
            entry.path.join(".")
        );
    }
    change_every_option(&conn, &config, &running, "running");
}
