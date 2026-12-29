use std::time::Instant;

use egui::{
    Align, ComboBox, Context, CornerRadius, Frame, Layout, Margin, Pos2, Rect, RichText, Role,
    Sense, Stroke, StrokeKind, TextureHandle, Ui, UiBuilder, Vec2,
};

use super::card::Part;
use super::view::{Asked, Tab, View, HEADING_ROW};
use crate::bidi::reorder_for_display;
use crate::controls;
use crate::cover::is_web_url;
use crate::model::{
    activity_verb, format_duration, ActivityInfo, DiscordAnswer, PlayerRow, RowStatus, UiAction,
};
use crate::store::{key, Change};
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};

const CARD_MAX: f32 = 440.0;
const COVER: f32 = 86.0;
const BADGE: f32 = 28.0;
const ROW_HEIGHT: f32 = 44.0;
const ROW_OUTSET: f32 = 8.0;
const COVER_GAP: f32 = 14.0;
pub(super) const PART: f32 = 24.0;
pub(super) const PART_PAD: f32 = 7.0;
const PART_GAP: f32 = 3.0;
const HEADER_GAP: f32 = 9.0;
pub(super) const CARD_GAP: f32 = 10.0;

fn settings_label(id: &str) -> &'static str {
    if id.starts_with("web:") {
        "Website settings"
    } else {
        "Player settings"
    }
}

impl View {
    pub(super) fn draw_stage(&mut self, ui: &mut Ui, wide: bool, now: Instant, p: &Palette) {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        self.card.beside = wide;
        let activities: Vec<ActivityInfo> = self
            .snapshot
            .state
            .as_ref()
            .map(|s| s.activities.clone())
            .unwrap_or_default();

        let found = activities
            .iter()
            .position(|a| Some(&a.player_id) == self.selected_player.as_ref());
        // An open panel stays with its player, even after it stops.
        let pinned = self
            .card
            .open
            .as_ref()
            .map(|o| o.player_id.clone())
            .filter(|id| !id.is_empty());
        let selected = match (&pinned, found) {
            (Some(_), None) => activities.len(),
            _ => found.unwrap_or(0),
        };
        match activities.get(selected) {
            Some(act) => self.selected_player = Some(act.player_id.clone()),
            None => {
                if pinned.is_some() {
                    self.selected_player = pinned.clone();
                }
            }
        }

        let narrow = ui.ctx().content_rect().width() <= 560.0;
        let card_width = if narrow {
            ui.available_width()
        } else {
            CARD_MAX.min(ui.available_width())
        };
        let picker = activities.len() > 1 && selected < activities.len();
        let shown = activities
            .get(selected)
            .map(|a| a.player_id.clone())
            .or(pinned)
            .filter(|_| self.tab == Tab::Status);
        let (row, _) = ui.allocate_exact_size(Vec2::new(card_width, HEADING_ROW), Sense::hover());
        let mut heading_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let heading = theme::heading(&mut heading_ui, "Preview", p);
        self.mark("preview_heading", heading.rect);
        let mut slot = Rect::from_min_max(
            Pos2::new(heading.rect.right() + SPACE_12, row.top()),
            row.max,
        );
        if picker && wide {
            ui.add_space(SPACE_4);
            slot = ui
                .allocate_exact_size(Vec2::new(card_width, HEADING_ROW), Sense::hover())
                .0;
        }
        // The picker is drawn first so the keyboard reaches it first, as it reads.
        let button = shown.map(|id| (settings_label(&id), id));
        if picker {
            let mut room = slot;
            if let Some((label, _)) = &button {
                let font = theme::font_regular(14.0);
                let text = ui.painter().layout_no_wrap(label.to_string(), font, p.ink);
                room.max.x -= text.size().x + 22.0 + SPACE_8;
            }
            self.draw_preview_picker(ui, room, &activities, selected, p);
        }
        if let Some((_, id)) = button {
            self.draw_settings_button(ui, slot, id, p);
        }
        ui.add_space(SPACE_8);

        if let Some(act) = activities.get(selected) {
            if act.discord_status == Some(DiscordAnswer::Refused) {
                let text = crate::model::refusal_text(act.discord_error.as_deref());
                ui.allocate_ui(Vec2::new(card_width, 0.0), |ui| {
                    let line = ui.add(
                        egui::Label::new(
                            RichText::new(text)
                                .font(theme::font_regular(13.0))
                                .color(p.bad),
                        )
                        .wrap(),
                    );
                    if let Some(raw) = &act.discord_error {
                        line.on_hover_text(raw);
                    }
                });
                ui.add_space(SPACE_8);
            }
        }

        match activities.get(selected) {
            Some(act) => {
                let dimmed = !self.snapshot.discord_connected() || act.playback_state == "paused";
                let pos_ms = self
                    .snapshot
                    .live_position_ms(act, now)
                    .filter(|_| self.time_counts_up().is_some());
                self.draw_discord_card(ui, card_width, act, pos_ms, dimmed, p);
            }
            None => match self.example_activity() {
                Some(act) => self.draw_discord_card(ui, card_width, &act, None, false, p),
                None => {
                    let (title, reason) = empty_card_words(&self.snapshot.open_players());
                    draw_empty_card(ui, card_width, &title, reason, p);
                }
            },
        }
    }

