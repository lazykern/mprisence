use std::{ffi::OsString, fs};

use mprisence_desktop::{
    model::{AppSnapshot, ServiceConnection},
    report::{collect, render, ReportSnapshot},
    store,
};

struct Environment(Vec<(&'static str, Option<OsString>)>);

impl Environment {
    fn set(&mut self, name: &'static str, value: &str) {
        self.0.push((name, std::env::var_os(name)));
        std::env::set_var(name, value);
    }

    fn remove(&mut self, name: &'static str) {
        self.0.push((name, std::env::var_os(name)));
        std::env::remove_var(name);
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..).rev() {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
    }
}

#[test]
fn collection_uses_isolated_local_data_without_a_service() {
    let root = std::env::temp_dir().join(format!(
        "mprisence-report-collection-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home/alice");
    let state = root.join("state");
    let config = root.join("config");
    let data = root.join("data");
    let runtime = root.join("runtime");
    for directory in [&home, &state, &config, &data, &runtime] {
        fs::create_dir_all(directory).unwrap();
    }
    let log_dir = state.join("mprisence");
    fs::create_dir_all(&log_dir).unwrap();
    let cfg_dir = config.join("mprisence");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        concat!(
            "[cover.provider.imgbb]\n",
            "api_key = \"IMGBB_REAL_KEY_999\"\n",
            "[cover.provider.catbox]\n",
            "user_hash = \"CATBOX_HASH_888\"\n",
        ),
    )
    .unwrap();
    let home_text = home.to_str().unwrap();
    fs::write(
        log_dir.join("service.log"),
        format!("Song title {home_text}/Music/song.ogg IMGBB_REAL_KEY_999 CATBOX_HASH_888\n"),
    )
    .unwrap();
    fs::write(
        log_dir.join("bridge.log"),
        "Discord User https://imgbb.test/upload?key=imgbb-secret\n",
    )
    .unwrap();

    let mut environment = Environment(Vec::new());
    environment.set("HOME", home_text);
    environment.set("XDG_STATE_HOME", state.to_str().unwrap());
    environment.set("XDG_CONFIG_HOME", config.to_str().unwrap());
    environment.set("XDG_DATA_HOME", data.to_str().unwrap());
    environment.set("XDG_RUNTIME_DIR", runtime.to_str().unwrap());
    environment.set("USER", "alice");
    environment.remove("DBUS_SESSION_BUS_ADDRESS");
    environment.remove("APPIMAGE");
    environment.remove("APPDIR");

    let settings = store::read_file(&cfg_path).unwrap();
    let snap = AppSnapshot {
        connection: ServiceConnection::Stopped,
        settings: Some(settings),
        ..Default::default()
    };
    let mut report_snapshot = ReportSnapshot::from(&snap);
    report_snapshot
        .sensitive_values
        .extend(["Song title".into(), "Discord User".into()]);
    let report = render(&collect(report_snapshot));
    for private in [
        "Song title",
        "Discord User",
        home_text,
        "imgbb-secret",
        "IMGBB_REAL_KEY_999",
        "CATBOX_HASH_888",
    ] {
        assert!(!report.contains(private), "{private} remained in {report}");
    }
    assert!(report.contains("Service: off,"));
    assert!(report.contains("Browser setup: none"));
    assert!(!report.contains("Discord:"));
    assert!(!report.contains("Players:"));
    assert!(!report.contains("No warnings or errors."));

    fs::write(
        &cfg_path,
        concat!(
            "[cover.provider.imgbb]\n",
            "# api_key = \"COMMENTED_WORD\"\n",
            "api_key = \"BROKEN_IMGBB_KEY_777\"\n",
            "[cover.provider.catbox]\n",
            "user_hash = \"BROKEN_CATBOX_HASH_666\"\n",
            "this is not valid toml = [\n",
        ),
    )
    .unwrap();
    fs::write(
        log_dir.join("service.log"),
        "BROKEN_IMGBB_KEY_777 BROKEN_CATBOX_HASH_666 COMMENTED_WORD\n",
    )
    .unwrap();
    let broken_settings = store::read_file(&cfg_path).unwrap();
    let broken_snap = AppSnapshot {
        connection: ServiceConnection::Stopped,
        settings: Some(broken_settings),
        ..Default::default()
    };
    let broken_report = render(&collect(ReportSnapshot::from(&broken_snap)));
    for private in ["BROKEN_IMGBB_KEY_777", "BROKEN_CATBOX_HASH_666"] {
        assert!(
            !broken_report.contains(private),
            "{private} remained in {broken_report}"
        );
    }
    assert!(
        broken_report.contains("COMMENTED_WORD"),
        "commented key line must be skipped: {broken_report}"
    );

    let older = render(&collect(ReportSnapshot {
        service_version: Some("1.11.1".into()),
        connection: ServiceConnection::OlderRunning,
        ..Default::default()
    }));
    assert!(older.contains(", service 1.11.1,"));
    assert!(older.contains("Service: older version running,"));
    drop(environment);
    fs::remove_dir_all(root).unwrap();
}
