//! Editing what the card shows, opened from the parts of the preview.

use egui::layers::ShapeIdx;
use egui::{
    Align, Align2, Color32, CornerRadius, Layout, Rect, Response, RichText, Role, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo,
};

mod drafts;
pub mod lines;
mod panels;
mod piece_view;
pub mod pieces;
pub mod preview;
mod samples;
mod shown;
pub mod template;
mod text;

use self::drafts::{Closing, Draft, GivenUp};
use self::lines::Line;
use self::pieces::{At, Piece};
use super::players::backend::PictureCheck;
use super::rows::Rows;
use super::status::{CARD_GAP, PART_PAD};
use super::view::{Tab, View, HEADING_ROW};
use std::collections::BTreeMap;

use mprisence::config::schema::{
    DEFAULT_PLAYER_APP_ID, DEFAULT_TIME_AS_ELAPSED, DEFAULT_TIME_SHOW,
};

use crate::bidi::reorder_for_display;
use crate::controls;
use crate::cover::is_web_url;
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

const BACK_GAP: f32 = 10.0;
const BACK_BELOW: f32 = 6.0;
const FRIEND: f32 = 47.0;
const AVATAR: f32 = 30.0;
const TIP_BUTTON: f32 = 22.0;

fn outline(ui: &Ui, rect: Rect, width: f32, color: Color32) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(width, color),
        StrokeKind::Outside,
    );
}

/// The symbol before a name in the friends list: a screen for videos, a note otherwise.
fn draw_activity(ui: &Ui, activity: &str, center: egui::Pos2, color: Color32) {
    let at = |x: f32, y: f32| center + Vec2::new(x, y) * 0.75;
    let stroke = Stroke::new(1.2, color);
    let painter = ui.painter();
    if activity.eq_ignore_ascii_case("watching") {
        let screen = Rect::from_min_max(at(-7.0, -5.0), at(7.0, 4.0));
        painter.rect_stroke(screen, 1.0, stroke, StrokeKind::Middle);
        painter.line_segment([at(-3.0, 7.0), at(3.0, 7.0)], stroke);
    } else {
        painter.line_segment([at(-2.0, 4.0), at(-2.0, -4.0)], stroke);
        painter.line_segment([at(-2.0, -4.0), at(5.0, -5.5)], stroke);
        painter.line_segment([at(5.0, -5.5), at(5.0, 2.0)], stroke);
        painter.circle_stroke(at(-3.5, 4.0), 1.2, stroke);
        painter.circle_stroke(at(3.5, 2.5), 1.2, stroke);
    }
}

fn tip_button(ui: &mut Ui, label: &str, name: &str, p: &Palette) -> Response {
    let font = theme::font_regular(13.0);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, p.ink);
    let size = Vec2::new(galley.size().x + 16.0, TIP_BUTTON);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if response.hovered() { p.hov } else { p.fill };
    ui.painter().rect_filled(rect, 4.0, fill);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, p.ink);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    controls::named(ui, &response, name);
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    response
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

/// A line, with what it held before a write and after it.
type Wrote = (Line, String, String);

#[derive(Debug, Default)]
pub struct CardEditor {
    pub open: Option<Panel>,
    focus_back: bool,
    /// The part that takes the keyboard again after Back.
    return_focus: Option<Part>,
    /// The last thing done was with the mouse, so Back takes no focus.
    by_pointer: bool,
    focus_code: bool,
    /// Which line is being edited when picked. Until then it is the one in use.
    every: Option<bool>,
    steps: BTreeMap<Target, Step>,
    /// Text typed and not saved, kept until the file holds it.
    drafts: BTreeMap<Target, Draft>,
    /// Writes that carry a draft, until the file answers.
    sent: Vec<(u64, Target, String)>,
    /// What an Undo of that write gives back.
    given_up: Option<(u64, Vec<GivenUp>)>,
    /// The last write, with each line before and after it.
    wrote: Option<(u64, Vec<Wrote>)>,
    closing: Closing,
    shown_question: bool,
    /// The pieces of one text, kept so an emptied piece does not vanish.
    pieces: Option<(Target, String, Vec<Piece>)>,
    chosen: Option<At>,
    picker: Option<Picker>,
    query: String,
    /// The text field of a piece was left in this frame.
    left_field: bool,
    /// That field was left with Escape, which saves nothing.
    escaped: bool,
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

    /// Opens a panel on what every player shows.
    pub(super) fn open_for_every(&mut self, part: Part, player_id: &str, player_name: &str) {
        self.open(part, player_id, player_name);
        self.every = Some(true);
    }

