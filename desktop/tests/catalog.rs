//! An option the service or the default config gains must get a place in the app.

use mprisence::config::settings;
use mprisence_desktop::catalog::{has_no_control, lookup, SETTINGS};
use mprisence_desktop::store::{key, read_file};

fn leaves(prefix: &mut Vec<String>, value: &toml::Value, out: &mut Vec<Vec<String>>) {
    match value {
        toml::Value::Table(table) => {
            for (name, value) in table {
                prefix.push(name.clone());
                leaves(prefix, value, out);
                prefix.pop();
            }
        }
        _ => out.push(prefix.clone()),
    }
}

fn assert_placed(path: &[String], from: &str) {
    assert!(
        lookup(path).is_some() || has_no_control(path),
        "{from} has `{}` and the app has no place for it",
        path.join(".")
    );
}

#[test]
fn every_option_in_the_default_config_has_a_place() {
    let text = include_str!("../../config/config.default.toml");
    let mut paths = Vec::new();
    leaves(&mut Vec::new(), &toml::from_str(text).unwrap(), &mut paths);
    assert!(paths.len() > 100);
    for path in paths {
        assert_placed(&path, "config.default.toml");
    }
}

#[test]
fn every_setting_the_service_lists_has_a_place_and_none_is_made_up() {
    let dir = std::env::temp_dir().join(format!("mprisence-catalog-{}", std::process::id()));
    let config = dir.join("config.toml");
    let listed = settings::get_settings(&config).unwrap().settings;
    for entry in &listed {
        assert_placed(&entry.path, "GetSettings");
    }

    let settings = read_file(&config).unwrap();
    for setting in SETTINGS.iter().filter(|s| !s.is_app()) {
        let path = key(&setting
            .key
            .replace("web_player.*", "web_player.youtube_music")
            .replace("player.*", "player.vlc"));
        assert!(settings.entry(&path).is_some(), "{}", setting.key);
    }
}
