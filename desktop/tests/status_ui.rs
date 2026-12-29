use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence_desktop::app::View;
use mprisence_desktop::bidi::reorder_for_display;
use mprisence_desktop::cover::CoverCache;
use mprisence_desktop::model::{
    ActivityInfo, AppSnapshot, BrokenConfig, ColorScheme, DiscordAnswer, PlayerRow,
    PowerTransition, ServiceConnection, ServiceState, TrayStatus, UiAction,
};
use mprisence_desktop::store::{key, Change};

fn build_harness(snap: AppSnapshot, width: f32, height: f32) -> Harness<'static, View> {
    let view = View::new(snap);
    Harness::builder()
        .with_size(egui::vec2(width, height))
        .build_ui_state(
            |ui, view: &mut View| {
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
            config_error_line: None,
            config_writable: true,
            discord_connected: true,
            activities: vec![ActivityInfo {
                player_id: "web:youtube_music".into(),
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

    // Header switch exists with accessible name
    let sw = harness.get_by_role_and_label(Role::Switch, "Show on Discord");
    assert!(sw.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True));
    for tab in ["Status", "Players", "Settings"] {
        harness.get_by_role_and_label(Role::Tab, tab);
    }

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

fn running(discord_connected: bool) -> AppSnapshot {
    AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            format: 1,
            discord_connected,
            config_writable: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn in_state(connection: ServiceConnection) -> AppSnapshot {
    AppSnapshot {
        connection,
        ..Default::default()
    }
}

#[test]
fn nothing_open_is_said_once() {
    let mut harness = build_harness(running(true), 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label("No players are open.").is_some());
    assert!(harness.query_by_label("Nothing playing").is_none());
    assert!(harness.query_by_label("Open now").is_none());
    assert!(harness.query_by_label("Preview").is_none());
}

#[test]
fn off_is_said_once() {
    let mut harness = build_harness(in_state(ServiceConnection::Stopped), 700.0, 500.0);
    harness.run();
    assert_eq!(
        harness
            .query_all_by_label("Off. Nothing shows on Discord.")
            .count(),
        1
    );
    assert!(harness
        .query_by_label_contains("to see open players")
        .is_none());
    assert!(harness.query_by_label_contains("Nothing showing").is_none());
    assert!(harness.query_by_label("Open now").is_none());
    let sw = harness.get_by_role_and_label(Role::Switch, "Show on Discord");
    assert!(sw.accesskit_node().toggled() == Some(egui::accesskit::Toggled::False));
}

#[test]
fn only_a_missing_service_reads_as_off() {
    for (connection, message) in [
        (ServiceConnection::NoAnswer, "mprisence is not answering."),
        (
            ServiceConnection::Unreadable,
            "This window cannot read what mprisence sends.",
        ),
        (
            ServiceConnection::OlderRunning,
            "An older version of mprisence is still running.",
        ),
    ] {
        let mut harness = build_harness(in_state(connection), 700.0, 500.0);
        harness.run();
        assert!(harness.query_by_label(message).is_some(), "{message}");
        assert!(harness.query_by_label_contains("Off.").is_none());
        let sw = harness.get_by_role_and_label(Role::Switch, "Show on Discord");
        assert!(sw.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True));
    }
}

#[test]
fn an_older_version_restarts_only_on_click() {
    let (mut harness, actions) = recording(in_state(ServiceConnection::OlderRunning), 700.0);
    harness.run();
    assert!(actions.borrow().is_empty());
    harness.get_by_label("Restart mprisence").click();
    harness.run();
    assert_eq!(actions.borrow().as_slice(), [UiAction::RestartService]);
}

#[test]
fn discord_closed_is_said_once() {
    let mut harness = build_harness(running(false), 700.0, 500.0);
    harness.run();
    assert_eq!(
        harness
            .query_all_by_label("Cannot connect to Discord. Is it open?")
            .count(),
        1
    );
    assert!(harness.query_by_label("Preview").is_none());
    assert!(harness.query_by_label_contains("Nothing playing").is_none());
}

fn broken() -> Option<BrokenConfig> {
    Some(BrokenConfig {
        editable: false,
        message: "config.toml has a syntax error on line 14: x".into(),
        line: Some(14),
        snippet: Some("14   show_icon = ture".into()),
    })
}

#[test]
fn broken_config_is_said_once_with_actions() {
    for connection in [ServiceConnection::Running, ServiceConnection::Stopped] {
        let mut snap = running(true);
        snap.connection = connection;
        snap.config.broken = broken();
        let mut harness = build_harness(snap, 700.0, 500.0);
        harness.run();
        assert_eq!(
            harness
                .query_all_by_label_contains("has a mistake on line 14")
                .count(),
            1
        );
        assert!(harness.query_by_label_contains("needs a fix").is_none());
        assert!(harness.query_by_label_contains("Off.").is_none());
        assert!(harness.query_by_label("14   show_icon = ture").is_some());
        assert!(harness.query_by_label("Open file").is_some());
        assert!(harness.query_by_label("Check again").is_some());
        assert!(harness.query_by_label("Back up and use defaults").is_some());
    }
}

#[test]
fn transition_labels_starting_and_stopping() {
    let mut snap = playing_snapshot();
    snap.transition = Some(PowerTransition::Stopping);
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label("Stopping…").is_some());

    let mut snap2 = in_state(ServiceConnection::Stopped);
    snap2.transition = Some(PowerTransition::Starting);
    snap2.theme = ColorScheme::Dark;
    let mut harness2 = build_harness(snap2, 480.0, 500.0);
    harness2.run();
    assert!(harness2.query_by_label("Starting…").is_some());
}

#[test]
fn tray_note_needs_the_tray_and_can_be_closed() {
    let note = "This desktop needs an extension to show tray icons.";
    let mut snap = playing_snapshot();
    snap.tray = TrayStatus::UnavailableGnome;
    let mut harness = build_harness(snap.clone(), 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label(note).is_none());

    snap.tray_running = true;
    let mut harness = build_harness(snap.clone(), 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label(note).is_some());
    assert!(harness.query_by_label("Get the extension").is_some());
    assert!(harness.query_by_label("Close").is_some());

    snap.tray_note_closed = true;
    let mut harness = build_harness(snap.clone(), 700.0, 500.0);
    harness.run();
    assert!(harness.query_by_label(note).is_none());

    snap.tray_note_closed = false;
    snap.tray_running = false;
    snap.tray_wanted = true;
    snap.tray = TrayStatus::UnavailableOther;
    let mut harness = build_harness(snap, 700.0, 500.0);
    harness.run();
    assert!(harness
        .query_by_label("This desktop does not show tray icons.")
        .is_some());
}

type Actions = std::rc::Rc<std::cell::RefCell<Vec<UiAction>>>;

fn recording(snap: AppSnapshot, width: f32) -> (Harness<'static, View>, Actions) {
    let captured = Actions::default();
    let cap_in = captured.clone();
    let harness = Harness::builder()
        .with_size(egui::vec2(width, 640.0))
        .build_ui_state(
            move |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                let out = view.show(ui, Instant::now());
                cap_in.borrow_mut().extend(out);
            },
            View::new(snap),
        );
    (harness, captured)
}

#[test]
fn switch_and_checkbox_emit_actions() {
    let (mut harness, captured) = recording(playing_snapshot(), 700.0);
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
    assert!(harness
        .query_by_label("Ticked players show on Discord.")
        .is_some());
}

fn activity(id: &str, name: &str, duration_ms: u64) -> ActivityInfo {
    ActivityInfo {
        player_id: id.into(),
        player_name: name.into(),
        activity_type: "listening".into(),
        details: format!("Song by {name}"),
        state: "Artist".into(),
        large_text: "Album".into(),
        position_ms: Some(1_000),
        duration_ms: Some(duration_ms),
        playback_state: "playing".into(),
        ..Default::default()
    }
}

fn two_playing() -> AppSnapshot {
    let mut snap = playing_snapshot();
    snap.state.as_mut().unwrap().activities.push(activity(
        "player:strawberry",
        "Strawberry",
        200_000,
    ));
    snap
}

#[test]
fn the_picker_needs_two_players() {
    let mut harness = build_harness(playing_snapshot(), 700.0, 640.0);
    harness.run();
    assert!(harness.query_by_label("Preview player").is_none());

    let mut harness = build_harness(two_playing(), 700.0, 640.0);
    harness.run();
    assert!(harness.query_by_label("Preview player").is_some());
}

#[test]
fn the_previewed_player_is_kept_when_another_starts() {
    let mut harness = build_harness(two_playing(), 700.0, 640.0);
    harness.run();
    harness
        .get_by_role_and_label(Role::Button, "Preview Strawberry")
        .click();
    harness.run();
    assert!(harness.query_by_label("Listening to Strawberry").is_some());

    harness
        .state_mut()
        .snapshot
        .state
        .as_mut()
        .unwrap()
        .activities
        .insert(0, activity("player:mpv", "mpv", 90_000));
    harness.run();
    assert!(harness.query_by_label("Listening to Strawberry").is_some());
}

#[test]
fn edges_line_up() {
    for (width, edge) in [(480.0, 12.0), (700.0, 16.0), (1000.0, 16.0)] {
        let mut snap = two_playing();
        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.duration_ms = Some(3 * 3_600_000 + 61_000);
        act.position_ms = Some(3_600_000 + 5_000);
        let mut harness = build_harness(snap, width, 700.0);
        harness.run();
        let at = |key: &str| {
            *harness
                .state()
                .layout
                .get(key)
                .unwrap_or_else(|| panic!("{key} at {width}"))
        };
        let window = at("window");
        let at = |key: &str| at(key).translate(-window.min.to_vec2());
        let width = window.width();
        let near = |a: f32, b: f32, what: &str| {
            assert!((a - b).abs() < 0.6, "{what} at {width}: {a} vs {b}");
        };
        let wide = width >= 820.0;
        let right = width - edge;
        let column = if wide { 350.0 + 1.0 + edge } else { edge };

        near(at("tab").left(), edge, "tab");
        near(at("switch").right(), right, "switch");
        near(at("preview_heading").left(), edge, "preview heading");
        near(at("card").left(), edge, "card");
        near(at("open_heading").left(), column, "open heading");
        near(
            at("player_settings").right(),
            at("card").right(),
            "button end",
        );
        near(
            at("picker").right(),
            at("player_settings").left() - 8.0,
            "picker end",
        );
        if width <= 560.0 {
            near(at("card").right(), right, "narrow card");
        }
        near(
            at("time_end").right(),
            at("card").right() - 20.0,
            "end time",
        );
        near(
            at("card_header").left() - at("card").left(),
            20.0,
            "left pad",
        );
        near(at("card_header").top() - at("card").top(), 13.0, "top pad");
        near(
            at("card").bottom() - at("part:time").bottom(),
            13.0,
            "bottom pad",
        );
        if wide {
            near(
                at("preview_heading").center().y,
                at("open_heading").center().y,
                "heading baseline",
            );
            near(
                at("preview_heading").height(),
                at("open_heading").height(),
                "heading size",
            );
        }
        for id in ["web:youtube_music", "player:strawberry"] {
            let check = at(&format!("row_check:{id}"));
            let icon = at(&format!("row_icon:{id}"));
            let text = at(&format!("row_text:{id}"));
            let highlight = at(&format!("row_highlight:{id}"));
            near(check.left(), column, "checkbox");
            near(check.center().y, icon.center().y, "icon centre");
            near(check.center().y, text.center().y, "text centre");
            near(highlight.left(), column - 8.0, "highlight left");
            near(highlight.right(), right + 8.0, "highlight right");
            near(at(&format!("row_status:{id}")).right(), right, "status");
        }
        let end = at("time_end");
        assert!(end.width() > 30.0);
    }
}

#[test]
fn pictures_load_off_the_drawing_thread_once_per_link() {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let calls = Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
    let seen = calls.clone();
    let drawing = std::thread::current().id();

    let mut snap = playing_snapshot();
    snap.state.as_mut().unwrap().activities[0].cover_url = Some("https://example.com/c.png".into());
    let mut view = View::new(snap);
    view.cover_cache = CoverCache::with_loader(Arc::new(move |url| {
        let off_thread = std::thread::current().id() != drawing;
        seen.lock().unwrap().push((url.to_owned(), off_thread));
        let _ = wait.lock().unwrap().recv();
        Some(egui::ColorImage::filled([2, 2], egui::Color32::RED))
    }));
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 640.0))
        .build_ui_state(
            |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                let _ = view.show(ui, Instant::now());
            },
            view,
        );
    for _ in 0..5 {
        harness.step();
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [("https://example.com/c.png".to_owned(), true)]
    );
    release.send(()).unwrap();
}

