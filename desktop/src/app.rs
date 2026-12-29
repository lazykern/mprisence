use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use dbus::blocking::Connection;
use egui::{
    Align, Align2, CentralPanel, ComboBox, Context, CornerRadius, Frame, Layout, Margin, Panel,
    Pos2, Rect, RichText, Role, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, Ui,
    UiBuilder, Vec2,
};

use crate::bidi::reorder_for_display;
use crate::cover::{is_web_url, CoverCache};
use crate::ipc::{BackendClient, BackendCommand, BackendEvent};
use crate::model::{
    activity_verb, format_duration, shorten_home, ActivityInfo, AppSnapshot, ColorScheme,
    DiscordAnswer, PlayerRow, PowerTransition, RowStatus, ServiceConnection, TrayStatus, UiAction,
    EXTENSION_URL,
};
use crate::portal::{read_initial_theme, PortalEvent, PortalWatcher};
use crate::single_instance::InstanceGuard;
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};

const CARD_MAX: f32 = 440.0;
const COVER: f32 = 86.0;
const BADGE: f32 = 28.0;
const HEADING_ROW: f32 = 28.0;
const ROW_HEIGHT: f32 = 44.0;
const ROW_OUTSET: f32 = 8.0;
const COVER_GAP: f32 = SPACE_12;
const WIDE_FROM: f32 = 820.0;
const STAGE_WIDE: f32 = 350.0;

pub struct StatusView {
    pub snapshot: AppSnapshot,
    pub selected_player: Option<String>,
    pub cover_cache: CoverCache,
    /// Where the last frame put the things that have to line up.
    pub layout: BTreeMap<String, Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Idle {
    Connecting,
    Off,
    BrokenStopped,
    Older,
    NoAnswer,
    Unreadable,
    NoPlayers,
    NoList,
}

impl StatusView {
    pub fn new(snapshot: AppSnapshot) -> Self {
        Self {
            snapshot,
            selected_player: None,
            cover_cache: CoverCache::default(),
            layout: BTreeMap::new(),
        }
    }

    fn mark(&mut self, key: impl Into<String>, rect: Rect) {
        self.layout.insert(key.into(), rect);
    }

    fn idle(&self) -> Option<Idle> {
        let snap = &self.snapshot;
        Some(match snap.connection {
            ServiceConnection::Connecting => Idle::Connecting,
            ServiceConnection::Stopped if snap.is_broken_stopped() => Idle::BrokenStopped,
            ServiceConnection::Stopped => Idle::Off,
            ServiceConnection::OlderRunning => Idle::Older,
            ServiceConnection::NoAnswer => Idle::NoAnswer,
            ServiceConnection::Unreadable => Idle::Unreadable,
            ServiceConnection::Running => {
                let showing = snap
                    .state
                    .as_ref()
                    .is_some_and(|s| !s.activities.is_empty());
                if showing || !snap.open_players().is_empty() {
                    return None;
                }
                if snap.problem.is_some() {
                    Idle::NoList
                } else {
                    Idle::NoPlayers
                }
            }
        })
    }