    /// The way to the shown player's own page.
    fn draw_settings_button(&mut self, ui: &mut Ui, slot: Rect, id: String, p: &Palette) {
        let label = settings_label(&id);
        let mut side = ui.new_child(
            UiBuilder::new()
                .max_rect(slot)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let response = theme::action_button(&mut side, label, false, false, true, p);
        self.mark("player_settings", response.rect);
        if response.clicked() {
            self.asked = Some(Asked::Settings(id));
        }
    }

    fn draw_preview_picker(
        &mut self,
        ui: &mut Ui,
        slot: Rect,
        activities: &[ActivityInfo],
        selected: usize,
        p: &Palette,
    ) {
        let selected_label = reorder_for_display(&activities[selected].player_name).into_owned();
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(slot)
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.visuals_mut().widgets.inactive.bg_fill = p.field;
        child.visuals_mut().widgets.inactive.weak_bg_fill = p.field;
        child.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, p.edge);
        let resp = ComboBox::from_id_salt("preview_player")
            .width(slot.width())
            .icon(controls::chevron)
            .truncate()
            .selected_text(RichText::new(selected_label).color(p.ink))
            .show_ui(&mut child, |ui| {
                for act in activities {
                    let label = reorder_for_display(&act.player_name).into_owned();
                    let chosen = self.selected_player.as_ref() == Some(&act.player_id);
                    if ui.selectable_label(chosen, label).clicked() {
                        self.selected_player = Some(act.player_id.clone());
                        self.card.follow(&act.player_id, &act.player_name);
                    }
                }
            });
        self.mark("picker", resp.response.rect);
        child
            .ctx()
            .accesskit_node_builder(resp.response.id, |node| {
                node.set_label("Preview player");
            });
    }

    /// The player's own picture, when it has a link that loads.
    fn icon_texture(&self, ctx: &Context, player_id: &str) -> Option<TextureHandle> {
        let url = self.snapshot.icons.for_player(player_id)?.icon.clone();
        // Discord asset names cannot be fetched.
        is_web_url(&url)
            .then(|| crate::icons::link(ctx, &url))
            .flatten()
    }