#[test]
fn never_shows_on_discord_without_an_answer_from_discord() {
    let mut snap = playing_snapshot();
    snap.state.as_mut().unwrap().activities[0].discord_status = None;
    let mut harness = build_harness(snap, 700.0, 640.0);
    harness.run();
    assert!(harness.query_by_label("On Discord").is_none());
}

#[test]
fn rows_with_a_status_do_not_overlap() {
    for width in [480.0, 700.0, 1000.0] {
        let mut harness = build_harness(playing_snapshot(), width, 700.0);
        harness.run();
        let layout = &harness.state().layout;
        let rows = [
            "web:youtube_music",
            "player:strawberry",
            "new-web:example.com",
        ]
        .map(|id| layout[&format!("row_highlight:{id}")]);
        assert!(layout.contains_key("row_status:web:youtube_music"));
        for pair in rows.windows(2) {
            assert!(
                pair[1].top() >= pair[0].bottom() + 3.0,
                "rows overlap at {width}: {pair:?}"
            );
        }
    }
}

#[test]
fn a_switch_in_an_unknown_state_cannot_be_clicked() {
    let (mut harness, actions) = recording(in_state(ServiceConnection::Connecting), 700.0);
    harness.run();
    harness
        .get_by_role_and_label(Role::Switch, "Show on Discord")
        .click();
    harness.run();
    assert!(actions.borrow().is_empty());
}