    pub fn show(&mut self, ui: &mut Ui, now: Instant) -> Vec<UiAction> {
        let mut actions = Vec::new();
        let ctx = ui.ctx().clone();
        let palette = theme::apply_theme(&ctx, self.snapshot.theme);
        let width = ctx.content_rect().width();
        let edge = theme::edge(width);
        let wide = width >= WIDE_FROM;
        self.layout.clear();
        self.mark("window", ui.max_rect());

        Panel::top("header")
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(edge as i8, SPACE_8 as i8)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                self.draw_header(ui, &palette, &mut actions);
            });
        Panel::top("header_line")
            .exact_size(1.0)
            .frame(Frame::new().fill(palette.line))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
            });

        self.draw_notices(ui, edge, &palette, &mut actions);

        let idle = self.idle();
        let footer = self.snapshot.status_message.clone().or_else(|| {
            (idle != Some(Idle::NoList))
                .then(|| self.snapshot.problem.clone())
                .flatten()
        });
        if let Some(msg) = footer {
            Panel::bottom("footer")
                .frame(
                    Frame::new()
                        .fill(palette.bg)
                        .inner_margin(Margin::symmetric(edge as i8, SPACE_8 as i8)),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(msg)
                            .font(theme::font_regular(13.0))
                            .color(palette.dim),
                    );
                });
        }

        CentralPanel::default()
            .frame(Frame::new().fill(palette.bg))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if let Some(idle) = idle {
                    draw_idle(ui, idle, edge, &palette, &mut actions);
                    return;
                }
                let area = ui.available_rect_before_wrap();
                let margin = Margin::symmetric(edge as i8, SPACE_12 as i8);
                // With Discord closed the service publishes nothing, so there is no card to show.
                let stage = self.snapshot.discord_connected()
                    || self
                        .snapshot
                        .state
                        .as_ref()
                        .is_some_and(|s| !s.activities.is_empty());
                if wide && stage {
                    let (left, right) = area.split_left_right_at_x(area.left() + STAGE_WIDE);
                    ui.painter().rect_filled(
                        Rect::from_min_size(right.min, Vec2::new(1.0, right.height())),
                        CornerRadius::ZERO,
                        palette.line,
                    );
                    let right = Rect::from_min_max(right.min + Vec2::new(1.0, 0.0), right.max);
                    ui.scope_builder(UiBuilder::new().max_rect(left), |ui| {
                        ScrollArea::vertical()
                            .id_salt("stage_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::new().inner_margin(margin).show(ui, |ui| {
                                    self.draw_stage(ui, true, now, &palette);
                                });
                            });
                    });
                    ui.scope_builder(UiBuilder::new().max_rect(right), |ui| {
                        ScrollArea::vertical()
                            .id_salt("open_now_scroll_wide")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::new().inner_margin(margin).show(ui, |ui| {
                                    self.draw_open_now(ui, &palette, &mut actions);
                                });
                            });
                    });
                } else {
                    ScrollArea::vertical()
                        .id_salt("open_now_scroll_narrow")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            if stage {
                                Frame::new().inner_margin(margin).show(ui, |ui| {
                                    self.draw_stage(ui, false, now, &palette);
                                });
                                let (line, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 1.0),
                                    Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(line, CornerRadius::ZERO, palette.line);
                            }
                            Frame::new().inner_margin(margin).show(ui, |ui| {
                                self.draw_open_now(ui, &palette, &mut actions);
                            });
                        });
                }
            });

        actions
    }

    fn draw_header(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        ui.horizontal(|ui| {
            ui.set_min_height(HEADING_ROW);
            ui.set_width(ui.available_width());

            // Players and Settings tabs come later.
            let tab_font = theme::font_regular(14.0);
            let galley = ui
                .painter()
                .layout_no_wrap("Status".to_owned(), tab_font.clone(), p.ink);
            let tab_size = Vec2::new(galley.size().x + 2.0 * SPACE_12, HEADING_ROW);
            let (tab_rect, tab_resp) = ui.allocate_exact_size(tab_size, Sense::hover());
            self.mark("tab", tab_rect);
            ui.painter()
                .rect_filled(tab_rect, CornerRadius::same(4), p.sel);
            ui.painter().text(
                tab_rect.center(),
                Align2::CENTER_CENTER,
                "Status",
                tab_font,
                p.ink,
            );
            tab_resp.widget_info(|| egui::WidgetInfo::selected(Role::Tab, true, true, "Status"));
            ui.ctx().accesskit_node_builder(tab_resp.id, |node| {
                node.set_label("Status");
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = SPACE_8;
                let on = self.snapshot.connection.is_on();
                let enabled = self.snapshot.transition.is_none()
                    && !self.snapshot.is_broken_stopped()
                    && self.snapshot.connection != ServiceConnection::Connecting;
                let label = self.snapshot.power_label();
                let resp = theme::switch(ui, on, enabled, "Show on Discord", p);
                self.mark("switch", resp.rect);
                if resp.changed() {
                    actions.push(UiAction::TogglePower(!on));
                }
                ui.label(
                    RichText::new(label)
                        .font(theme::font_regular(14.0))
                        .color(if enabled { p.ink } else { p.dim }),
                );
            });
        });
    }

    fn draw_notices(
        &mut self,
        root_ui: &mut Ui,
        edge: f32,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let mut any = false;
        let mut band = |root_ui: &mut Ui, id: &str, fill, content: &mut dyn FnMut(&mut Ui)| {
            notice_band(root_ui, id, any, fill, edge, p, content);
            any = true;
        };

        if let Some(broken) = self.snapshot.config.broken.clone() {
            let line = broken
                .line
                .map(|n| format!(" on line {n}"))
                .unwrap_or_default();
            let text = if self.snapshot.is_broken_stopped() {
                format!("mprisence cannot start because config.toml has a mistake{line}.")
            } else {
                format!(
                    "config.toml has a mistake{line}, so your last working settings stay in use."
                )
            };
            let writable = self.snapshot.config.writable;
            band(root_ui, "notice_broken", p.bad_bg, &mut |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = SPACE_4;
                    ui.label(
                        RichText::new(&text)
                            .font(theme::font_regular(14.0))
                            .color(p.ink),
                    );
                    let detail = broken.snippet.as_ref().unwrap_or(&broken.message);
                    if !detail.is_empty() {
                        ui.label(
                            RichText::new(detail)
                                .font(egui::FontId::new(13.0, egui::FontFamily::Monospace))
                                .color(p.ink),
                        );
                    }
                    ui.add_space(SPACE_4);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::splat(SPACE_8);
                        if theme::action_button(ui, "Open file", true, true, true, p).clicked() {
                            actions.push(UiAction::OpenConfigFile);
                        }
                        if theme::action_button(ui, "Check again", false, true, true, p).clicked() {
                            actions.push(UiAction::RecheckConfig);
                        }
                        let label = "Back up and use defaults";
                        if theme::action_button(ui, label, false, true, writable, p).clicked() {
                            actions.push(UiAction::BackupAndUseDefaults);
                        }
                    });
                });
            });
        }

        if !self.snapshot.config.writable {
            let short = shorten_home(&self.snapshot.config.path);
            band(root_ui, "notice_readonly", p.fill, &mut |ui| {
                notice_with_buttons(
                    ui,
                    &format!(
                        "mprisence cannot write to {short}, so the greyed settings are changed in that file."
                    ),
                    &[("Open file", UiAction::OpenConfigFile)],
                    p,
                    actions,
                );
            });
        }

        if self.snapshot.is_running() && !self.snapshot.discord_connected() {
            band(root_ui, "notice_nodiscord", p.fill, &mut |ui| {
                notice_with_buttons(
                    ui,
                    "Cannot connect to Discord. Is it open?",
                    &[],
                    p,
                    actions,
                );
            });
        }

        if self.snapshot.show_tray_note() {
            let gnome = self.snapshot.tray == TrayStatus::UnavailableGnome;
            band(root_ui, "notice_notray", p.fill, &mut |ui| {
                let close = ("Close", UiAction::CloseTrayNote);
                if gnome {
                    notice_with_buttons(
                        ui,
                        "This desktop needs an extension to show tray icons.",
                        &[("Get the extension", UiAction::OpenExtensionUrl), close],
                        p,
                        actions,
                    );
                } else {
                    notice_with_buttons(
                        ui,
                        "This desktop does not show tray icons.",
                        &[close],
                        p,
                        actions,
                    );
                }
            });
        }
    }

    fn draw_stage(&mut self, ui: &mut Ui, wide: bool, now: Instant, p: &Palette) {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let activities: Vec<ActivityInfo> = self
            .snapshot
            .state
            .as_ref()
            .map(|s| s.activities.clone())
            .unwrap_or_default();

        let selected = activities
            .iter()
            .position(|a| Some(&a.player_id) == self.selected_player.as_ref())
            .unwrap_or(0);
        if let Some(act) = activities.get(selected) {
            self.selected_player = Some(act.player_id.clone());
        }

        let narrow = ui.ctx().content_rect().width() <= 560.0;
        let card_width = if narrow {
            ui.available_width()
        } else {
            CARD_MAX.min(ui.available_width())
        };
        let picker = activities.len() > 1;
        let (row, _) = ui.allocate_exact_size(Vec2::new(card_width, HEADING_ROW), Sense::hover());
        let mut heading_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let heading = theme::heading(&mut heading_ui, "Preview", p);
        self.mark("preview_heading", heading.rect);
        if picker && !wide {
            let slot = Rect::from_min_max(
                Pos2::new(heading.rect.right() + SPACE_12, row.top()),
                row.max,
            );
            self.draw_preview_picker(ui, slot, &activities, selected, p);
        }
        if picker && wide {
            ui.add_space(SPACE_4);
            let (slot, _) =
                ui.allocate_exact_size(Vec2::new(card_width, HEADING_ROW), Sense::hover());
            self.draw_preview_picker(ui, slot, &activities, selected, p);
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
                let pos_ms = self.snapshot.live_position_ms(act, now);
                self.draw_discord_card(ui, card_width, act, pos_ms, dimmed, p);
            }
            None => draw_empty_card(ui, card_width, p),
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
            .truncate()
            .selected_text(RichText::new(selected_label).color(p.ink))
            .show_ui(&mut child, |ui| {
                for act in activities {
                    let label = reorder_for_display(&act.player_name).into_owned();
                    let chosen = self.selected_player.as_ref() == Some(&act.player_id);
                    if ui.selectable_label(chosen, label).clicked() {
                        self.selected_player = Some(act.player_id.clone());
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

    fn icon_texture(&mut self, ctx: &Context, player_id: &str) -> (Option<TextureHandle>, bool) {
        let Some(icon) = self.snapshot.icons.for_player(player_id) else {
            return (None, false);
        };
        let (url, show) = (icon.icon.clone(), icon.show_icon);
        // Discord asset names cannot be fetched, so they keep the drawn stand-in.
        let texture = is_web_url(&url)
            .then(|| self.cover_cache.get_or_load(ctx, &url))
            .flatten();
        (texture, show)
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
        let (icon, show_icon) = self.icon_texture(ui.ctx(), &act.player_id);
        let inner_width = card_width - 2.0 * (SPACE_12 + 1.0);

        let frame = card_frame(p).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.set_width(inner_width);

            let header = format!("{} {}", activity_verb(&act.activity_type), act.player_name);
            let header = ui.add(
                egui::Label::new(
                    RichText::new(reorder_for_display(&header).as_ref())
                        .font(theme::font_regular(13.0))
                        .color(heading_color),
                )
                .truncate(),
            );
            self.mark("card_header", header.rect);
            ui.add_space(SPACE_8);

            let (body, _) = ui.allocate_exact_size(Vec2::new(inner_width, COVER), Sense::hover());
            let cover_rect = Rect::from_min_size(body.min, Vec2::splat(COVER));
            self.mark("cover", cover_rect);
            match cover.as_ref().or(icon.as_ref()) {
                Some(texture) => paint_picture(ui, texture, cover_rect, tint, p),
                None => theme::draw_player_icon(ui, cover_rect, &act.player_id, &act.player_name),
            }
            if let (Some(_), Some(icon), true) = (&cover, &icon, show_icon) {
                let badge = Rect::from_min_size(
                    cover_rect.max - Vec2::splat(BADGE - 6.0),
                    Vec2::splat(BADGE),
                );
                paint_picture(ui, icon, badge, tint, p);
            }

            let text = Rect::from_min_max(
                Pos2::new(cover_rect.right() + COVER_GAP, body.top()),
                body.max,
            );
            let mut lines = Vec::new();
            if !act.details.is_empty() {
                let font = theme::font_semibold(ui.ctx(), 15.0);
                lines.push((&act.details, font, heading_color));
            }
            for line in [&act.state, &act.large_text] {
                if !line.is_empty() {
                    lines.push((line, theme::font_regular(14.0), body_color));
                }
            }
            let bar_height = ui.fonts_mut(|f| f.row_height(&theme::font_regular(12.0)));
            let mut height: f32 = lines
                .iter()
                .map(|(_, font, _)| ui.fonts_mut(|f| f.row_height(font)) + SPACE_4)
                .sum();
            height += if pos_ms.is_some() {
                bar_height
            } else {
                -SPACE_4
            };

            let mut column = ui.new_child(
                UiBuilder::new()
                    .max_rect(text)
                    .layout(Layout::top_down(Align::Min)),
            );
            column.spacing_mut().item_spacing = Vec2::ZERO;
            column.add_space(((COVER - height) / 2.0).max(0.0));
            for (index, (line, font, color)) in lines.into_iter().enumerate() {
                if index > 0 {
                    column.add_space(SPACE_4);
                }
                let shown = reorder_for_display(line);
                column
                    .add(
                        egui::Label::new(RichText::new(shown.as_ref()).font(font).color(color))
                            .truncate(),
                    )
                    .on_hover_text(shown.as_ref());
            }
            if let Some(pos) = pos_ms {
                column.add_space(SPACE_4);
                let duration = act
                    .duration_ms
                    .filter(|&d| d > 0)
                    .filter(|_| act.activity_type.eq_ignore_ascii_case("listening"));
                match duration {
                    Some(duration) => {
                        let end = draw_progress_bar(
                            &mut column,
                            pos,
                            duration,
                            heading_color,
                            body_color,
                            p.dc_track,
                        );
                        self.mark("time_end", end);
                    }
                    None => {
                        column.label(
                            RichText::new(format!("{} played", format_duration(pos)))
                                .font(theme::font_regular(13.0))
                                .color(elapsed_color),
                        );
                    }
                }
            }
        });
        self.mark("card", frame.response.rect);
    }

    fn draw_open_now(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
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
            RowStatus::WebDisabled => "Website detection is off",
        };
        let mut text_right = row.right();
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
            if let RowStatus::Refused(Some(reason)) = &status {
                resp.on_hover_text(reason);
            }
            text_right = slot.left() - SPACE_12;
        }

        let name_font = theme::font_regular(14.0);
        let title_font = theme::font_regular(13.0);
        let title = player.title.as_deref().filter(|t| !t.trim().is_empty());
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
                    egui::Label::new(RichText::new(shown.as_ref()).font(title_font).color(p.dim))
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

fn notice_band(
    root_ui: &mut Ui,
    id: &str,
    top_border: bool,
    fill: egui::Color32,
    edge: f32,
    p: &Palette,
    content: &mut dyn FnMut(&mut Ui),
) {
    if top_border {
        Panel::top(format!("{id}_line"))
            .exact_size(1.0)
            .frame(Frame::new().fill(p.line))
            .show_separator_line(false)
            .show(root_ui, |_ui| {});
    }
    Panel::top(id.to_owned())
        .frame(
            Frame::new()
                .fill(fill)
                .inner_margin(Margin::symmetric(edge as i8, SPACE_8 as i8)),
        )
        .show_separator_line(false)
        .show(root_ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn notice_with_buttons(
    ui: &mut Ui,
    text: &str,
    buttons: &[(&str, UiAction)],
    p: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(SPACE_12, SPACE_8);
        ui.label(
            RichText::new(text)
                .font(theme::font_regular(14.0))
                .color(p.ink),
        );
        for (label, action) in buttons {
            if theme::action_button(ui, label, false, true, true, p).clicked() {
                actions.push(action.clone());
            }
        }
    });
}

fn draw_idle(ui: &mut Ui, idle: Idle, edge: f32, p: &Palette, actions: &mut Vec<UiAction>) {
    let (title, body, button) = match idle {
        Idle::BrokenStopped => return,
        Idle::Connecting => ("Connecting to mprisence…", "", None),
        Idle::Off => ("Off. Nothing shows on Discord.", "", None),
        Idle::Older => (
            "An older version of mprisence is still running.",
            "",
            Some(("Restart mprisence", UiAction::RestartService)),
        ),
        Idle::NoAnswer => (
            "mprisence is not answering.",
            "",
            Some(("Try again", UiAction::RecheckConfig)),
        ),
        Idle::Unreadable => (
            "This window cannot read what mprisence sends.",
            "After an update, restart mprisence and open this window again.",
            Some(("Try again", UiAction::RecheckConfig)),
        ),
        Idle::NoList => (
            "Could not list the open players.",
            "",
            Some(("Try again", UiAction::RecheckConfig)),
        ),
        Idle::NoPlayers => (
            "No players are open.",
            "Play something and it shows up here.",
            None,
        ),
    };
    let area = ui
        .available_rect_before_wrap()
        .shrink2(Vec2::new(edge, 0.0));
    let top = area.top() + area.height() * 0.3;
    let mut column = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_max(Pos2::new(area.left(), top), area.max))
            .layout(Layout::top_down(Align::Center)),
    );
    column.spacing_mut().item_spacing = Vec2::new(0.0, SPACE_8);
    let font = theme::font_semibold(column.ctx(), 16.0);
    column.label(RichText::new(title).font(font).color(p.ink));
    if !body.is_empty() {
        column.label(
            RichText::new(body)
                .font(theme::font_regular(14.0))
                .color(p.dim),
        );
    }
    if let Some((label, action)) = button {
        column.add_space(SPACE_4);
        if theme::action_button(&mut column, label, true, false, true, p).clicked() {
            actions.push(action);
        }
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

fn draw_empty_card(ui: &mut Ui, card_width: f32, p: &Palette) {
    card_frame(p).show(ui, |ui| {
        ui.set_width(card_width - 2.0 * (SPACE_12 + 1.0));
        ui.spacing_mut().item_spacing = Vec2::new(0.0, SPACE_4);
        ui.label(
            RichText::new("Nothing playing")
                .font(theme::font_semibold(ui.ctx(), 15.0))
                .color(p.dc_dimmed_ink),
        );
        ui.label(
            RichText::new("Play something in a ticked player to see it here.")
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

fn tray_note_marker() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("mprisence-desktop").join("tray-note-closed"))
}

pub struct DesktopApp {
    view: StatusView,
    backend: BackendClient,
    backend_rx: mpsc::Receiver<BackendEvent>,
    _portal: PortalWatcher,
    portal_rx: mpsc::Receiver<PortalEvent>,
    instance: Option<InstanceGuard>,
    last_tick: Instant,
    close: Option<Box<dyn FnMut()>>,
}

impl DesktopApp {
    pub fn new(ctx: &Context, instance: Option<InstanceGuard>, message: Option<String>) -> Self {
        crate::fonts::install_fonts(ctx);

        let (backend_tx, backend_rx) = mpsc::channel();
        let wake_b = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let backend = BackendClient::spawn(backend_tx, wake_b);

        let (portal_tx, portal_rx) = mpsc::channel();
        let wake_p = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let portal = PortalWatcher::spawn(portal_tx, wake_p);

        let mut snapshot = AppSnapshot {
            status_message: message,
            tray_note_closed: tray_note_marker().is_some_and(|p| p.exists()),
            ..Default::default()
        };
        snapshot.theme = Connection::new_session()
            .ok()
            .and_then(|c| read_initial_theme(&c, Duration::from_millis(300)))
            .unwrap_or(ColorScheme::Light);

        Self {
            close: None,
            view: StatusView::new(snapshot),
            backend,
            backend_rx,
            _portal: portal,
            portal_rx,
            instance,
            last_tick: Instant::now(),
        }
    }

    pub fn on_close(&mut self, close: impl FnMut() + 'static) {
        self.close = Some(Box::new(close));
    }

    fn drain_events(&mut self) {
        if let Some(guard) = self.instance.as_ref() {
            while let Some(request) = guard.try_recv_activate() {
                if let Some(message) = request.message {
                    self.view.snapshot.status_message = Some(message);
                }
            }
        }

        while let Ok(ev) = self.portal_rx.try_recv() {
            match ev {
                PortalEvent::Theme(scheme) => self.view.snapshot.theme = scheme,
                PortalEvent::Tray(tray) => self.view.snapshot.tray = tray,
                PortalEvent::TrayRunning(running) => self.view.snapshot.tray_running = running,
            }
        }

        while let Ok(ev) = self.backend_rx.try_recv() {
            match ev {
                BackendEvent::Snapshot {
                    fetched,
                    config,
                    fetched_at,
                } => {
                    let fetched = *fetched;
                    let s = &mut self.view.snapshot;
                    s.connection = fetched.connection;
                    s.state = fetched.state;
                    s.state_fetched_at = Some(fetched_at);
                    if let Some(players) = fetched.players {
                        s.players = players;
                    }
                    if let Some(icons) = fetched.icons {
                        s.icons = icons;
                    }
                    s.problem = fetched.problem;
                    s.config = config;
                    if let Some(tr) = s.transition {
                        let done = match tr {
                            PowerTransition::Starting => s.connection == ServiceConnection::Running,
                            PowerTransition::Stopping => s.connection == ServiceConnection::Stopped,
                        };
                        if done {
                            s.transition = None;
                        }
                    }
                }
                BackendEvent::PlayerUpdated { id, error } => {
                    self.view.snapshot.busy_players.retain(|b| b != &id);
                    if error.is_some() {
                        self.view.snapshot.status_message = error;
                    }
                }
                BackendEvent::PowerDone { starting, result } => {
                    let s = &mut self.view.snapshot;
                    s.transition = None;
                    match result {
                        Ok(msg) => {
                            if !msg.is_empty()
                                && msg != "mprisence is running"
                                && msg != "mprisence stopped"
                            {
                                s.status_message = Some(msg);
                            } else {
                                s.status_message = None;
                            }
                        }
                        Err(err) => {
                            let verb = if starting { "start" } else { "stop" };
                            s.status_message = Some(format!("Could not {verb}: {err}"));
                        }
                    }
                }
                BackendEvent::BackupDone(res) => match res {
                    Ok(msg) => self.view.snapshot.status_message = Some(msg),
                    Err(err) => self.view.snapshot.status_message = Some(err),
                },
                BackendEvent::Error(err) => {
                    self.view.snapshot.status_message = Some(err);
                }
            }
        }
    }

    fn handle_actions(&mut self, actions: Vec<UiAction>) {
        for action in actions {
            match action {
                UiAction::TogglePower(start) => {
                    self.view.snapshot.status_message = None;
                    self.view.snapshot.transition = Some(if start {
                        PowerTransition::Starting
                    } else {
                        PowerTransition::Stopping
                    });
                    self.backend.send(if start {
                        BackendCommand::StartService
                    } else {
                        BackendCommand::StopService
                    });
                }
                UiAction::TogglePlayer { id, shown } => {
                    if !self.view.snapshot.busy_players.contains(&id) {
                        self.view.snapshot.busy_players.push(id.clone());
                    }
                    self.backend
                        .send(BackendCommand::SetPlayerShown { id, shown });
                }
                UiAction::OpenConfigFile => {
                    let path = self.view.snapshot.config.path.clone();
                    self.backend.send(BackendCommand::OpenPath(path));
                }
                UiAction::RecheckConfig => {
                    self.view.snapshot.status_message = None;
                    self.backend.send(BackendCommand::Refresh);
                }
                UiAction::BackupAndUseDefaults => {
                    self.backend.send(BackendCommand::BackupAndReset);
                }
                UiAction::RestartService => {
                    self.view.snapshot.status_message = None;
                    self.view.snapshot.transition = Some(PowerTransition::Starting);
                    self.backend.send(BackendCommand::RestartService);
                }
                UiAction::CloseTrayNote => {
                    self.view.snapshot.tray_note_closed = true;
                    if let Some(marker) = tray_note_marker() {
                        let written = marker
                            .parent()
                            .map_or(Ok(()), std::fs::create_dir_all)
                            .and_then(|()| std::fs::write(&marker, ""));
                        if let Err(err) = written {
                            log::warn!("Could not remember the closed note: {err}");
                        }
                    }
                }
                UiAction::OpenExtensionUrl => {
                    self.backend
                        .send(BackendCommand::OpenPath(EXTENSION_URL.to_string()));
                }
            }
        }
    }
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        let now = Instant::now();
        let actions = self.view.show(ui, now);
        self.handle_actions(actions);

        // Repaint once a second ONLY while a progress bar is visible and playing.
        if self.view.snapshot.has_ticking_progress() {
            let elapsed = now.saturating_duration_since(self.last_tick);
            if elapsed >= Duration::from_secs(1) {
                self.last_tick = now;
            }
            let wait = Duration::from_secs(1).saturating_sub(elapsed);
            ctx.request_repaint_after(wait.max(Duration::from_millis(50)));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(close) = self.close.as_mut() {
            close();
        }
    }
}
