//! Undo through the app's store, with the service stopped, running, and changing in between. One
//! test, because the paths come from the environment.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Bus;
use dbus::blocking::Connection;
use mprisence::config::{edit::config_path, Config, ConfigManager};
use mprisence::{dbus_api, service};
use mprisence_desktop::store::{self, key, Change};
use serde_json::json;

const SEED: &str = "interval = 2000 # ms\n\n[cover.provider.imgbb]\napi_key = \"IMGBBSECRET\"\n\n\
    # my player\n[player.mine] # header\n# inside\nname = \"Mine\" # beside\n\
    match_patterns = [\"mine\"]\n# trailing\n\n\
    # my site\n[web_player.mine]\nmatch_patterns = [\"mine.example\"] # beside\n\n\
    [cover.provider.catbox]\nuser_hash = \"CATBOXSECRET\"\n";

struct Service {
    runtime: tokio::runtime::Runtime,
    running: Option<(Arc<dbus::nonblock::SyncConnection>, dbus_api::DbusHandle)>,
}

impl Service {
    fn set(&mut self, conn: &Connection, on: bool) {
        if let Some((served, handle)) = self.running.take() {
            let bus = dbus::nonblock::Proxy::new(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                Duration::from_secs(5),
                served.clone(),
            );
            let _: (u32,) = self
                .runtime
                .block_on(bus.method_call(
                    "org.freedesktop.DBus",
                    "ReleaseName",
                    (service::BUS_NAME,),
                ))
                .unwrap();
            drop(handle);
        }
        if on {
            let served = self
                .runtime
                .block_on(service::claim_bus_name())
                .owner()
                .expect("the service name on the private bus");
            let manager = Arc::new(ConfigManager::new_with_config(Config::default()));
            let _entered = self.runtime.enter();
            let handle = dbus_api::start_server(served.clone(), manager);
            self.running = Some((served, handle));
        }
        let asked = Instant::now();
        while store::read_service(conn).is_ok() != on {
            assert!(asked.elapsed() < Duration::from_secs(5), "service {on}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn undo_gives_back_the_file_whatever_the_service_did_in_between() {
    let bus = Bus::start();
    let home = bus.dir.join("home");
    std::env::set_var("XDG_CONFIG_HOME", &home);
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
    let config = config_path();
    assert!(config.starts_with(&home), "{}", config.display());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();

    let conn = bus.connect();
    let mut service = Service {
        runtime: tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
        running: None,
    };
    let text = || std::fs::read_to_string(&config).unwrap();
    let conn = &conn;

    // (running at the change, running at the undo); a restart is running on both sides.
    for (first, then) in [(false, false), (true, true), (false, true), (true, false)] {
        let mode = format!("{first} then {then}");
        let switch = |service: &mut Service| service.set(conn, then);

        for (website, name) in [(false, "mine"), (true, "mine")] {
            std::fs::write(&config, SEED).unwrap();
            service.set(conn, first);
            let token = store::remove_source(Some(conn), website, name)
                .unwrap()
                .expect("a token");
            assert!(!token.contains("SECRET"), "{token}");
            assert_ne!(text(), SEED);
            switch(&mut service);
            store::undo(Some(conn), &config, &token, &[]).unwrap_or_else(|e| panic!("{mode}: {e}"));
            assert_eq!(text(), SEED, "{mode}");

            service.set(conn, first);
            let token = store::remove_source(Some(conn), website, name)
                .unwrap()
                .expect("a token");
            let changed = text().replace("2000", "3000");
            std::fs::write(&config, &changed).unwrap();
            switch(&mut service);
            store::undo(Some(conn), &config, &token, &[]).unwrap_or_else(|e| panic!("{mode}: {e}"));
            assert_eq!(text(), SEED.replace("2000", "3000"), "{mode}");

            let again = store::undo(Some(conn), &config, &token, &[]).unwrap_err();
            assert!(again.contains("could not be undone"), "{again}");
            assert_eq!(text(), SEED.replace("2000", "3000"), "{mode}");
        }

        for (dotted, change) in [
            ("player.mine.name", None),
            ("player.mine.name", Some(json!("New"))),
            ("web_player.mine.match_patterns", None),
        ] {
            let path = key(dotted);
            std::fs::write(&config, SEED).unwrap();
            service.set(conn, first);
            let before = store::read_file(&config).unwrap();
            let back = [before.inverse(&path).unwrap()];
            let change = match change {
                Some(value) => Change::set(&path, value),
                None => Change::reset(&path),
            };
            let token = store::write(Some(conn), &config, &[change])
                .unwrap()
                .expect("a token");
            switch(&mut service);
            store::undo(Some(conn), &config, &token, &back)
                .unwrap_or_else(|e| panic!("{mode} {dotted}: {e}"));
            assert_eq!(text(), SEED, "{mode} {dotted}");
        }
    }

    // Allowing a player changes a list the user may have commented.
    let allowing = "allowed_players = [\n  \"player:vlc\", # mine\n  # more later\n]\n\
                    [player.cmus]\nignore = true # not now\n";
    for on in [false, true] {
        std::fs::write(&config, allowing).unwrap();
        service.set(conn, on);
        let before = store::read_file(&config).unwrap();
        let back: Vec<Change> = ["allowed_players", "player.cmus.ignore"]
            .iter()
            .map(|p| before.inverse(&key(p)).unwrap())
            .collect();
        let allowed = store::allow_and_show(Some(conn), "player:cmus").unwrap();
        assert_ne!(text(), allowing);
        let token = allowed.undo.expect("a token");
        store::undo(Some(conn), &config, &token, &back).unwrap();
        assert_eq!(text(), allowing, "{on}");
    }

    // What was changed again by hand is newer than what undo holds.
    for on in [false, true] {
        service.set(conn, on);
        let refused = |token: String, back: &[Change], from: &str, to: &str| {
            let changed = text().replace(from, to);
            std::fs::write(&config, &changed).unwrap();
            let error = store::undo(Some(conn), &config, &token, back).unwrap_err();
            assert!(error.contains("changed in config.toml"), "{on}: {error}");
            assert_eq!(text(), changed, "{on}");
        };

        let path = key("player.mine.name");
        let back = [Change::set(&path, "Mine")];
        for (change, from, to) in [
            (Change::set(&path, "New"), "\"New\"", "\"Hand\""),
            (
                Change::reset(&path),
                "# header\n",
                "# header\nname = \"Hand\"\n",
            ),
        ] {
            std::fs::write(&config, SEED).unwrap();
            let token = store::write(Some(conn), &config, &[change])
                .unwrap()
                .expect("a token");
            refused(token, &back, from, to);
        }

        std::fs::write(&config, SEED).unwrap();
        let back = [Change::reset(&key("player.mine.name"))];
        let token = store::remove_source(Some(conn), false, "mine")
            .unwrap()
            .expect("a token");
        refused(
            token,
            &back,
            "# my site",
            "[player.mine]\nname = \"Hand\"\n# my site",
        );

        std::fs::write(&config, allowing).unwrap();
        let back = [Change::reset(&key("player.cmus.ignore"))];
        let allowed = store::allow_and_show(Some(conn), "player:cmus").unwrap();
        let token = allowed.undo.expect("a token");
        refused(token, &back, "ignore = false", "ignore = true");
    }

    // A restart between the two.
    std::fs::write(&config, SEED).unwrap();
    service.set(conn, true);
    let token = store::remove_source(Some(conn), false, "mine")
        .unwrap()
        .expect("a token");
    service.set(conn, true);
    store::undo(Some(conn), &config, &token, &[]).unwrap();
    assert_eq!(text(), SEED);
}
