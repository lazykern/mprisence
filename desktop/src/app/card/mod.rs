//! Editing what the card shows, opened from the parts of the preview.

use egui::{
    Align, CornerRadius, Layout, Rect, Response, RichText, Role, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, WidgetInfo,
};

pub mod template;

use super::view::{View, HEADING_ROW};
use mprisence::config::schema::DEFAULT_PLAYER_APP_ID;

use crate::bidi::reorder_for_display;
use crate::controls;
use crate::model::{ActivityInfo, UiAction};
use crate::theme::{self, Palette, SPACE_4, SPACE_8};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {}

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

#[derive(Debug, Default)]
pub struct CardEditor {
    pub open: Option<Panel>,
    focus_back: bool,
}

impl CardEditor {
    pub fn open(&mut self, part: Part, player_id: &str, player_name: &str) {
        self.open = Some(Panel {
            part,
            player_id: player_id.to_string(),
            player_name: player_name.to_string(),
        });
        self.focus_back = true;
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    pub fn follow(&mut self, player_id: &str, player_name: &str) {
        if let Some(panel) = self.open.as_mut() {
            panel.player_id = player_id.to_string();
            panel.player_name = player_name.to_string();
        }
    }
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
        ui.add_space(SPACE_4);
        ui.label(
            RichText::new(panel.player_name)
                .font(theme::font_regular(13.0))
                .color(p.dim),
        );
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

    /// The friends list line, and the parts that are not on the card just now.
    pub(super) fn draw_below_card(
        &mut self,
        ui: &mut Ui,
        width: f32,
        act: &ActivityInfo,
        p: &Palette,
        clicked: &mut Option<Part>,
    ) {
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
        ui.horizontal_wrapped(|ui| {
            ui.set_max_width(width);
            ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
            controls::hint(ui, "Click any part to change it.", p);
            let missing = [
                (Part::First, act.details.is_empty()),
                (Part::Second, act.state.is_empty()),
                (Part::Third, act.large_text.is_empty()),
                (Part::Icon, !self.badge_shown(act)),
                (Part::Time, act.position_ms.is_none()),
            ];
            if missing.iter().any(|(_, gone)| *gone) {
                controls::hint(ui, "Not on the card now", p);
                for (part, gone) in missing {
                    if gone && controls::button(ui, part.title(), &part.change_label(), true, p) {
                        *clicked = Some(part);
                    }
                }
            }
        });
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
