//! The red banner over a broken file.

#[path = "../../tests/support/config_mistakes.rs"]
mod cases;

use std::fs;
use std::time::Instant;

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use mprisence_desktop::app::View;
use mprisence_desktop::ipc::read_config_file;
use mprisence_desktop::model::{AppSnapshot, ServiceConnection, ServiceState};
use mprisence_desktop::store::read_file;

use cases::{assert_clean, mistakes, MARK};

#[test]
fn the_banner_and_what_it_is_made_from_never_hold_a_key() {
    for case in mistakes() {
        let name = case.name;
        let dir = std::env::temp_dir().join(format!(
            "mprisence-secrets-app-{}-{}",
            std::process::id(),
            name.replace(' ', "-")
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, &case.text).unwrap();

        // An older service quotes the file in what it says.
        let state = ServiceState {
            format: 1,
            config_path: path.display().to_string(),
            config_error: Some(format!("config.toml has a syntax error: {MARK}")),
            ..Default::default()
        };
        let file = read_config_file(Some(&state));
        assert_clean(name, "ConfigFile", &format!("{file:?}"));
        let broken = file.broken.clone().expect(name);
        assert_clean(name, "detail", &broken.detail());
        if case.line > 0 {
            assert!(
                broken
                    .detail()
                    .starts_with(&format!("Line {}: ", case.line)),
                "{name}: {}",
                broken.detail()
            );
        }
        let settings = read_file(&path).map(|s| format!("{s:?}"));
        assert_clean(name, "settings", &settings.unwrap_or_else(|e| e));

        let mut snapshot = AppSnapshot {
            connection: ServiceConnection::Stopped,
            ..Default::default()
        };
        snapshot.config = file;
        let detail = broken.detail();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1000.0, 900.0))
            .build_ui_state(
                |ui, view: &mut View| {
                    ui.ctx()
                        .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                    view.show(ui, Instant::now());
                },
                View::new(snapshot),
            );
        harness.run();
        harness.get_by_label(&detail);
        for secret in [MARK, "918273645"] {
            assert!(harness.query_by_label_contains(secret).is_none(), "{name}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
