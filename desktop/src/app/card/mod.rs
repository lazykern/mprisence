//! Editing what the card shows, opened from the parts of the preview.

use egui::{
    Align, CornerRadius, Layout, Rect, Response, RichText, Role, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, WidgetInfo,
};

pub mod lines;
mod panels;
mod piece_view;
pub mod pieces;
pub mod preview;
mod samples;
mod shown;
pub mod template;
mod text;

use self::lines::Line;
use self::pieces::{At, Piece};
use super::rows::Rows;
use super::view::{Tab, View, HEADING_ROW};
use std::collections::BTreeMap;

use mprisence::config::schema::DEFAULT_PLAYER_APP_ID;

use crate::bidi::reorder_for_display;
use crate::controls;
use crate::model::{ActivityInfo, UiAction};
use crate::theme::{self, Palette, SPACE_4, SPACE_8};

pub use preview::{Action, Reply};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Name,
    First,
    Second,
    Third,
    Cover,
    Icon,
    Time,
    Friends,
}

impl Part {
    pub const ALL: [Part; 8] = [
        Part::Name,
        Part::First,
        Part::Second,
        Part::Third,
        Part::Cover,
        Part::Icon,
        Part::Time,
        Part::Friends,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Part::Name => "Name and activity",
            Part::First => "First line",
            Part::Second => "Second line",
            Part::Third => "Third line",
            Part::Cover => "Cover",
            Part::Icon => "Player icon",
            Part::Time => "Time",
            Part::Friends => "Friends list",
        }
    }

    pub fn change_label(self) -> String {
        match self {
            Part::Friends => "Change what the friends list shows".to_string(),
            _ => format!("Change {}", self.title().to_lowercase()),
        }
    }

    pub fn of(line: Line) -> Self {
        match line {
            Line::First => Part::First,
            Line::Second => Part::Second,
            Line::Third => Part::Third,
            Line::Icon => Part::Icon,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Part::Name => "name",
            Part::First => "first",
            Part::Second => "second",
            Part::Third => "third",
            Part::Cover => "cover",
            Part::Icon => "icon",
            Part::Time => "time",
            Part::Friends => "friends",
        }
    }
}

/// The open panel. The player is kept here so a write never moves to another one
/// when this one stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    pub part: Part,
    pub player_id: String,
    pub player_name: String,
}

/// A line, and the player it is written for. None stands for every player.
pub type Target = (Line, Option<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    ReadyMade,
    Pieces,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Add,
    Change,
}

#[derive(Debug, Default)]
pub struct CardEditor {
    pub open: Option<Panel>,
    focus_back: bool,
    focus_code: bool,
    /// Which line is being edited when picked. Until then it is the one in use.
    every: Option<bool>,
    steps: BTreeMap<Target, Step>,
    /// Text typed and not saved, kept until the file holds it.
    drafts: BTreeMap<Target, String>,
    /// The pieces of one text, kept so an emptied piece does not vanish.
    pieces: Option<(Target, String, Vec<Piece>)>,
    chosen: Option<At>,
    picker: Option<Picker>,
    query: String,
    /// The text field of a piece was left in this frame.
    left_field: bool,
    pub picture: Option<panels::PictureEdit>,
    focus_picture: bool,
    /// The friends list choice is for every player.
    friends_every: bool,
    pub preview: preview::Cache,
    /// The preview is in its own column, so the other tracks go under the card.
    pub beside: bool,
    samples: Option<Target>,
    sample: Option<usize>,
}

impl CardEditor {
    pub fn open(&mut self, part: Part, player_id: &str, player_name: &str) {
        self.open = Some(Panel {
            part,
            player_id: player_id.to_string(),
            player_name: player_name.to_string(),
        });
        self.focus_back = true;
        self.leave_line();
        self.every = None;
        self.friends_every = false;
        self.picture = None;
    }

    pub fn close(&mut self) {
        self.open = None;
        self.leave_line();
    }

    /// Before another line or player shows.
    fn leave_line(&mut self) {
        self.chosen = None;
        self.picker = None;
        self.pieces = None;
        self.query.clear();
        self.samples = None;
        self.sample = None;
    }

    /// The defaults replaced the file, so nothing typed belongs to it.
    pub fn restored(&mut self) {
        self.drafts.clear();
        self.leave_line();
    }

    pub fn reply(&mut self, reply: Reply) {
        match reply {
            Reply::Preview { ticket, result } => self.preview.answer(ticket, result),
            Reply::Picture { url, result } => {
                if let Some(picture) = self.picture.as_mut() {
                    picture.answer(&url, result);
                }
            }
        }
    }