#[test]
fn the_card_says_why_discord_refused() {
    let mut snap = playing_snapshot();
    let act = &mut snap.state.as_mut().unwrap().activities[0];
    act.discord_status = Some(DiscordAnswer::Refused);
    act.discord_error = Some("code 4000: Invalid Payload".into());
    let mut harness = build_harness(snap, 700.0, 640.0);
    harness.run();
    assert!(harness
        .query_by_label("Discord refused it: Invalid Payload")
        .is_some());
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

fn streaming_off(id: &str, shown: bool) -> AppSnapshot {
    let mut snap = running(true);
    snap.players = vec![PlayerRow {
        id: id.into(),
        name: "Spotify".into(),
        kind: "player".into(),
        title: Some("A song".into()),
        state: Some("playing".into()),
        shown,
        running: true,
        blocked_option: Some("allow_streaming".into()),
        ..Default::default()
    }];
    snap.settings = Some(Default::default());
    snap
}

fn acting(snap: AppSnapshot) -> (Harness<'static, View>, Rc<RefCell<Vec<UiAction>>>) {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(480.0, 720.0))
        .build_ui_state(
            move |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                recorded.borrow_mut().extend(view.show(ui, Instant::now()));
            },
            View::new(snap),
        );
    harness.run();
    (harness, actions)
}