    pub fn close(&mut self) {
        self.open = None;
        self.leave_line();
    }

    pub(super) fn note_input(&mut self, ui: &Ui) {
        ui.input(|input| {
            for event in &input.events {
                match event {
                    egui::Event::PointerButton { pressed: true, .. } => self.by_pointer = true,
                    egui::Event::Key { pressed: true, .. }
                    | egui::Event::AccessKitActionRequest(_) => self.by_pointer = false,
                    _ => {}
                }
            }
        });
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
        self.sent.clear();
        self.given_up = None;
        self.wrote = None;
        self.picture = None;
        self.leave_line();
    }

    pub fn reply(&mut self, reply: Reply) {
        let Reply::Preview { ticket, result } = reply;
        self.preview.answer(ticket, result);
    }

    pub fn picture_checked(&mut self, url: &str, result: &Result<PictureCheck, String>) {
        if let Some(picture) = self.picture.as_mut() {
            picture.answer(url, result);
        }
    }

    pub(super) fn renamed(&mut self, from: &str, to: &str) {
        if let Some(panel) = self.open.as_mut().filter(|p| p.player_id == from) {
            panel.player_id = to.to_string();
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
        if !self.draw_panel_head(ui, &panel, p) {
            return;
        }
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

    /// Back, the panel's name and who it is for. False once Back closed the panel.
    fn draw_panel_head(&mut self, ui: &mut Ui, panel: &Panel, p: &Palette) -> bool {
        let scope = match panel.part {
            Part::Cover | Part::Time => Some("For every player".to_string()),
            Part::Friends if !self.card.friends_every => {
                Some(format!("Only {}", panel.player_name))
            }
            Part::Friends if panel.player_id.starts_with("web:") => {
                Some("Every website".to_string())
            }
            Part::Friends => Some("Every player".to_string()),
            _ => None,
        };
        let (row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), HEADING_ROW), Sense::hover());
        let mut head = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        head.spacing_mut().item_spacing.x = BACK_GAP;
        let back = controls::back_button(&mut head, "Back", "Back", p);
        self.mark("card_back", back.rect);
        if std::mem::take(&mut self.card.focus_back) {
            if !self.card.by_pointer {
                back.request_focus();
            }
            back.scroll_to_me(None);
        }
        let title = theme::heading(&mut head, panel.part.title(), p);
        self.mark("card_panel_title", title.rect);
        if back.clicked() {
            self.card.return_focus = (!self.card.by_pointer).then_some(panel.part);
            self.card.close();
            return false;
        }
        if let Some(scope) = scope {
            let text = RichText::new(reorder_for_display(&scope).as_ref())
                .font(theme::font_regular(14.0))
                .color(p.dim);
            let font = theme::font_regular(14.0);
            let wide = ui
                .painter()
                .layout_no_wrap(scope.clone(), font, p.dim)
                .size()
                .x;
            if title.rect.right() + BACK_GAP + wide <= row.right() {
                let mut side = ui.new_child(
                    UiBuilder::new()
                        .max_rect(row)
                        .layout(Layout::right_to_left(Align::Center)),
                );
                let shown = side.label(text);
                self.mark("card_scope", shown.rect);
            } else {
                let shown = ui.add(egui::Label::new(text).truncate());
                self.mark("card_scope", shown.rect);
            }
        }
        ui.add_space(BACK_BELOW);
        true
    }

