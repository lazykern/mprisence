use std::process::{Command, Output};

/// No display and no bus, so a regression cannot open a window or reach a running app.
fn run(arg: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mprisence-desktop"))
        .arg(arg)
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("XDG_RUNTIME_DIR", "/nonexistent")
        .output()
        .unwrap()
}

#[test]
fn help_and_version_print_and_exit_without_a_desktop() {
    let version = format!("mprisence-desktop {}\n", mprisence::VERSION);
    for (arg, start) in [
        ("--help", "Usage: mprisence-desktop"),
        ("-h", "Usage: mprisence-desktop"),
        ("--version", version.as_str()),
        ("-V", version.as_str()),
    ] {
        let out = run(arg);
        assert_eq!(out.status.code(), Some(0), "{arg}");
        assert!(String::from_utf8_lossy(&out.stdout).starts_with(start));
        assert!(out.stderr.is_empty(), "{arg}");
    }
}

#[test]
fn an_unknown_argument_is_refused() {
    let out = run("--bogus");
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "mprisence-desktop: unknown argument '--bogus'. Try --help.\n"
    );
}
