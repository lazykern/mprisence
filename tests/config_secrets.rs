//! The programs themselves, run on a broken file with everything logged.

#[path = "support/config_mistakes.rs"]
mod cases;

use std::fs;
use std::process::Command;

use cases::{assert_clean, mistakes};

#[test]
fn neither_the_command_line_nor_the_service_prints_a_key() {
    for case in mistakes() {
        let name = case.name;
        let home = std::env::temp_dir().join(format!(
            "mprisence-secrets-bin-{}-{}",
            std::process::id(),
            name.replace(' ', "-")
        ));
        let config = home.join("config/mprisence/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, &case.text).unwrap();

        let cli = env!("CARGO_BIN_EXE_mprisence");
        let service = env!("CARGO_BIN_EXE_mprisenced");
        for (program, args) in [
            (service, &[][..]),
            (cli, &["config"][..]),
            (cli, &["players", "list"]),
            (cli, &["players", "list", "--json"]),
            (cli, &["players", "enable", "vlc"]),
            (cli, &["players", "disable", "vlc"]),
            (cli, &["players", "add", "Mine", "--player", "mine"]),
            (cli, &["status"]),
            (cli, &["status", "--json"]),
        ] {
            // No bus and no display, so nothing outside the folder can be reached.
            let out = Command::new(program)
                .args(args)
                .env_clear()
                .env("RUST_LOG", "trace")
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("XDG_RUNTIME_DIR", home.join("run"))
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
                .output()
                .unwrap();
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_clean(name, &args.join(" "), &said);
            if args.is_empty() || args == ["config"] {
                assert!(!out.status.success(), "{name}: started on a broken file");
                assert!(said.contains("Invalid config"), "{name}: {said}");
                if case.line > 0 {
                    let line = format!("on line {}: ", case.line);
                    assert!(said.contains(&line), "{name}: {said}");
                }
            }
        }
        fs::remove_dir_all(&home).unwrap();
    }
}
