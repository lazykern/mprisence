//! Editing from the card, driven the way a person would.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence_desktop::app::card::{preview, Action, Part};
use mprisence_desktop::app::View;
use mprisence_desktop::model::{
    ActivityInfo, AppSnapshot, PlayerRow, ServiceConnection, ServiceState, UiAction,
};
use mprisence_desktop::store::{self, read_file, Settings};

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
        .with_size(egui::vec2(width, 3000.0))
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

/// Answers what the panel asks to have rendered, with the engine itself.
fn answer(harness: &mut Harness<'static, View>, actions: &Actions) {
    for _ in 0..8 {
        harness.run();
        let asked: Vec<_> = actions
            .borrow_mut()
            .extract_if(.., |a| matches!(a, UiAction::Card(Action::Preview { .. })))
            .collect();
        if asked.is_empty() {
            return;
        }
        for action in asked {
            let UiAction::Card(action) = action else {
                unreachable!()
            };
            harness.state_mut().card.reply(preview::run(None, action));
        }
    }
    panic!("previews are asked for again and again");
}

fn settings_from(text: &str) -> (PathBuf, Settings) {
    static FILES: AtomicUsize = AtomicUsize::new(0);
    let n = FILES.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("mprisence-card-ui-{}-{n}.toml", std::process::id()));
    std::fs::write(&path, text).unwrap();
    let settings = read_file(&path).unwrap();
    (path, settings)
}

/// The page over a real file, which every write it emits goes to.
struct Page {
    harness: Harness<'static, View>,
    actions: Actions,
    config: PathBuf,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.config);
    }
}

const FILE: &str = "# mine\n[template] # words\ndetails = \"{{{title}}}\" # first\nstate = \"{{{artist_display}}}\" # second\n";

impl Page {
    fn new(file: &str, part: Part) -> Self {
        let (config, settings) = settings_from(file);
        let mut snap = playing();
        snap.settings = Some(settings);
        let (mut harness, actions) = harness(snap, 700.0);
        answer(&mut harness, &actions);
        harness
            .get_by_role_and_label(Role::Button, &part.change_label())
            .click();
        answer(&mut harness, &actions);
        Self {
            harness,
            actions,
            config,
        }
    }

    fn click(&mut self, role: Role, label: &str) {
        self.harness.get_by_role_and_label(role, label).click();
        self.settle();
    }

    fn button(&mut self, label: &str) {
        self.click(Role::Button, label);
    }

    /// Writes what the page asked for and reads the file again.
    fn settle(&mut self) {
        answer(&mut self.harness, &self.actions);
        let writes: Vec<_> = self
            .actions
            .borrow_mut()
            .extract_if(.., |a| matches!(a, UiAction::Write { .. }))
            .collect();
        for action in writes {
            let UiAction::Write { ticket, changes } = action else {
                unreachable!()
            };
            let result = store::write(None, &self.config, &changes);
            let view = self.harness.state_mut();
            view.forms.written(ticket, result);
            view.snapshot.settings = Some(read_file(&self.config).unwrap());
            view.forms.refreshed();
        }
        answer(&mut self.harness, &self.actions);
    }

    fn file(&self) -> String {
        std::fs::read_to_string(&self.config).unwrap()
    }

    fn template(&self, key: &str) -> String {
        let table: toml::Table = toml::from_str(&self.file()).unwrap();
        table["template"][key].as_str().unwrap().to_string()
    }

    fn comments_kept(&self) {
        for comment in ["# mine", "# words", "# first", "# second"] {
            assert!(self.file().contains(comment), "{}", self.file());
        }
    }

    fn field<'a>(&'a mut self, label: &'a str) -> egui_kittest::Node<'a> {
        let role = if label.ends_with("code") {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        };
        self.harness.get_by_role_and_label(role, label)
    }

    fn type_into(&mut self, label: &str, text: &str) {
        self.field(label).focus();
        self.settle();
        self.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        self.field(label).type_text(text);
        self.settle();
    }
}

#[test]
fn a_ready_made_choice_is_written() {
    let mut page = Page::new(FILE, Part::First);
    page.click(Role::RadioButton, "Album: Sample Album");
    assert_eq!(page.template("details"), "{{{album}}}");
    page.comments_kept();
}

