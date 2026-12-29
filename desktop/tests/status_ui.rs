use std::sync::Arc;
use std::time::Instant;

use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence_desktop::app::StatusView;
use mprisence_desktop::bidi::reorder_for_display;
use mprisence_desktop::model::{
    ActivityInfo, AppSnapshot, ColorScheme, DiscordAnswer, PlayerRow, PowerTransition,
    ServiceConnection, ServiceState, TrayStatus, UiAction,
};

fn build_harness(snap: AppSnapshot, width: f32, height: f32) -> Harness<'static, StatusView> {
    let view = StatusView::new(snap);
    Harness::builder()
        .with_size(egui::vec2(width, height))
        .build_ui_state(
            |ui, view: &mut StatusView| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                let _ = view.show(ui, Instant::now());
            },
            view,
        )
}

fn playing_snapshot() -> AppSnapshot {
    AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            format: 1,
            version: "1.11.1".into(),
            config_path: "/home/user/.config/mprisence/config.toml".into(),
            config_error: None,
            config_writable: true,
            discord_connected: true,
            activities: vec![ActivityInfo {
                player_id: Some("web:youtube_music".into()),
                player_name: "YouTube Music".into(),
                activity_type: "listening".into(),
                details: "夜に駆ける".into(),
                state: "YOASOBI".into(),
                large_text: "THE BOOK (2021)".into(),
                position_ms: Some(98_000),
                duration_ms: Some(261_000),
                playback_state: "playing".into(),
                discord_status: Some(DiscordAnswer::Accepted),
                ..Default::default()
            }],
        }),
        state_fetched_at: Some(Instant::now()),
        players: vec![
            PlayerRow {
                id: "web:youtube_music".into(),
                name: "YouTube Music".into(),
                kind: "website".into(),
                title: Some("夜に駆ける".into()),
                state: Some("playing".into()),
                shown: true,
                running: true,
                ..Default::default()
            },
            PlayerRow {
                id: "player:strawberry".into(),
                name: "Strawberry".into(),
                kind: "player".into(),
                title: Some("ถ้าเราเจอกันอีก (Until Then) ✨".into()),
                state: Some("paused".into()),
                shown: true,
                running: true,
                ..Default::default()
            },
            PlayerRow {
                id: "new-web:example.com".into(),
                name: "example.com".into(),
                kind: "website".into(),
                title: Some("Track: שלום / مرحبا (v2)".into()),
                state: Some("playing".into()),
                shown: false,
                running: true,
                ..Default::default()
            },
        ],
        theme: ColorScheme::Light,
        tray: TrayStatus::Available,
        show_tray_icon: true,
        ..Default::default()
    }
}

#[test]
fn playing_state_renders_multilingual_text_and_controls() {
    let mut harness = build_harness(playing_snapshot(), 700.0, 640.0);
    harness
        .ctx
        .add_font_provider(Arc::new(egui_system_font_provider_stub::noop_or_default()));
    harness.run();

    // Header switch exists with accessible name and no Players/Settings tabs
    let sw = harness.get_by_role_and_label(Role::Switch, "Show on Discord");
    assert!(sw.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True));
    assert!(harness.query_by_label("Players").is_none());
    assert!(harness.query_by_label("Settings").is_none());

    // Multilingual track titles & status labels (track title appears on card + row)
    assert_eq!(harness.query_all_by_label("夜に駆ける").count(), 2);
    assert!(harness
        .query_by_label("ถ้าเราเจอกันอีก (Until Then) ✨")
        .is_some());
    assert!(harness.query_by_label("On Discord").is_some());
    assert!(harness.query_by_label("Paused").is_some());
    assert!(harness.query_by_label("New").is_some());

    // Mixed BiDi text is reordered for display
    let reordered = reorder_for_display("Track: שלום / مرحبا (v2)").into_owned();
    assert!(harness.query_by_label(&reordered).is_some());

    // Player checkboxes have accessible names
    assert!(harness
        .query_by_role_and_label(Role::CheckBox, "Show YouTube Music on Discord")
        .is_some());
    assert!(harness
        .query_by_role_and_label(Role::CheckBox, "Show Strawberry on Discord")
        .is_some());
}