    pub fn follow(&mut self, player_id: &str, player_name: &str) {
        self.leave_line();
        self.every = None;
        if let Some(panel) = self.open.as_mut() {
            panel.player_id = player_id.to_string();
            panel.player_name = player_name.to_string();
        }
    }
}

/// The open panel with what it reads and writes.
struct Editor<'a> {
    card: &'a mut CardEditor,
    rows: Rows<'a>,
}

impl View {
    /// What stands where "Open now" is: the list, or the panel of the part clicked.
    pub(super) fn draw_inspector(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        let Some(panel) = self.card.open.clone() else {
            self.draw_open_now(ui, p, actions);
            return;
        };
        ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
        let (row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), HEADING_ROW), Sense::hover());
        let mut head = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        head.spacing_mut().item_spacing.x = SPACE_8;
        let back = theme::action_button(&mut head, "‹ Back", false, false, true, p);
        controls::named(&head, &back, "Back");
        self.mark("card_back", back.rect);
        if std::mem::take(&mut self.card.focus_back) {
            back.request_focus();
            back.scroll_to_me(None);
        }
        let title = theme::heading(&mut head, panel.part.title(), p);
        self.mark("card_panel_title", title.rect);
        if back.clicked() {
            self.card.close();
            return;
        }
        ui.add_space(SPACE_8);
        let activity = self
            .snapshot
            .state
            .as_ref()
            .and_then(|s| s.activities.iter().find(|a| a.player_id == panel.player_id))
            .cloned()
            .or_else(|| self.example_activity());
        let shown = activity.map(|a| self.card_shown(&a).0).unwrap_or_default();
        let mut editor = Editor {
            card: &mut self.card,
            rows: Rows {
                forms: &mut self.forms,
                snapshot: &self.snapshot,
                p: *p,
                actions,
            },
        };
        let line = match panel.part {
            Part::First => Some(Line::First),
            Part::Second => Some(Line::Second),
            Part::Third => Some(Line::Third),
            _ => None,
        };
        let before = editor.card.samples.take();
        let mut cover_files = false;
        match (line, panel.part) {
            (Some(line), _) => editor.line_panel(ui, line, &panel),
            (None, Part::Name) => editor.name_panel(ui, &panel),
            (None, Part::Cover) => cover_files = editor.cover_panel(ui),
            (None, Part::Icon) => editor.icon_panel(ui, &panel, &mut self.cover_cache),
            (None, Part::Time) => editor.time_panel(ui),
            (None, _) => editor.friends_panel(ui, &panel, &shown),
        }
        if self.card.samples.is_none() {
            self.card.sample = None;
        }
        if self.card.samples != before {
            ui.ctx().request_repaint();
        }
        if cover_files {
            self.open_tab(Tab::Settings, actions);
        }
    }

    /// Makes a painted part of the card a button.
    pub(super) fn hot(
        &mut self,
        ui: &mut Ui,
        part: Part,
        rect: Rect,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) -> Response {
        let rect = rect.expand2(Vec2::new(3.0, 1.0));
        let id = ui.scope_id().with(("card_part", part.key()));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, part.change_label()));
        controls::named(ui, &response, &part.change_label());
        let chosen = self.card.open.as_ref().is_some_and(|o| o.part == part);
        if !matches!(part, Part::Cover | Part::Icon) {
            let fill = if chosen {
                p.ac.gamma_multiply(0.14)
            } else {
                p.ink.gamma_multiply(0.05)
            };
            ui.painter().rect_filled(rect, 4.0, fill);
        }
        if chosen || response.hovered() {
            let color = if chosen { p.ac } else { p.edge };
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(4),
                Stroke::new(1.0, color),
                StrokeKind::Outside,
            );
        }
        if response.has_focus() {
            theme::draw_focus_ring(ui, rect, 4.0, p);
        }
        if response.clicked() {
            *clicked = Some(part);
        }
        self.mark(format!("part:{}", part.key()), rect);
        response
    }

    /// Opens a line on its code, which is where its mistake shows.
    pub(super) fn open_mistake(&mut self, line: Line) {
        let player = self.preview_player();
        let name = self
            .snapshot
            .state
            .as_ref()
            .and_then(|s| s.activities.iter().find(|a| a.player_id == player))
            .map(|a| a.player_name.clone())
            .unwrap_or_default();
        self.card.open(Part::of(line), &player, &name);
        let whole = self.configured(line).unwrap_or_default();
        if let Some(target) = self.card.edited(line, &whole) {
            self.card.steps.insert(target, Step::Code);
        }
    }

    /// The first text line config.toml holds that the engine cannot show.
    pub(super) fn mistaken_line(&self) -> Option<Line> {
        Line::ALL.into_iter().find(|line| {
            self.configured(*line)
                .is_some_and(|whole| self.card.problem(&whole).is_some())
        })
    }

    /// Names the line and offers to open it.
    pub(super) fn mistake_note(&mut self, ui: &mut Ui, line: Line, p: &Palette) {
        let name = line.label().to_lowercase();
        ui.label(
            RichText::new(format!("The {name} in config.toml has a mistake."))
                .font(theme::font_regular(14.0))
                .color(p.ink),
        );
        ui.add_space(SPACE_4);
        let label = format!("Open the {name}");
        if theme::action_button(ui, &label, false, true, true, p).clicked() {
            self.open_mistake(line);
        }
    }

    /// The friends list line, and the parts that are not on the card just now.
    pub(super) fn draw_below_card(
        &mut self,
        ui: &mut Ui,
        width: f32,
        act: &ActivityInfo,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) {
        if let Some(line) = self.mistaken_line() {
            ui.allocate_ui(Vec2::new(width, 0.0), |ui| self.mistake_note(ui, line, p));
            ui.add_space(SPACE_8);
        }
        let member = self.member_name(act);
        let (row, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::hover());
        let avatar = egui::pos2(row.left() + 15.0, row.center().y);
        ui.painter().circle_filled(avatar, 15.0, p.fill);
        ui.painter()
            .circle_filled(avatar - Vec2::new(0.0, 4.0), 5.5, p.edge);
        let mut column = ui.new_child(
            UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    egui::pos2(row.left() + 40.0, row.top()),
                    row.max,
                ))
                .layout(Layout::top_down(Align::Min)),
        );
        column.spacing_mut().item_spacing = Vec2::ZERO;
        column.label(
            RichText::new("you")
                .font(theme::font_semibold(column.ctx(), 13.0))
                .color(p.ink),
        );
        column.add(
            egui::Label::new(
                RichText::new(reorder_for_display(&member).as_ref())
                    .font(theme::font_regular(13.0))
                    .color(p.dim),
            )
            .truncate(),
        );
        self.hot(ui, Part::Friends, row, p, clicked);

        ui.add_space(SPACE_4);
        if self.card.open.is_none() {
            controls::hint(ui, "Click any part to change it.", p);
        }
        let missing = [
            (Part::First, act.details.is_empty()),
            (Part::Second, act.state.is_empty()),
            (Part::Third, act.large_text.is_empty()),
            (Part::Icon, !self.badge_shown(act)),
            (Part::Time, act.position_ms.is_none()),
        ];
        if missing.iter().any(|(_, gone)| *gone) {
            ui.add_space(SPACE_4);
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(width);
                ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
                controls::hint(ui, "Not on the card now", p);
                for (part, gone) in missing {
                    if gone && controls::button(ui, part.title(), &part.change_label(), true, p) {
                        *clicked = Some(part);
                    }
                }
            });
        }
        self.draw_unsaved(ui, width, act, p);
        if let Some(target) = self.card.samples.clone().filter(|_| self.card.beside) {
            let whole = self.configured(target.0).unwrap_or_default();
            ui.add_space(SPACE_8);
            ui.allocate_ui(Vec2::new(width, 0.0), |ui| {
                self.card.draw_samples(ui, width, &whole, &target, p);
            });
        }
    }

    fn badge_shown(&self, act: &ActivityInfo) -> bool {
        act.cover_url.is_some()
            && self
                .snapshot
                .icons
                .for_player(&act.player_id)
                .is_some_and(|i| i.show_icon)
    }

    /// The name the friends list shows, by the rule the service applies.
    fn member_name(&self, act: &ActivityInfo) -> String {
        let setting = |field: &str| {
            let (kind, name) = act.player_id.split_once(':')?;
            let section = if kind == "web" {
                "web_player"
            } else {
                "player"
            };
            let settings = self.snapshot.settings.as_ref()?;
            let path = [section.to_string(), name.to_string(), field.to_string()];
            Some(settings.current(&path))
        };
        let text = |field: &str| setting(field).and_then(|v| v.as_str().map(str::to_owned));
        let mut shows = text("status_display_type").unwrap_or_else(|| "name".to_string());
        let own_name = setting("use_app_name").and_then(|v| v.as_bool()) != Some(true)
            && text("name").is_some_and(|n| !n.is_empty());
        if shows == "name" && text("app_id").as_deref() == Some(DEFAULT_PLAYER_APP_ID) && !own_name
        {
            shows = "state".to_string();
        }
        let line = match shows.as_str() {
            "details" => &act.details,
            "state" => &act.state,
            _ => &act.player_name,
        };
        if line.is_empty() {
            act.player_name.clone()
        } else {
            line.clone()
        }
    }
}
