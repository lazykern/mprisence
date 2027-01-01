use std::fs;
use std::process::Command;

#[test]
fn failed_service_start_writes_once_to_stderr_and_to_service_log() {
    for rust_log in [None, Some("error")] {
        let label = rust_log.unwrap_or("unset");
        let root = std::env::temp_dir().join(format!(
            "mprisence-daemon-log-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let config = root.join("config");
        let state = root.join("state");
        for dir in [&home, &config, &state] {
            fs::create_dir_all(dir).unwrap();
        }
        let cfg_dir = config.join("mprisence");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("config.toml"), "broken = [\n").unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_mprisenced"));
        command
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", &state)
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        match rust_log {
            Some(value) => command.env("RUST_LOG", value),
            None => command.env_remove("RUST_LOG"),
        };

        let output = command.output().unwrap();
        assert!(!output.status.success(), "{label}: expected failure");

        let stderr = String::from_utf8_lossy(&output.stderr);
        let first_line = stderr.lines().next().unwrap_or("").trim();
        assert!(!first_line.is_empty(), "{label}: empty stderr");
        assert_eq!(
            stderr.matches(first_line).count(),
            1,
            "{label}: stderr duplicated error:\n{stderr}"
        );

        let log_path = state.join("mprisence/service.log");
        let log_text = fs::read_to_string(&log_path)
            .unwrap_or_else(|err| panic!("{label}: missing {}: {err}", log_path.display()));
        assert!(
            log_text.contains(" ERROR ") && log_text.contains(first_line),
            "{label}: service.log did not contain error:\n{log_text}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