#[test]
fn nothing_playing_state() {
    let snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            discord_connected: true,
            config_writable: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label("Nothing playing").is_some());
    assert!(harness.query_by_label("No players are open.").is_some());
}

#[test]
fn mprisence_off_state() {
    let snap = AppSnapshot {
        connection: ServiceConnection::Stopped,
        ..Default::default()
    };
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness
        .query_by_label("Off. Nothing shows on Discord.")
        .is_some());
    let sw = harness.get_by_role_and_label(Role::Switch, "Show on Discord");
    assert!(sw.accesskit_node().toggled() == Some(egui::accesskit::Toggled::False));
}

#[test]
fn discord_closed_state() {
    let snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            discord_connected: false,
            config_writable: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness
        .query_by_label("Cannot connect to Discord. Is it open?")
        .is_some());
}

#[test]
fn broken_config_state_shows_actions() {
    let snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            config_path: "/tmp/nonexistent-config.toml".into(),
            config_error: Some("invalid boolean at line 14".into()),
            config_writable: true,
            discord_connected: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label("Open file").is_some());
    assert!(harness.query_by_label("Check again").is_some());
    assert!(harness.query_by_label("Back up and use defaults").is_some());
}

#[test]
fn transition_labels_starting_and_stopping() {
    let mut snap = playing_snapshot();
    snap.transition = Some(PowerTransition::Stopping);
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label("Stopping…").is_some());

    let mut snap2 = AppSnapshot {
        connection: ServiceConnection::Stopped,
        transition: Some(PowerTransition::Starting),
        ..Default::default()
    };
    snap2.theme = ColorScheme::Dark;
    let mut harness2 = build_harness(snap2, 480.0, 500.0);
    harness2.run();
    assert!(harness2.query_by_label("Starting…").is_some());
}

#[test]
fn tray_unavailable_notes() {
    let mut snap = playing_snapshot();
    snap.tray = TrayStatus::UnavailableGnome;
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness
        .query_by_label("This desktop needs an extension to show tray icons.")
        .is_some());
    assert!(harness.query_by_label("Get the extension").is_some());

    let mut snap2 = playing_snapshot();
    snap2.tray = TrayStatus::UnavailableOther;
    let mut harness2 = build_harness(snap2, 700.0, 500.0);
    harness2.run();
    assert!(harness2
        .query_by_label("This desktop does not show tray icons.")
        .is_some());
}

#[test]
fn switch_and_checkbox_emit_actions() {
    let captured = std::rc::Rc::new(std::cell::RefCell::new(Vec::<UiAction>::new()));
    let cap_in = captured.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 640.0))
        .build_ui_state(
            move |ui, view: &mut StatusView| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                let out = view.show(ui, Instant::now());
                cap_in.borrow_mut().extend(out);
            },
            StatusView::new(playing_snapshot()),
        );
    harness.run();

    harness
        .get_by_role_and_label(Role::Switch, "Show on Discord")
        .click();
    harness.run();
    assert!(captured.borrow().contains(&UiAction::TogglePower(false)));

    captured.borrow_mut().clear();
    harness
        .get_by_role_and_label(Role::CheckBox, "Show YouTube Music on Discord")
        .click();
    harness.run();
    assert!(captured.borrow().contains(&UiAction::TogglePlayer {
        id: "web:youtube_music".into(),
        shown: false,
    }));
}

#[test]
fn never_shows_on_discord_when_service_omits_player_id_and_status() {
    let mut snap = playing_snapshot();
    let act = &mut snap.state.as_mut().unwrap().activities[0];
    act.player_id = None;
    act.discord_status = None;
    let mut harness = build_harness(snap, 700.0, 640.0);
    harness.run();
    assert!(harness.query_by_label("On Discord").is_none());
}

mod egui_system_font_provider_stub {
    use egui::epaint::text::{FallbackRequest, FontInsert, FontProvider};
    pub struct Noop;
    impl FontProvider for Noop {
        fn font_for(&self, _request: &FallbackRequest<'_>) -> Option<FontInsert> {
            None
        }
    }
    pub fn noop_or_default() -> Noop {
        Noop
    }
}