    fn draw_discord_card(
        &mut self,
        ui: &mut Ui,
        card_width: f32,
        act: &ActivityInfo,
        pos_ms: Option<u64>,
        dimmed: bool,
        p: &Palette,
    ) {
        let (act, notes) = self.card_shown(act);
        let act = &act;
        let heading_color = if dimmed { p.dc_dimmed_ink } else { p.dc_ink };
        let body_color = if dimmed { p.dc_dimmed_ink } else { p.dc_dim };
        let elapsed_color = if dimmed { p.dc_dim } else { p.dc_elapsed };
        let tint = if dimmed {
            egui::Color32::from_rgba_unmultiplied(200, 200, 200, 155)
        } else {
            egui::Color32::WHITE
        };

        let cover = act
            .cover_url
            .as_deref()
            .and_then(|u| self.cover_cache.get_or_load(ui.ctx(), u));
        let icon = self.icon_texture(ui.ctx(), &act.player_id);
        let badge_shown = self.badge_shown(act);
        let counts_up = self.time_counts_up() == Some(true);
        let inner_width = card_width - 2.0 * (SPACE_12 + 1.0);
        let mut part = None;

        let frame = card_frame(p).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.set_width(inner_width);

            let header = format!("{} {}", activity_verb(&act.activity_type), act.player_name);
            let example = self.example_label(&act.player_id);
            let (row, _) = ui.allocate_exact_size(Vec2::new(inner_width, PART), Sense::hover());
            let mut name_row = row;
            if let Some(said) = example {
                let mut side = ui.new_child(
                    UiBuilder::new()
                        .max_rect(row)
                        .layout(Layout::right_to_left(Align::Center)),
                );
                let text = RichText::new(said)
                    .font(theme::font_regular(13.0))
                    .color(body_color);
                name_row.set_right(side.label(text).rect.left() - 10.0);
            }
            let text = RichText::new(reorder_for_display(&header).as_ref())
                .font(theme::font_regular(13.0))
                .color(heading_color);
            self.part_text(ui, Part::Name, name_row, text, p, &mut part);
            self.mark("card_header", name_row.shrink2(Vec2::new(PART_PAD, 0.0)));
            ui.add_space(HEADER_GAP);

            let text_width = inner_width - COVER - COVER_GAP;
            let mut lines = Vec::new();
            if !act.details.is_empty() {
                let font = theme::font_semibold(ui.ctx(), 15.0);
                lines.push((Part::First, &act.details, font, heading_color));
            }
            for (which, line) in [(Part::Second, &act.state), (Part::Third, &act.large_text)] {
                if !line.is_empty() {
                    lines.push((which, line, theme::font_regular(14.0), body_color));
                }
            }
            let note_height = |ui: &Ui, note: &str| {
                ui.painter()
                    .layout(
                        note.to_owned(),
                        theme::font_regular(12.0),
                        body_color,
                        text_width - 2.0 * PART_PAD,
                    )
                    .size()
                    .y
            };
            let rows = lines.len() + usize::from(pos_ms.is_some());
            let mut height = rows as f32 * (PART + PART_GAP) - PART_GAP;
            for (which, ..) in &lines {
                for note in notes.of(*which) {
                    height += note_height(ui, note) + PART_GAP;
                }
            }
            let height = height.max(0.0);

            let (body, _) =
                ui.allocate_exact_size(Vec2::new(inner_width, height.max(COVER)), Sense::hover());
            let cover_rect = Rect::from_min_size(
                Pos2::new(body.left(), body.top() + (body.height() - COVER) / 2.0),
                Vec2::splat(COVER),
            );
            self.mark("cover", cover_rect);
            let (id, name) = (&act.player_id, &act.player_name);
            match &cover {
                Some(texture) => paint_picture(ui, texture, cover_rect, tint, p),
                None => {
                    if !crate::icons::paint(ui, cover_rect, id, name, true, tint) {
                        theme::draw_letter_tile(ui, cover_rect, id, name);
                    }
                }
            }
            self.hot_picture(ui, Part::Cover, cover_rect, p, &mut part);
            if badge_shown {
                let badge = Rect::from_min_size(
                    cover_rect.max - Vec2::splat(BADGE - 6.0),
                    Vec2::splat(BADGE),
                );
                match &icon {
                    Some(icon) => paint_picture(ui, icon, badge, tint, p),
                    None => {
                        if !crate::icons::paint(ui, badge, id, name, true, tint) {
                            theme::draw_letter_tile(ui, badge, id, name);
                        }
                    }
                }
                self.hot_picture(ui, Part::Icon, badge, p, &mut part);
            }

            let left = cover_rect.right() + COVER_GAP;
            let mut top = body.top() + (body.height() - height) / 2.0;
            for (which, line, font, color) in lines {
                let rect = Rect::from_min_size(Pos2::new(left, top), Vec2::new(text_width, PART));
                let shown = reorder_for_display(line);
                let text = RichText::new(shown.as_ref()).font(font).color(color);
                self.part_text(ui, which, rect, text, p, &mut part)
                    .on_hover_text(shown.as_ref());
                top += PART + PART_GAP;
                for note in notes.of(which) {
                    let height = note_height(ui, note);
                    let at = Rect::from_min_size(
                        Pos2::new(left + PART_PAD, top),
                        Vec2::new(text_width - 2.0 * PART_PAD, height),
                    );
                    ui.new_child(UiBuilder::new().max_rect(at)).add(
                        egui::Label::new(
                            RichText::new(*note)
                                .font(theme::font_regular(12.0))
                                .color(body_color),
                        )
                        .wrap(),
                    );
                    top += height + PART_GAP;
                }
            }
            if let Some(pos) = pos_ms {
                let rect = Rect::from_min_size(Pos2::new(left, top), Vec2::new(text_width, PART));
                let under = ui.painter().add(egui::Shape::Noop);
                // Discord gets an end only when the time counts down.
                let ends = act.duration_ms.filter(|&d| d > 0 && !counts_up);
                let duration = ends.filter(|_| act.activity_type.eq_ignore_ascii_case("listening"));
                let font = theme::font_regular(if duration.is_some() { 12.0 } else { 13.0 });
                let line = ui.fonts_mut(|f| f.row_height(&font));
                let inner = Rect::from_center_size(
                    rect.center(),
                    Vec2::new(rect.width() - 2.0 * PART_PAD, line),
                );
                let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
                match duration {
                    Some(duration) => {
                        let end = draw_progress_bar(
                            &mut child,
                            pos,
                            duration,
                            heading_color,
                            body_color,
                            p.dc_track,
                        );
                        self.mark("time_end", end);
                    }
                    None => {
                        let said = match ends {
                            Some(end) => {
                                format!("{} left", format_duration(end.saturating_sub(pos)))
                            }
                            None => format!("{} played", format_duration(pos)),
                        };
                        child.label(RichText::new(said).font(font).color(elapsed_color));
                    }
                }
                self.hot(ui, Part::Time, rect, under, p, &mut part);
            }
        });
        self.mark("card", frame.response.rect);
        ui.add_space(CARD_GAP);
        self.draw_below_card(ui, card_width, act, p, &mut part);
        if let Some(part) = part {
            if self.tab == Tab::Status && !self.search.open {
                self.card.open(part, &act.player_id, &act.player_name);
            } else {
                self.asked = Some(Asked::Part(
                    part,
                    act.player_id.clone(),
                    act.player_name.clone(),
                ));
            }
        }
    }

    pub(super) fn draw_open_now(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let (row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), HEADING_ROW), Sense::hover());
        let mut heading_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let heading = theme::heading(&mut heading_ui, "Open now", p);
        self.mark("open_heading", heading.rect);

        let open: Vec<PlayerRow> = self.snapshot.open_players().into_iter().cloned().collect();
        if open.is_empty() {
            ui.add_space(SPACE_8);
            ui.label(
                RichText::new("No players are open.")
                    .font(theme::font_regular(14.0))
                    .color(p.dim),
            );
            return;
        }
        ui.label(
            RichText::new("Ticked players show on Discord.")
                .font(theme::font_regular(13.0))
                .color(p.dim),
        );
        ui.add_space(SPACE_8);

        for player in open {
            self.draw_player_row(ui, &player, p, actions);
            ui.add_space(SPACE_4);
        }
    }

    /// The button at the end of a row that a setting keeps off Discord. Returns its left edge.
    fn draw_turn_on(
        &mut self,
        ui: &mut Ui,
        row: Rect,
        player: &PlayerRow,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) -> f32 {
        let websites = self.snapshot.row_status(player) == RowStatus::WebDisabled;
        let path = block_path(websites, &player.id);
        let ready = match &path {
            Some(path) => self.snapshot.settings.is_some() && !self.forms.is_sending(path),
            None => !self.snapshot.busy_players.contains(&player.id),
        };
        let enabled = ready && self.snapshot.config.writable && !self.snapshot.config.unreadable();
        let mut slot = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let button = theme::action_button(&mut slot, "Turn on", false, false, enabled, p);
        let name = if websites {
            "Turn website detection on".to_string()
        } else {
            format!("Turn on online music for {}", player.name)
        };
        controls::named(&slot, &button, &name);
        self.mark(format!("row_turn_on:{}", player.id), button.rect);
        if button.clicked() {
            match (path, self.snapshot.settings.as_ref()) {
                (Some(path), Some(settings)) => {
                    let change = vec![Change::set(&path, true)];
                    let text = if websites {
                        "Setting changed"
                    } else {
                        "Online music turned on"
                    };
                    actions.push(self.forms.submit(settings, change, text, true));
                }
                _ => actions.push(UiAction::TogglePlayer {
                    id: player.id.clone(),
                    shown: true,
                }),
            }
        }
        button.rect.left()
    }

    fn draw_player_row(
        &mut self,
        ui: &mut Ui,
        player: &PlayerRow,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let status = self.snapshot.row_status(player);
        let blocked = matches!(status, RowStatus::NotAllowed | RowStatus::WebDisabled);
        let is_busy = self.snapshot.busy_players.iter().any(|b| b == &player.id);
        let can_toggle = !blocked && self.snapshot.config.writable && !is_busy;
        let previewable = self
            .snapshot
            .state
            .as_ref()
            .is_some_and(|s| s.activities.iter().any(|a| a.player_id == player.id));
        let is_selected = previewable && self.selected_player.as_ref() == Some(&player.id);

        let (row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HEIGHT), Sense::hover());
        let highlight = row.expand2(Vec2::new(ROW_OUTSET, 0.0));
        if is_selected {
            ui.painter()
                .rect_filled(highlight, CornerRadius::same(4), p.fill);
        }
        self.mark(format!("row_highlight:{}", player.id), highlight);
        let middle = row.center().y;
        let square = |left: f32, size: f32| {
            Rect::from_min_size(Pos2::new(left, middle - size / 2.0), Vec2::splat(size))
        };

        let check = square(row.left(), 16.0);
        let mut check_ui = ui.new_child(UiBuilder::new().max_rect(check));
        let label = format!("Show {} on Discord", player.name);
        let checked = player.shown && !blocked;
        let resp = theme::checkbox(&mut check_ui, checked, can_toggle, &label, p);
        self.mark(format!("row_check:{}", player.id), resp.rect);
        if resp.changed() {
            actions.push(UiAction::TogglePlayer {
                id: player.id.clone(),
                shown: !player.shown,
            });
        }

        let icon = square(check.right() + SPACE_12, 26.0);
        theme::draw_player_icon(ui, icon, &player.id, &player.name);
        self.mark(format!("row_icon:{}", player.id), icon);

        let status_text = match &status {
            RowStatus::None => "",
            RowStatus::New => "New",
            RowStatus::Paused => "Paused",
            RowStatus::OnDiscord => "On Discord",
            RowStatus::Refused(_) => "Discord refused it",
            RowStatus::NotAllowed => "Not on your allowed list",
            RowStatus::WebDisabled | RowStatus::StreamingOff => "",
            RowStatus::NotShown(short, _) => short,
        };
        let mut text_right = row.right();
        let has_button = matches!(status, RowStatus::StreamingOff | RowStatus::WebDisabled);
        if has_button {
            text_right = self.draw_turn_on(ui, row, player, p, actions) - SPACE_12;
        }
        if !status_text.is_empty() {
            let (color, font) = match &status {
                RowStatus::New => (p.ink, theme::font_semibold(ui.ctx(), 13.0)),
                RowStatus::Refused(_) => (p.bad, theme::font_regular(13.0)),
                _ => (p.dim, theme::font_regular(13.0)),
            };
            let galley = ui
                .painter()
                .layout_no_wrap(status_text.to_owned(), font.clone(), color);
            let slot = Rect::from_min_size(
                Pos2::new(
                    row.right() - galley.size().x,
                    middle - galley.size().y / 2.0,
                ),
                galley.size(),
            );
            let mut status_ui = ui.new_child(UiBuilder::new().max_rect(slot));
            let resp = status_ui
                .add(egui::Label::new(RichText::new(status_text).font(font).color(color)).extend());
            self.mark(format!("row_status:{}", player.id), resp.rect);
            match &status {
                RowStatus::Refused(Some(reason)) => {
                    resp.on_hover_text(reason);
                }
                RowStatus::NotShown(_, sentence) => {
                    resp.on_hover_text(*sentence);
                }
                _ => {}
            }
            text_right = slot.left() - SPACE_12;
        }

        let name_font = theme::font_regular(14.0);
        let title_font = theme::font_regular(13.0);
        let failed = has_button
            .then(|| block_path(status == RowStatus::WebDisabled, &player.id))
            .flatten()
            .and_then(|path| self.forms.errors.get(&path))
            .cloned();
        let title = match status {
            RowStatus::StreamingOff => Some(failed.as_deref().unwrap_or(STREAMING_OFF)),
            RowStatus::WebDisabled => Some(failed.as_deref().unwrap_or(WEBSITES_OFF)),
            _ => player.title.as_deref().filter(|t| !t.trim().is_empty()),
        };
        let subtitle_color = match status {
            _ if failed.is_some() => p.bad,
            RowStatus::StreamingOff => p.ink,
            _ => p.dim,
        };
        let mut height = ui.fonts_mut(|f| f.row_height(&name_font));
        if title.is_some() {
            height += ui.fonts_mut(|f| f.row_height(&title_font));
        }
        let text = Rect::from_min_max(
            Pos2::new(icon.right() + SPACE_12, middle - height / 2.0),
            Pos2::new(text_right, middle + height / 2.0),
        );
        self.mark(format!("row_text:{}", player.id), text);
        let mut column = ui.new_child(
            UiBuilder::new()
                .max_rect(text)
                .layout(Layout::top_down(Align::Min)),
        );
        column.spacing_mut().item_spacing = Vec2::ZERO;
        column.add(
            egui::Label::new(
                RichText::new(reorder_for_display(&player.name).as_ref())
                    .font(name_font)
                    .color(p.ink),
            )
            .truncate(),
        );
        if let Some(title) = title {
            let shown = reorder_for_display(title);
            column
                .add(
                    egui::Label::new(
                        RichText::new(shown.as_ref())
                            .font(title_font)
                            .color(subtitle_color),
                    )
                    .truncate(),
                )
                .on_hover_text(shown.as_ref());
        }

        if previewable {
            let click = ui.interact(
                text,
                ui.scope_id().with(("preview_row", &player.id)),
                Sense::click(),
            );
            ui.ctx().accesskit_node_builder(click.id, |node| {
                node.set_role(egui::accesskit::Role::Button);
                node.set_label(format!("Preview {}", player.name));
            });
            if click.has_focus() {
                theme::draw_focus_ring(ui, click.rect, 4.0, p);
            }
            if click.clicked() {
                self.selected_player = Some(player.id.clone());
            }
        }
    }
}

