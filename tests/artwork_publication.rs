// The optional desktop integration test starts its own bus and socket.
// Run with cargo test --test artwork_publication -- --ignored
#[test]
#[ignore = "requires dbus-run-session, Python dbus and PyGObject"]
fn artwork_publication_over_ipc() {
    let status = std::process::Command::new("dbus-run-session")
        .args(["--", "python3", "tests/artwork_publication.py"])
        .arg(env!("CARGO_BIN_EXE_mprisence"))
        .args(["Cached", "Slow", "Skip", "Timeout"].map(|title| {
            blake3::hash(format!("title:{title}").as_bytes())
                .to_hex()
                .to_string()
        }))
        .status()
        .unwrap();
    assert!(status.success());
}
