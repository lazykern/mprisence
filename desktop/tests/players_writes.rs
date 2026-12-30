//! Adding, turning on, allowing and removing, with the service stopped and
//! running. One test, because the paths come from the environment.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Bus;
use dbus::blocking::Connection;
use mprisence::config::{edit::config_path, Config, ConfigManager};
use mprisence::{dbus_api, service};
use mprisence_desktop::app::players::backend::run;
use mprisence_desktop::app::players::{Action, Reply};
use mprisence_desktop::store::{self, key, Added, Change};

const SEED: &str = "# top of the file\ninterval = 1234 # stays\n";

fn toml_of(config: &Path) -> toml::Value {
    toml::from_str(&std::fs::read_to_string(config).unwrap()).unwrap()
}

fn kept(config: &Path, what: &str) {
    let text = std::fs::read_to_string(config).unwrap();
    for comment in ["# top of the file", "# stays"] {
        assert!(text.contains(comment), "{what} lost {comment}:\n{text}");
    }
}

fn add(conn: &Connection, name: &str, website: bool, target: &str) -> Result<Added, String> {
    let action = Action::Add {
        name: name.into(),
        website,
        target: target.into(),
    };
    match run(Some(conn), action) {
        Reply::Added(result) => result,
        other => panic!("{other:?}"),
    }
}

fn scenario(conn: &Connection, config: &Path, mode: &str) {
    std::fs::write(config, SEED).unwrap();

    let player = add(conn, "Tauon", false, "tauonmb").unwrap();
    assert_eq!(player.id, "player:tauon", "{mode}");
    assert!(!player.already_exists);
    let entry = &toml_of(config)["player"]["tauon"];
    assert_eq!(entry["name"].as_str(), Some("Tauon"), "{mode}");
    assert_eq!(entry["match_patterns"][0].as_str(), Some("tauonmb"));
    assert_eq!(entry["allow_streaming"].as_bool(), Some(true));
    kept(config, mode);

    let before = std::fs::read_to_string(config).unwrap();
    let again = add(conn, "Other", false, "tauonmb").unwrap();
    assert!(again.already_exists, "{mode}");
    assert_eq!(again.id, "player:tauon");
    assert_eq!(std::fs::read_to_string(config).unwrap(), before);

    let site = add(conn, "NTS Radio เพลง", true, "nts.live").unwrap();
    let entry = &toml_of(config)["web_player"][site.id.trim_start_matches("web:")];
    assert_eq!(entry["name"].as_str(), Some("NTS Radio เพลง"), "{mode}");
    assert_eq!(entry["match_patterns"][0].as_str(), Some("nts.live"));
    assert!(add(conn, "x2", true, "nts.live").unwrap().already_exists);
    let known = add(conn, "Mine", true, "music.youtube.com").unwrap();
    assert_eq!(known.id, "web:youtube_music", "{mode}");
    assert!(known.already_exists);
    kept(config, mode);

    let turned = run(
        Some(conn),
        Action::TurnOn {
            id: "new-player:bus:quodlibet".into(),
            label: "Quod Libet".into(),
            known: Vec::new(),
        },
    );
    let Reply::TurnedOn { result: Ok(id), .. } = turned else {
        panic!("{mode}: {turned:?}");
    };
    assert_eq!(id, "player:quodlibet", "{mode}");
    assert_eq!(
        toml_of(config)["player"]["quodlibet"]["ignore"].as_bool(),
        Some(false)
    );
    kept(config, mode);

    let removed = run(
        Some(conn),
        Action::Remove {
            id: "player:tauon".into(),
            label: "Tauon".into(),
            undoable: true,
        },
    );
    assert!(
        matches!(
            removed,
            Reply::Removed {
                result: Ok(Some(_)),
                ..
            }
        ),
        "{mode}: {removed:?}"
    );
    assert!(toml_of(config)["player"].get("tauon").is_none(), "{mode}");
    kept(config, mode);

    // What Undo sends puts the entry back.
    let back: Vec<Change> = vec![
        Change::set(&key("player.tauon.name"), "Tauon"),
        Change::set(&key("player.tauon.match_patterns"), vec!["tauonmb"]),
    ];
    store::write(Some(conn), config, &back).unwrap();
    assert_eq!(
        toml_of(config)["player"]["tauon"]["name"].as_str(),
        Some("Tauon")
    );

    std::fs::write(
        config,
        format!("{SEED}allowed_players = [\"player:vlc\"] # beside\n"),
    )
    .unwrap();
    let allowed = run(
        Some(conn),
        Action::AllowAndShow {
            id: "player:cmus".into(),
            label: "cmus".into(),
            undo: Vec::new(),
        },
    );
    assert!(
        matches!(allowed, Reply::Allowed { result: Ok(_), .. }),
        "{mode}: {allowed:?}"
    );
    let file = toml_of(config);
    let rules: Vec<_> = file["allowed_players"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(rules, ["player:vlc", "player:cmus"], "{mode}");
    assert_eq!(file["player"]["cmus"]["ignore"].as_bool(), Some(false));
    kept(config, mode);
    assert!(std::fs::read_to_string(config)
        .unwrap()
        .contains("# beside"));
}

#[test]
fn entries_are_added_allowed_and_removed() {
    let bus = Bus::start();
    let home = bus.dir.join("home");
    std::env::set_var("XDG_CONFIG_HOME", &home);
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
    let config = config_path();
    assert!(config.starts_with(&home), "{}", config.display());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();

    let conn = bus.connect();
    scenario(&conn, &config, "stopped");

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
    while store::read_service(&conn).is_err() {
        assert!(asked.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(50));
    }
    scenario(&conn, &config, "running");

    let tested = run(
        Some(&conn),
        Action::TestPattern {
            kind: "player",
            pattern: "re:(".into(),
        },
    );
    assert!(
        matches!(&tested, Reply::Pattern { result: Ok(t), .. } if !t.valid),
        "{tested:?}"
    );
    let checked = run(
        Some(&conn),
        Action::CheckPicture {
            url: "http://127.0.0.1/a.png".into(),
        },
    );
    let Reply::Picture {
        result: Ok(check), ..
    } = checked
    else {
        panic!("{checked:?}");
    };
    assert!(!check.ok);
    assert!(check.error.unwrap().contains("private or local"));
}
