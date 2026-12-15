// The optional desktop integration test starts its own bus and socket.
// Run with cargo test --test artwork_publication -- --ignored
#[test]
#[ignore = "requires dbus-run-session, Python dbus and PyGObject"]
fn artwork_publication_over_ipc() {
    let keys: Vec<String> = ["Cached", "Slow", "Skip", "Timeout"]
        .map(|title| {
            mprisence::metadata::MetadataSource::cache_key_for_track(
                title,
                "file:///music/song.flac",
                "/track/1",
            )
        })
        .into();
    let status = std::process::Command::new("dbus-run-session")
        .args(["--", "python3", "tests/artwork_publication.py"])
        .arg(env!("CARGO_BIN_EXE_mprisence"))
        .args(&keys)
        .status()
        .unwrap();
    assert!(status.success());
}