#[test]
fn a_separate_line_is_written_for_one_player_and_removed_again() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Only VLC");
    page.button("Write a separate line");
    page.harness.get_by_label("Use the line for every player");
    assert_eq!(
        page.template("state"),
        "{{#if (eq player_id \"player:vlc\")}}{{{artist_display}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.click(Role::RadioButton, "Album: Sample Album");
    assert_eq!(
        page.template("state"),
        "{{#if (eq player_id \"player:vlc\")}}{{{album}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.button("Every player");
    page.harness.get_by_label("VLC has its own line.");
    page.button("Only VLC");
    page.button("Use the line for every player");
    assert_eq!(page.template("state"), "{{{artist_display}}}");
    page.comments_kept();
}

#[test]
fn the_video_switch_covers_both_lines() {
    let mut page = Page::new(FILE, Part::First);
    let switch = "Use show and episode for video files";
    page.click(Role::CheckBox, switch);
    assert_eq!(
        page.template("details"),
        "{{#if anitomy}}{{{anitomy.title}}}{{else}}{{{title}}}{{/if}}"
    );
    assert_eq!(
        page.template("state"),
        "{{#if anitomy.episode}}Episode {{{anitomy.episode}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.click(Role::CheckBox, switch);
    assert_eq!(page.template("details"), "{{{title}}}");
    page.comments_kept();
}

#[test]
fn code_is_saved_only_on_save_and_survives_updates() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{{album}}} ไทย ✨");
    assert_eq!(page.template("details"), "{{{title}}}");
    page.harness.get_by_label("Not saved");
    assert!(
        page.harness
            .query_all_by_label("Sample Album ไทย ✨")
            .count()
            >= 1
    );
    let state = page.harness.state_mut().snapshot.state.as_mut().unwrap();
    state.activities[0].details = "Next song".into();
    page.settle();
    page.button("Back");
    page.button("Change first line");
    page.button("Save");
    assert_eq!(page.template("details"), "{{{album}}} ไทย ✨");
    page.comments_kept();
}

#[test]
fn cancel_drops_the_draft() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "other");
    page.button("Cancel");
    assert!(page.harness.query_by_label("Not saved").is_none());
    assert_eq!(page.template("details"), "{{{title}}}");
}

#[test]
fn a_mistake_says_where_and_cannot_be_saved() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "ab {{{title}}");
    page.harness
        .get_by_label("Line 1, character 4: {{{ is never closed. Fix it before saving.");
    let save = page.harness.get_by_role_and_label(Role::Button, "Save");
    assert!(save.accesskit_node().is_disabled());
    page.button("Close it with }}}");
    page.button("Save");
    assert_eq!(page.template("details"), "ab {{{title}}}");
}

#[test]
fn an_unknown_helper_in_a_branch_not_taken_cannot_be_saved() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into(
        "First line code",
        "{{#if nothing}}{{#if (eqq title \"a\")}}x{{/if}}{{/if}}",
    );
    let save = page.harness.get_by_role_and_label(Role::Button, "Save");
    assert!(save.accesskit_node().is_disabled());
}

#[test]
fn an_unknown_name_offers_the_close_one() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{{titel}}}");
    page.harness
        .get_by_label("There is no value called titel, so it stays empty.");
    page.button("Use title");
    page.harness.get_by_label("First line code");
    assert!(page.harness.query_by_label("Not saved").is_none());
}

#[test]
fn a_value_goes_where_the_cursor_is() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "ก✨|");
    page.harness.key_press(Key::ArrowLeft);
    page.settle();
    page.button("Insert Album");
    page.button("Save");
    assert_eq!(page.template("details"), "ก✨{{{album}}}|");
}

#[test]
fn pieces_add_move_and_remove() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Value: Title");
    page.button("Add separator");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title false)}}, {{/if}}"
    );
    page.button("Add value");
    page.button("Insert Album");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title album)}}, {{/if}}{{{album}}}"
    );
    page.button("Move earlier");
    page.button("Remove this piece");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title false)}}, {{/if}}"
    );
    page.comments_kept();
}

#[test]
fn text_typed_in_a_piece_is_saved_when_the_field_is_left() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_into("Text", " live");
    assert_eq!(page.template("details"), "{{{title}}}text");
    page.harness.key_press(Key::Tab);
    page.settle();
    assert_eq!(page.template("details"), "{{{title}}} live");
}

#[test]
fn a_line_pieces_cannot_show_leads_to_code() {
    let mut page = Page::new("[template]\ndetails = \"{{len artists}}\"\n", Part::First);
    page.button("Pieces");
    page.harness.get_by_label("Pieces cannot show this line.");
    page.button("Open in Code");
    page.harness.get_by_label("First line code");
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