const STREAMING_OFF: &str = "Online music is off for this player";
const WEBSITES_OFF: &str = "Website detection is off";

fn block_path(websites: bool, id: &str) -> Option<Vec<String>> {
    if websites {
        Some(key("web_player_enabled"))
    } else {
        streaming_path(id)
    }
}

/// The setting that lets a configured player stream. A player without an entry
/// of its own has none yet.
fn streaming_path(id: &str) -> Option<Vec<String>> {
    let name = id.strip_prefix("player:")?;
    Some(
        ["player", name, "allow_streaming"]
            .map(String::from)
            .to_vec(),
    )
}

/// What the card says with nothing on Discord.
fn empty_card_words(open: &[&PlayerRow]) -> (String, &'static str) {
    let playing =
        |p: &&&PlayerRow| p.shown && !p.is_locked() && p.state.as_deref() == Some("playing");
    if let Some(player) = open.iter().filter(playing).find(|p| p.is_streaming_off()) {
        return (
            format!("{} is playing", player.name),
            "Online music is off for this player.",
        );
    }
    let explained = open
        .iter()
        .filter(playing)
        .find(|p| p.not_shown_reason.is_some());
    match explained.or_else(|| open.iter().find(playing)) {
        Some(player) => (
            format!("{} is playing", player.name),
            crate::model::not_shown_text(player.not_shown_reason.as_deref()),
        ),
        None => (
            "Nothing playing".into(),
            "Play something in a ticked player to see it here.",
        ),
    }
}

fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.dc_bg)
        .stroke(Stroke::new(1.0, p.dc_border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(SPACE_12 as i8))
}

fn paint_picture(ui: &Ui, texture: &TextureHandle, rect: Rect, tint: egui::Color32, p: &Palette) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().add(
        egui::epaint::RectShape::filled(rect, CornerRadius::same(4), tint)
            .with_texture(texture.id(), uv),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, p.dc_border),
        StrokeKind::Inside,
    );
}

fn draw_empty_card(ui: &mut Ui, card_width: f32, title: &str, reason: &str, p: &Palette) {
    card_frame(p).show(ui, |ui| {
        ui.set_width(card_width - 2.0 * (SPACE_12 + 1.0));
        ui.spacing_mut().item_spacing = Vec2::new(0.0, SPACE_4);
        ui.label(
            RichText::new(reorder_for_display(title).as_ref())
                .font(theme::font_semibold(ui.ctx(), 15.0))
                .color(p.dc_dimmed_ink),
        );
        ui.label(
            RichText::new(reason)
                .font(theme::font_regular(14.0))
                .color(p.dc_dim),
        );
    });
}

/// Returns the rectangle of the end time.
fn draw_progress_bar(
    ui: &mut Ui,
    pos_ms: u64,
    dur_ms: u64,
    fill_color: egui::Color32,
    text_color: egui::Color32,
    track_color: egui::Color32,
) -> Rect {
    let font = theme::font_regular(12.0);
    let layout = |ms| {
        ui.painter()
            .layout_no_wrap(format_duration(ms), font.clone(), text_color)
    };
    let (left, right) = (layout(pos_ms), layout(dur_ms));
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), left.size().y),
        Sense::hover(),
    );
    let label = format!("{} of {}", format_duration(pos_ms), format_duration(dur_ms));
    resp.widget_info(|| egui::WidgetInfo::labeled(Role::Label, true, &label));

    let end = Rect::from_min_size(
        Pos2::new(rect.right() - right.size().x, rect.top()),
        right.size(),
    );
    let track = Rect::from_min_max(
        Pos2::new(rect.left() + left.size().x + SPACE_8, rect.center().y - 2.0),
        Pos2::new(end.left() - SPACE_8, rect.center().y + 2.0),
    );
    let frac = (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
    let painter = ui.painter();
    painter.galley(rect.min, left, text_color);
    painter.galley(end.min, right, text_color);
    painter.rect_filled(track, CornerRadius::same(4), track_color);
    painter.rect_filled(
        Rect::from_min_size(track.min, Vec2::new(track.width() * frac, track.height())),
        CornerRadius::same(4),
        fill_color,
    );
    end
}