    /// A part of the card with words in it.
    pub(super) fn part_text(
        &mut self,
        ui: &mut Ui,
        part: Part,
        rect: Rect,
        text: RichText,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) -> Response {
        let under = ui.painter().add(egui::Shape::Noop);
        let mut inner = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(PART_PAD, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        inner.add(egui::Label::new(text).truncate().selectable(false));
        self.hot(ui, part, rect, under, p, clicked)
    }

    /// Makes a part of the card a button, filled in under what is drawn there.
    pub(super) fn hot(
        &mut self,
        ui: &mut Ui,
        part: Part,
        rect: Rect,
        under: ShapeIdx,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) -> Response {
        let response = self.part_button(ui, part, rect, p, clicked);
        let chosen = self.is_chosen(part);
        let fill = if chosen {
            p.sel
        } else if response.hovered() {
            p.dc_part_hover
        } else {
            p.dc_part
        };
        ui.painter()
            .set(under, egui::epaint::RectShape::filled(rect, 4.0, fill));
        if chosen {
            outline(ui, rect, 1.0, p.ac);
        }
        response
    }

    /// The cover and the icon, which have an edge and no fill.
    pub(super) fn hot_picture(
        &mut self,
        ui: &mut Ui,
        part: Part,
        rect: Rect,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) {
        let response = self.part_button(ui, part, rect, p, clicked);
        if self.is_chosen(part) {
            outline(ui, rect, 2.0, p.ac);
        } else if response.hovered() {
            outline(ui, rect, 2.0, p.edge);
        }
    }

    fn is_chosen(&self, part: Part) -> bool {
        self.card.open.as_ref().is_some_and(|o| o.part == part)
    }

    fn part_button(
        &mut self,
        ui: &mut Ui,
        part: Part,
        rect: Rect,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) -> Response {
        let id = ui.scope_id().with(("card_part", part.key()));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, part.change_label()));
        controls::named(ui, &response, &part.change_label());
        self.take_focus_back(part, &response);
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
    fn open_mistake(&mut self, line: Line) {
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
        self.draw_friend(ui, width, act, p, clicked);
        if let Some(line) = self.mistaken_line() {
            ui.add_space(CARD_GAP);
            ui.allocate_ui(Vec2::new(width, 0.0), |ui| self.mistake_note(ui, line, p));
        }
        let missing = [
            (Part::First, act.details.is_empty()),
            (Part::Second, act.state.is_empty()),
            (Part::Third, act.large_text.is_empty()),
            (Part::Icon, !self.badge_shown(act)),
            (
                Part::Time,
                act.position_ms.is_none() || self.time_counts_up().is_none(),
            ),
        ];
        let tip = self.card.open.is_none();
        let gone = missing.iter().any(|(_, gone)| *gone);
        if tip || gone {
            ui.add_space(SPACE_8);
        }
        if tip {
            controls::hint(ui, "Click any part to change it.", p);
        }
        if gone {
            if tip {
                ui.add_space(SPACE_4);
            }
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(width);
                ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
                ui.spacing_mut().interact_size.y = TIP_BUTTON;
                controls::hint(ui, "Not on the card now", p);
                for (part, gone) in missing {
                    if gone {
                        let tip = tip_button(ui, part.title(), &part.change_label(), p);
                        self.take_focus_back(part, &tip);
                        if tip.clicked() {
                            *clicked = Some(part);
                        }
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

    fn draw_friend(
        &mut self,
        ui: &mut Ui,
        width: f32,
        act: &ActivityInfo,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) {
        let member = self.member_name(act);
        let (row, _) = ui.allocate_exact_size(Vec2::new(width, FRIEND), Sense::hover());
        let under = ui.painter().add(egui::Shape::Noop);
        let avatar = egui::pos2(row.left() + 8.0 + AVATAR / 2.0, row.center().y);
        let user = self.snapshot.discord_user();
        let display_name = user.map_or("you", |u| u.name.as_str());
        match user {
            Some(user) => {
                let texture = user
                    .avatar_url
                    .as_deref()
                    .filter(|url| is_web_url(url))
                    .and_then(|url| crate::icons::link(ui.ctx(), url));
                if let Some(texture) = texture {
                    let rect = Rect::from_center_size(avatar, Vec2::splat(AVATAR));
                    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    ui.painter().add(
                        egui::epaint::RectShape::filled(
                            rect,
                            CornerRadius::same((AVATAR / 2.0) as u8),
                            Color32::WHITE,
                        )
                        .with_texture(texture.id(), uv),
                    );
                } else {
                    ui.painter().circle_filled(avatar, AVATAR / 2.0, p.fill);
                    ui.painter()
                        .circle_stroke(avatar, AVATAR / 2.0, Stroke::new(1.0, p.line));
                    let letter = theme::initial(&user.name, "");
                    ui.painter().text(
                        avatar,
                        Align2::CENTER_CENTER,
                        letter.to_uppercase(),
                        theme::font_semibold(ui.ctx(), AVATAR * 0.50),
                        p.ink,
                    );
                }
            }
            None => {
                ui.painter().circle_filled(avatar, AVATAR / 2.0, p.fill);
                ui.painter()
                    .circle_filled(avatar - Vec2::new(0.0, 4.0), 5.5, p.edge);
            }
        }

        let left = row.left() + 8.0 + AVATAR + 10.0;
        let strong = theme::font_semibold(ui.ctx(), 14.0);
        let small = theme::font_regular(13.0);
        let first = ui.fonts_mut(|f| f.row_height(&strong));
        let second = ui.fonts_mut(|f| f.row_height(&small));
        let top = row.center().y - (first + second) / 2.0;
        let line = |top: f32, from: f32, height: f32| {
            Rect::from_min_max(
                egui::pos2(from, top),
                egui::pos2(row.right() - 8.0, top + height),
            )
        };
        ui.new_child(UiBuilder::new().max_rect(line(top, left, first)))
            .add(
                egui::Label::new(
                    RichText::new(reorder_for_display(display_name).as_ref())
                        .font(strong)
                        .color(p.ink),
                )
                .truncate()
                .selectable(false),
            );
        let symbol = egui::pos2(left + 6.0, top + first + second / 2.0);
        draw_activity(ui, &act.activity_type, symbol, p.dim);
        ui.new_child(UiBuilder::new().max_rect(line(top + first, left + 16.0, second)))
            .add(
                egui::Label::new(
                    RichText::new(reorder_for_display(&member).as_ref())
                        .font(small)
                        .color(p.dim),
                )
                .truncate()
                .selectable(false),
            );

        let response = self.part_button(ui, Part::Friends, row, p, clicked);
        let chosen = self.is_chosen(Part::Friends);
        let fill = if chosen {
            p.sel
        } else if response.hovered() {
            p.hov
        } else {
            p.dc_part
        };
        ui.painter()
            .set(under, egui::epaint::RectShape::filled(row, 4.0, fill));
        if chosen {
            outline(ui, row, 1.0, p.ac);
        }
    }

    fn take_focus_back(&mut self, part: Part, response: &Response) {
        if self.card.open.is_none() && self.card.return_focus == Some(part) {
            self.card.return_focus = None;
            response.request_focus();
        }
    }

    /// Whether the time Discord gets counts up, or nothing when it gets none.
    pub(in crate::app) fn time_counts_up(&self) -> Option<bool> {
        let settings = self.snapshot.settings.as_ref();
        let on = |key: &str, default: bool| {
            let path = ["time".to_string(), key.to_string()];
            settings
                .and_then(|s| self.forms.value(s, &path).as_bool())
                .unwrap_or(default)
        };
        on("show", DEFAULT_TIME_SHOW).then(|| on("as_elapsed", DEFAULT_TIME_AS_ELAPSED))
    }

    pub(in crate::app) fn badge_shown(&self, act: &ActivityInfo) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiscordUser, ServiceState};

    fn drawn_texts(state: Option<ServiceState>) -> Vec<String> {
        let mut view = View::new(crate::model::AppSnapshot {
            state,
            ..Default::default()
        });
        let act = ActivityInfo {
            player_id: "player:vlc".into(),
            player_name: "VLC".into(),
            activity_type: "listening".into(),
            details: "Track".into(),
            state: "Artist".into(),
            ..Default::default()
        };
        let p = Palette::for_scheme(crate::model::ColorScheme::Dark);
        let ctx = egui::Context::default();
        let mut clicked = None;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.draw_friend(ui, 300.0, &act, &p, &mut clicked);
        });
        output.textures_delta.clear();
        let mut texts = Vec::new();
        for shape in output.shapes {
            if let egui::epaint::Shape::Text(text) = shape.shape {
                texts.push(text.galley.job.text.clone());
            }
        }
        texts
    }

    #[test]
    fn friend_row_shows_discord_user_or_falls_back_to_you() {
        let connected = ServiceState {
            discord_connected: true,
            discord_user: Some(DiscordUser {
                name: "Alice".into(),
                avatar_url: None,
            }),
            ..Default::default()
        };
        let texts = drawn_texts(Some(connected));
        assert!(texts.iter().any(|t| t == "Alice"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "A"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "you"), "{texts:?}");

        let disconnected = ServiceState {
            discord_connected: false,
            discord_user: Some(DiscordUser {
                name: "Alice".into(),
                avatar_url: None,
            }),
            ..Default::default()
        };
        let texts = drawn_texts(Some(disconnected));
        assert!(texts.iter().any(|t| t == "you"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "Alice"), "{texts:?}");

        let old_service: ServiceState = serde_json::from_str(
            r#"{"format":1,"version":"0","config_path":"","config_error":null,"config_error_line":null,"config_writable":true,"discord_connected":true,"activities":[]}"#,
        )
        .unwrap();
        assert_eq!(old_service.discord_user, None);
        let texts = drawn_texts(Some(old_service));
        assert!(texts.iter().any(|t| t == "you"), "{texts:?}");
    }
}