#[test]
fn a_ticked_player_with_online_music_off_says_so_and_can_turn_it_on() {
    let (mut harness, actions) = acting(streaming_off("player:spotify", true));
    harness.get_by_label("Online music is off for this player");
    harness.get_by_label("Spotify is playing");
    harness.get_by_label("Online music is off for this player.");
    assert!(harness.query_by_label("Nothing playing").is_none());
    let check = harness.get_by_role_and_label(Role::CheckBox, "Show Spotify on Discord");
    assert!(!check.accesskit_node().is_disabled());
    assert_eq!(
        check.accesskit_node().toggled(),
        Some(egui::accesskit::Toggled::True)
    );

    harness
        .get_by_role_and_label(Role::Button, "Turn on online music for Spotify")
        .click();
    harness.run();
    let sent: Vec<_> = actions
        .borrow()
        .iter()
        .filter_map(|a| match a {
            UiAction::Write { changes, .. } => Some(changes.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [vec![Change::set(
            &key("player.spotify.allow_streaming"),
            true
        )]]
    );
}

#[test]
fn a_website_with_detection_off_says_so_and_can_turn_it_on() {
    let mut snap = streaming_off("new-web:radio.test", false);
    snap.players[0].name = "radio.test".into();
    snap.players[0].kind = "website".into();
    snap.players[0].blocked_option = Some("web_player_enabled".into());
    let (mut harness, actions) = acting(snap);
    harness.get_by_label("Website detection is off");
    let check = harness.get_by_role_and_label(Role::CheckBox, "Show radio.test on Discord");
    assert!(check.accesskit_node().is_disabled());

    harness
        .get_by_role_and_label(Role::Button, "Turn website detection on")
        .click();
    harness.run();
    let sent: Vec<_> = actions
        .borrow()
        .iter()
        .filter_map(|a| match a {
            UiAction::Write { changes, .. } => Some(changes.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [vec![Change::set(&key("web_player_enabled"), true)]]);
}

#[test]
fn a_player_without_an_entry_is_turned_on_by_the_service() {
    let (mut harness, actions) = acting(streaming_off("new-player:bus:spotify", true));
    harness
        .get_by_role_and_label(Role::Button, "Turn on online music for Spotify")
        .click();
    harness.run();
    assert!(actions.borrow().contains(&UiAction::TogglePlayer {
        id: "new-player:bus:spotify".into(),
        shown: true,
    }));
}

#[test]
fn an_unticked_player_says_nothing_about_online_music() {
    let (harness, _) = acting(streaming_off("player:spotify", false));
    assert!(harness
        .query_by_label("Online music is off for this player")
        .is_none());
    harness.get_by_label("Nothing playing");
}

#[test]
fn a_ticked_player_that_is_playing_is_never_called_nothing() {
    let mut snap = streaming_off("player:spotify", true);
    snap.players[0].blocked_option = None;
    let (harness, _) = acting(snap);
    harness.get_by_label("Spotify is playing");
    harness.get_by_label("It is not on Discord yet.");
}

#[test]
fn a_playing_player_says_why_it_is_not_on_discord() {
    for (reason, words) in [
        (
            "discord_connection",
            "mprisence cannot connect to Discord. Try restarting Discord.",
        ),
        (
            "unreadable_player",
            "mprisence cannot read this player. Try restarting the player.",
        ),
        ("waiting_for_cover", "It is waiting for the cover picture."),
        (
            "stalled",
            "It looks stuck or finished. Try pausing and playing again.",
        ),
        ("something_new", "It is not on Discord yet."),
    ] {
        let mut snap = streaming_off("player:spotify", true);
        snap.players[0].blocked_option = None;
        let mut silent = snap.players[0].clone();
        silent.id = "player:amarok".into();
        silent.name = "Amarok".into();
        snap.players[0].not_shown_reason = Some(reason.into());
        snap.players.insert(0, silent);
        let (harness, _) = acting(snap);
        harness.get_by_label("Spotify is playing");
        harness.get_by_label(words);
    }
}

#[test]
fn a_row_says_why_it_is_not_on_discord_beside_one_that_is() {
    for (reason, short) in [
        ("discord_connection", "Cannot reach Discord"),
        ("unreadable_player", "Cannot read player"),
        ("waiting_for_cover", "Waiting for cover"),
        ("stalled", "Looks stuck"),
    ] {
        let mut snap = playing_snapshot();
        let row = &mut snap.players[1];
        row.state = Some("playing".into());
        row.title = Some("A very long song title that cannot fit beside the reason".repeat(2));
        row.not_shown_reason = Some(reason.into());
        let mut harness = build_harness(snap, 480.0, 720.0);
        harness.run();
        harness.get_by_label("On Discord");
        harness.get_by_label(short);
        let at = |key: &str| harness.state().layout[key];
        let status = at("row_status:player:strawberry");
        let text = at("row_text:player:strawberry");
        let right = at("row_status:web:youtube_music").right();
        assert!((status.right() - right).abs() < 0.6, "{reason}");
        assert!(text.right() < status.left(), "{reason}");
        assert!(text.width() > 150.0, "{reason}: {}", text.width());
    }
}

#[test]
fn a_row_without_a_known_reason_stays_quiet() {
    let mut snap = playing_snapshot();
    snap.players[1].state = Some("playing".into());
    snap.players[1].not_shown_reason = Some("something_new".into());
    let mut harness = build_harness(snap, 480.0, 720.0);
    harness.run();
    assert!(!harness
        .state()
        .layout
        .contains_key("row_status:player:strawberry"));
}

#[test]
fn the_preview_picker_comes_before_the_settings_button() {
    let mut snap = playing_snapshot();
    let state = snap.state.as_mut().unwrap();
    let mut second = state.activities[0].clone();
    second.player_id = "player:other".into();
    second.player_name = "Other".into();
    state.activities.push(second);
    let mut harness = build_harness(snap, 700.0, 640.0);
    harness.run();
    let picker = harness.get_by_role(Role::ComboBox);
    let at = picker.rect();
    picker.focus();
    harness.run();
    harness.key_press(egui::Key::Tab);
    harness.run();
    let button = harness.get_by_role_and_label(Role::Button, "Website settings");
    assert!(button.is_focused());
    assert!(button.rect().left() > at.right());
}
