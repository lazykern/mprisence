//! Editing from the card, driven the way a person would.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use egui::accesskit::Role;
use egui::Key;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use mprisence_desktop::app::card::Part;
use mprisence_desktop::app::View;
use mprisence_desktop::model::{
    ActivityInfo, AppSnapshot, PlayerRow, ServiceConnection, ServiceState, UiAction,
};

type Actions = Rc<RefCell<Vec<UiAction>>>;

fn activity(id: &str, name: &str) -> ActivityInfo {
    ActivityInfo {
        player_id: id.into(),
        player_name: name.into(),
        activity_type: "listening".into(),
        details: "夜に駆ける".into(),
        state: "YOASOBI".into(),
        large_text: "THE BOOK (2021)".into(),
        position_ms: Some(98_000),
        duration_ms: Some(261_000),
        playback_state: "playing".into(),
        ..Default::default()
    }
}

fn playing() -> AppSnapshot {
    let players = [("player:vlc", "VLC"), ("player:strawberry", "Strawberry")];
    let mut snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            format: 1,
            config_writable: true,
            discord_connected: true,
            activities: players.map(|(id, name)| activity(id, name)).to_vec(),
            ..Default::default()
        }),
        state_fetched_at: Some(Instant::now()),
        players: players
            .map(|(id, name)| PlayerRow {
                id: id.into(),
                name: name.into(),
                kind: "player".into(),
                shown: true,
                running: true,
                ..Default::default()
            })
            .to_vec(),
        ..Default::default()
    };
    snap.config.writable = true;
    snap
}

fn harness(snap: AppSnapshot, width: f32) -> (Harness<'static, View>, Actions) {
    let actions = Actions::default();
    let recorded = actions.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(width, 1000.0))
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

fn part(harness: &Harness<'static, View>) -> Option<Part> {
    harness.state().card.open.as_ref().map(|o| o.part)
}

#[test]
fn each_part_opens_its_panel_and_back_returns() {
    for width in [480.0, 700.0, 1000.0] {
        let (mut harness, _) = harness(playing(), width);
        for wanted in [
            Part::Name,
            Part::First,
            Part::Second,
            Part::Third,
            Part::Cover,
            Part::Time,
            Part::Friends,
        ] {
            harness
                .get_by_role_and_label(Role::Button, &wanted.change_label())
                .click();
            harness.run();
            assert_eq!(part(&harness), Some(wanted), "{width}");
            harness.get_by_role_and_label(Role::Button, "Back").click();
            harness.run();
            assert_eq!(part(&harness), None);
            harness.get_by_label("Open now");
        }
    }
}

#[test]
fn a_part_that_is_not_on_the_card_still_opens() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change player icon")
        .click();
    harness.run();
    assert_eq!(part(&harness), Some(Part::Icon));
}

#[test]
fn parts_open_from_the_keyboard_and_back_takes_the_focus() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change second line")
        .focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(part(&harness), Some(Part::Second));
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(part(&harness), None);
}

#[test]
fn the_panel_stays_with_its_player_when_it_stops() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change first line")
        .click();
    harness.run();
    let state = harness.state_mut().snapshot.state.as_mut().unwrap();
    state.activities.remove(0);
    harness.run();
    let open = harness.state().card.open.clone().unwrap();
    assert_eq!(open.player_id, "player:vlc");
    assert_eq!(
        harness.state().selected_player.as_deref(),
        Some("player:vlc")
    );
}
