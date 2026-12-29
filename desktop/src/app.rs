use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, CentralPanel, ComboBox, Context, CornerRadius, Frame, Layout, Margin, Panel,
    Rect, RichText, Role, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::bidi::reorder_for_display;
use crate::cover::CoverCache;
use crate::ipc::{BackendClient, BackendCommand, BackendEvent};
use crate::model::{
    activity_verb, format_duration, parse_broken_config, shorten_home, ActivityInfo, AppSnapshot,
    PlayerRow, PowerTransition, RowStatus, ServiceConnection, TrayStatus, UiAction, EXTENSION_URL,
};
use crate::portal::{PortalEvent, PortalWatcher};
use crate::single_instance::InstanceGuard;
use crate::theme::{self, Palette};

pub struct StatusView {
    pub snapshot: AppSnapshot,
    pub selected_activity: usize,
    pub cover_cache: CoverCache,
}

impl StatusView {
    pub fn new(snapshot: AppSnapshot) -> Self {
        Self {
            snapshot,
            selected_activity: 0,
            cover_cache: CoverCache::default(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, now: Instant) -> Vec<UiAction> {
        let mut actions = Vec::new();
        let ctx = ui.ctx().clone();
        let palette = theme::apply_theme(&ctx, self.snapshot.theme);
        let width = ctx.content_rect().width();
        let narrow = width <= 560.0;
        let wide = width >= 820.0;

        Panel::top("header")
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(if narrow { 8 } else { 12 }, 7)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                self.draw_header(ui, &palette, &mut actions);
            });
        // Header bottom divider
        Panel::top("header_line")
            .exact_size(1.0)
            .frame(Frame::new().fill(palette.line))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
            });

        self.draw_notices(ui, &palette, &mut actions);

        if let Some(msg) = self.snapshot.status_message.clone() {
            Panel::bottom("footer")
                .frame(
                    Frame::new()
                        .fill(palette.bg)
                        .inner_margin(Margin::symmetric(16, 8)),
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
                if wide {
                    let avail = ui.available_size();
                    let stage_width = 350.0_f32.min(avail.x * 0.42);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(stage_width, avail.y),
                            Layout::top_down(Align::Min),
                            |ui| {
                                Frame::new().inner_margin(Margin::symmetric(16, 12)).show(
                                    ui,
                                    |ui| {
                                        ui.set_min_width((stage_width - 32.0).max(0.0));
                                        self.draw_stage(ui, true, now, &palette);
                                    },
                                );
                            },
                        );
                        let div_rect =
                            Rect::from_min_size(ui.cursor().min, Vec2::new(1.0, avail.y));
                        ui.painter()
                            .rect_filled(div_rect, CornerRadius::ZERO, palette.line);
                        ui.advance_cursor_after_rect(div_rect);

                        let right_w = (avail.x - stage_width - 1.0).max(0.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(right_w, avail.y),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ScrollArea::vertical()
                                    .id_salt("open_now_scroll_wide")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        Frame::new().inner_margin(Margin::symmetric(22, 12)).show(
                                            ui,
                                            |ui| {
                                                ui.set_min_width((right_w - 44.0).max(0.0));
                                                self.draw_open_now(ui, &palette, &mut actions);
                                            },
                                        );
                                    });
                            },
                        );
                    });
                } else {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    Frame::new()
                        .inner_margin(Margin::symmetric(if narrow { 12 } else { 16 }, 12))
                        .show(ui, |ui| {
                            self.draw_stage(ui, false, now, &palette);
                        });
                    let div_rect =
                        Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), 1.0));
                    ui.painter()
                        .rect_filled(div_rect, CornerRadius::ZERO, palette.line);
                    ui.advance_cursor_after_rect(div_rect);

                    ScrollArea::vertical()
                        .id_salt("open_now_scroll_narrow")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            Frame::new()
                                .inner_margin(Margin::symmetric(if narrow { 12 } else { 16 }, 12))
                                .show(ui, |ui| {
                                    self.draw_open_now(ui, &palette, &mut actions);
                                });
                        });
                }
            });

        actions
    }

    fn draw_header(&self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.set_width(ui.available_width());

            // Active Status tab pill (Players and Settings come later)
            let tab_font = theme::font_regular(14.0);
            let galley = ui
                .painter()
                .layout_no_wrap("Status".to_owned(), tab_font.clone(), p.ink);
            let tab_size = Vec2::new(galley.size().x + 22.0, 28.0);
            let (tab_rect, tab_resp) = ui.allocate_exact_size(tab_size, Sense::hover());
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

            // Right-aligned Show on Discord switch
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let on = self.snapshot.is_running();
                let enabled =
                    self.snapshot.transition.is_none() && !self.snapshot.is_broken_stopped();
                let label = self.snapshot.power_label();
                let resp = theme::switch(ui, on, enabled, "Show on Discord", p);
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

    fn draw_notices(&self, root_ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        let mut any_notice = false;

        if let Some(err) = self.snapshot.config_error() {
            any_notice = true;
            let cfg_path = self.snapshot.config_path();
            let detail = parse_broken_config(err, std::path::Path::new(cfg_path));
            let line_part = detail
                .line
                .map(|n| format!(" on line {n}"))
                .unwrap_or_default();
            let text = if self.snapshot.is_broken_stopped() {
                format!("mprisence cannot start because config.toml has a mistake{line_part}.")
            } else {
                format!(
                    "config.toml has a mistake{line_part}, so your last working settings stay in use."
                )
            };
            Panel::top("notice_broken")
                .frame(
                    Frame::new()
                        .fill(p.bad_bg)
                        .inner_margin(Margin::symmetric(16, 9)),
                )
                .show_separator_line(false)
                .show(root_ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            RichText::new(text)
                                .font(theme::font_regular(14.0))
                                .color(p.ink),
                        );
                        if let Some(snippet) = detail.snippet {
                            ui.label(
                                RichText::new(snippet)
                                    .font(egui::FontId::new(13.0, egui::FontFamily::Monospace))
                                    .color(p.ink),
                            );
                        } else if !detail.summary.is_empty() {
                            ui.label(
                                RichText::new(detail.summary)
                                    .font(egui::FontId::new(13.0, egui::FontFamily::Monospace))
                                    .color(p.ink),
                            );
                        }
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                            if theme::action_button(ui, "Open file", true, true, true, p).clicked()
                            {
                                actions.push(UiAction::OpenConfigFile);
                            }
                            if theme::action_button(ui, "Check again", false, true, true, p)
                                .clicked()
                            {
                                actions.push(UiAction::RecheckConfig);
                            }
                            if theme::action_button(
                                ui,
                                "Back up and use defaults",
                                false,
                                true,
                                self.snapshot.config_writable(),
                                p,
                            )
                            .clicked()
                            {
                                actions.push(UiAction::BackupAndUseDefaults);
                            }
                        });
                    });
                });
        }

        if !self.snapshot.config_writable() {
            let need_sep = any_notice;
            any_notice = true;
            let short = shorten_home(self.snapshot.config_path());
            notice_band(root_ui, "notice_readonly", need_sep, p, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(12.0, 6.0);
                    ui.label(
                        RichText::new(format!(
                            "mprisence cannot write to {short}, so the greyed settings are changed in that file."
                        ))
                        .font(theme::font_regular(14.0))
                        .color(p.ink),
                    );
                    if theme::action_button(ui, "Open file", false, true, true, p).clicked() {
                        actions.push(UiAction::OpenConfigFile);
                    }
                });
            });
        }

        if self.snapshot.connection == ServiceConnection::Stopped
            && !self.snapshot.is_broken_stopped()
        {
            let need_sep = any_notice;
            any_notice = true;
            notice_band(root_ui, "notice_off", need_sep, p, |ui| {
                ui.label(
                    RichText::new("Off. Nothing shows on Discord.")
                        .font(theme::font_regular(14.0))
                        .color(p.ink),
                );
            });
        } else if self.snapshot.is_running() && !self.snapshot.discord_connected() {
            let need_sep = any_notice;
            any_notice = true;
            notice_band(root_ui, "notice_nodiscord", need_sep, p, |ui| {
                ui.label(
                    RichText::new("Cannot connect to Discord. Is it open?")
                        .font(theme::font_regular(14.0))
                        .color(p.ink),
                );
            });
        }

        if self.snapshot.show_tray_icon {
            match self.snapshot.tray {
                TrayStatus::Available => {}
                TrayStatus::UnavailableGnome => {
                    let need_sep = any_notice;
                    notice_band(root_ui, "notice_notray_gnome", need_sep, p, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(12.0, 6.0);
                            ui.label(
                                RichText::new(
                                    "This desktop needs an extension to show tray icons.",
                                )
                                .font(theme::font_regular(14.0))
                                .color(p.ink),
                            );
                            if theme::action_button(ui, "Get the extension", false, true, true, p)
                                .clicked()
                            {
                                actions.push(UiAction::OpenExtensionUrl);
                            }
                        });
                    });
                }
                TrayStatus::UnavailableOther => {
                    let need_sep = any_notice;
                    let _ = any_notice;
                    notice_band(root_ui, "notice_notray_other", need_sep, p, |ui| {
                        ui.label(
                            RichText::new("This desktop does not show tray icons.")
                                .font(theme::font_regular(14.0))
                                .color(p.ink),
                        );
                    });
                }
            }
        }
    }

    fn draw_stage(&mut self, ui: &mut Ui, stacked_header: bool, now: Instant, p: &Palette) {
        let activities: Vec<ActivityInfo> = self
            .snapshot
            .state
            .as_ref()
            .map(|s| s.activities.clone())
            .unwrap_or_default();

        if !activities.is_empty() && self.selected_activity >= activities.len() {
            self.selected_activity = 0;
        }

        if stacked_header {
            ui.label(
                RichText::new("Preview")
                    .font(theme::font_regular(14.0))
                    .color(p.dim),
            );
            ui.add_space(4.0);
            if !activities.is_empty() {
                self.draw_preview_combo(ui, &activities, ui.available_width(), p);
            }
            ui.add_space(10.0);
        } else {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Preview")
                        .font(theme::font_regular(14.0))
                        .color(p.dim),
                );
                if !activities.is_empty() {
                    let combo_w = (ui.available_width()).min(300.0);
                    self.draw_preview_combo(ui, &activities, combo_w, p);
                }
            });
            ui.add_space(10.0);
        }

        if let Some(act) = activities.get(self.selected_activity) {
            let dimmed = !self.snapshot.is_running()
                || !self.snapshot.discord_connected()
                || act.playback_state == "paused";
            let pos_ms = self.snapshot.live_position_ms(act, now);
            self.draw_discord_card(ui, act, pos_ms, dimmed, p);
        } else {
            draw_empty_card(ui, &self.snapshot, p);
        }
    }

    fn draw_preview_combo(
        &mut self,
        ui: &mut Ui,
        activities: &[ActivityInfo],
        width: f32,
        p: &Palette,
    ) {
        let selected_label = activities
            .get(self.selected_activity)
            .map(|a| reorder_for_display(&a.player_name).into_owned())
            .unwrap_or_default();

        ui.scope(|ui| {
            ui.visuals_mut().widgets.inactive.bg_fill = p.field;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = p.field;
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, p.edge);
            let resp = ComboBox::from_id_salt("preview_player")
                .width(width.max(120.0))
                .selected_text(RichText::new(selected_label).color(p.ink))
                .show_ui(ui, |ui| {
                    for (idx, act) in activities.iter().enumerate() {
                        let label = reorder_for_display(&act.player_name).into_owned();
                        ui.selectable_value(&mut self.selected_activity, idx, label);
                    }
                });
            ui.ctx().accesskit_node_builder(resp.response.id, |node| {
                node.set_label("Preview player");
            });
        });
    }

    fn draw_discord_card(
        &mut self,
        ui: &mut Ui,
        act: &ActivityInfo,
        pos_ms: Option<u64>,
        dimmed: bool,
        p: &Palette,
    ) {
        let heading_color = if dimmed { p.dc_dimmed_ink } else { p.dc_ink };
        let body_color = if dimmed { p.dc_dimmed_ink } else { p.dc_dim };
        let elapsed_color = if dimmed { p.dc_dim } else { p.dc_elapsed };
        let max_w = 440.0_f32.min(ui.available_width());

        let cover_tex = act
            .cover_url
            .as_deref()
            .and_then(|u| self.cover_cache.get_or_load(ui.ctx(), u));

        Frame::new()
            .fill(p.dc_bg)
            .stroke(Stroke::new(1.0, p.dc_border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_max_width((max_w - 24.0).max(160.0));
                ui.set_min_width((max_w - 24.0).max(160.0));

                ui.horizontal(|ui| {
                    let verb = activity_verb(&act.activity_type);
                    let raw_header = format!("{verb} {}", act.player_name);
                    let header_text = reorder_for_display(&raw_header);
                    ui.label(
                        RichText::new(header_text.as_ref())
                            .font(theme::font_regular(13.0))
                            .color(heading_color),
                    );
                    if act.is_example == Some(true) {
                        ui.label(
                            RichText::new("Example")
                                .font(theme::font_regular(13.0))
                                .color(body_color),
                        );
                    }
                });
                ui.add_space(9.0);

                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let (cov_rect, _) = ui.allocate_exact_size(Vec2::splat(86.0), Sense::hover());
                    if let Some(tex) = cover_tex {
                        let tint = if dimmed {
                            egui::Color32::from_rgba_unmultiplied(200, 200, 200, 155)
                        } else {
                            egui::Color32::WHITE
                        };
                        ui.painter().image(
                            tex.id(),
                            cov_rect,
                            Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                            tint,
                        );
                        ui.painter().rect_stroke(
                            cov_rect,
                            CornerRadius::same(4),
                            Stroke::new(1.0, p.dc_border),
                            StrokeKind::Inside,
                        );
                    } else {
                        let id = act
                            .player_id
                            .as_deref()
                            .or_else(|| {
                                self.snapshot
                                    .players
                                    .iter()
                                    .find(|p| p.name.eq_ignore_ascii_case(&act.player_name))
                                    .map(|p| p.id.as_str())
                            })
                            .unwrap_or(act.player_name.as_str());
                        theme::draw_player_icon(ui, cov_rect, id, &act.player_name);
                    }

                    let text_w = ui.available_width().max(80.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_w, 86.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            if !act.details.is_empty() {
                                let txt = reorder_for_display(&act.details);
                                let lbl = ui.add(
                                    egui::Label::new(
                                        RichText::new(txt.as_ref())
                                            .font(theme::font_semibold(ui.ctx(), 15.0))
                                            .color(heading_color),
                                    )
                                    .truncate(),
                                );
                                lbl.on_hover_text(txt.as_ref());
                            }
                            if !act.state.is_empty() {
                                let txt = reorder_for_display(&act.state);
                                let lbl = ui.add(
                                    egui::Label::new(
                                        RichText::new(txt.as_ref())
                                            .font(theme::font_regular(14.0))
                                            .color(body_color),
                                    )
                                    .truncate(),
                                );
                                lbl.on_hover_text(txt.as_ref());
                            }
                            if !act.large_text.is_empty() {
                                let txt = reorder_for_display(&act.large_text);
                                let lbl = ui.add(
                                    egui::Label::new(
                                        RichText::new(txt.as_ref())
                                            .font(theme::font_regular(14.0))
                                            .color(body_color),
                                    )
                                    .truncate(),
                                );
                                lbl.on_hover_text(txt.as_ref());
                            }

                            if let Some(pos) = pos_ms {
                                ui.add_space(2.0);
                                if act.activity_type.eq_ignore_ascii_case("listening") {
                                    if let Some(dur) = act.duration_ms.filter(|&d| d > 0) {
                                        draw_progress_bar(
                                            ui,
                                            pos,
                                            dur,
                                            heading_color,
                                            body_color,
                                            p.dc_track,
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} played",
                                                format_duration(pos)
                                            ))
                                            .font(theme::font_regular(13.0))
                                            .color(elapsed_color),
                                        );
                                    }
                                } else {
                                    ui.label(
                                        RichText::new(format!("{} played", format_duration(pos)))
                                            .font(theme::font_regular(13.0))
                                            .color(elapsed_color),
                                    );
                                }
                            }
                        },
                    );
                });
            });
    }

    fn draw_open_now(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        ui.label(
            RichText::new("Open now")
                .font(theme::font_semibold(ui.ctx(), 16.0))
                .color(p.ink),
        );
        ui.add_space(8.0);

        if self.snapshot.connection == ServiceConnection::Connecting {
            ui.label(
                RichText::new("Connecting to mprisence…")
                    .font(theme::font_regular(14.0))
                    .color(p.dim),
            );
            return;
        }

        if self.snapshot.connection == ServiceConnection::Stopped {
            ui.label(
                RichText::new("Start Show on Discord to see open players.")
                    .font(theme::font_regular(14.0))
                    .color(p.dim),
            );
            return;
        }

        let open: Vec<PlayerRow> = self.snapshot.open_players().into_iter().cloned().collect();
        if open.is_empty() {
            ui.label(
                RichText::new("No players are open.")
                    .font(theme::font_regular(14.0))
                    .color(p.dim),
            );
            return;
        }

        let selected_id = self
            .snapshot
            .state
            .as_ref()
            .and_then(|s| s.activities.get(self.selected_activity))
            .and_then(|a| a.player_id.as_deref())
            .map(str::to_owned);

        let activities = self
            .snapshot
            .state
            .as_ref()
            .map(|s| s.activities.as_slice())
            .unwrap_or(&[]);

        for row in open {
            let status = self.snapshot.row_status(&row);
            let blocked = matches!(status, RowStatus::NotAllowed | RowStatus::WebDisabled);
            let is_busy = self.snapshot.busy_players.iter().any(|b| b == &row.id);
            let can_toggle = !blocked && self.snapshot.config_writable() && !is_busy;
            let checked = row.shown && !blocked;
            let is_selected = selected_id.as_deref() == Some(row.id.as_str());
            let matching_activity_idx = activities
                .iter()
                .position(|a| a.player_id.as_deref() == Some(row.id.as_str()));

            let frame_fill = if is_selected {
                p.fill
            } else {
                egui::Color32::TRANSPARENT
            };
            Frame::new()
                .fill(frame_fill)
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;

                        let ck_label = format!("Show {} on Discord", row.name);
                        let ck = theme::checkbox(ui, checked, can_toggle, &ck_label, p);
                        if ck.changed() {
                            actions.push(UiAction::TogglePlayer {
                                id: row.id.clone(),
                                shown: !row.shown,
                            });
                        }

                        let (ic_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                        theme::draw_player_icon(ui, ic_rect, &row.id, &row.name);

                        let status_text = match &status {
                            RowStatus::None => "",
                            RowStatus::New => "New",
                            RowStatus::Paused => "Paused",
                            RowStatus::OnDiscord => "On Discord",
                            RowStatus::Refused(_) => "Discord refused it",
                            RowStatus::NotAllowed => "Not on your allowed list",
                            RowStatus::WebDisabled => "Website detection is off",
                        };
                        let status_w = if status_text.is_empty() {
                            0.0
                        } else {
                            let st_font = match status {
                                RowStatus::New => theme::font_semibold(ui.ctx(), 13.0),
                                _ => theme::font_regular(13.0),
                            };
                            ui.painter()
                                .layout_no_wrap(status_text.to_owned(), st_font, p.dim)
                                .size()
                                .x
                                + 12.0
                        };

                        let mid_w = (ui.available_width() - status_w).max(60.0);
                        let row_sense = if matching_activity_idx.is_some() {
                            Sense::click()
                        } else {
                            Sense::hover()
                        };
                        let row_resp = ui
                            .allocate_ui_with_layout(
                                Vec2::new(mid_w, 34.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    let nm = reorder_for_display(&row.name);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(nm.as_ref())
                                                .font(theme::font_regular(14.0))
                                                .color(p.ink),
                                        )
                                        .truncate(),
                                    );
                                    if let Some(title) =
                                        row.title.as_deref().filter(|t| !t.trim().is_empty())
                                    {
                                        let t = reorder_for_display(title);
                                        let t_lbl = ui.add(
                                            egui::Label::new(
                                                RichText::new(t.as_ref())
                                                    .font(theme::font_regular(13.0))
                                                    .color(p.dim),
                                            )
                                            .truncate(),
                                        );
                                        t_lbl.on_hover_text(t.as_ref());
                                    }
                                },
                            )
                            .response;
                        let click_resp = ui.interact(
                            row_resp.rect,
                            ui.scope_id().with(("preview_row", &row.id)),
                            row_sense,
                        );
                        if matching_activity_idx.is_some() {
                            ui.ctx().accesskit_node_builder(click_resp.id, |node| {
                                node.set_role(egui::accesskit::Role::Button);
                                node.set_label(format!("Preview {}", row.name));
                            });
                            if click_resp.has_focus() {
                                theme::draw_focus_ring(ui, click_resp.rect, 4.0, p);
                            }
                            if click_resp.clicked() {
                                if let Some(idx) = matching_activity_idx {
                                    self.selected_activity = idx;
                                }
                            }
                        }

                        if !status_text.is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (color, font) = match &status {
                                    RowStatus::New => (p.ink, theme::font_semibold(ui.ctx(), 13.0)),
                                    RowStatus::Refused(_) => (p.bad, theme::font_regular(13.0)),
                                    _ => (p.dim, theme::font_regular(13.0)),
                                };
                                let lbl =
                                    ui.label(RichText::new(status_text).font(font).color(color));
                                if let RowStatus::Refused(Some(reason)) = &status {
                                    lbl.on_hover_text(reason);
                                }
                            });
                        }
                    });
                });
        }
    }
}

fn notice_band(
    root_ui: &mut Ui,
    id: &str,
    top_border: bool,
    p: &Palette,
    content: impl FnOnce(&mut Ui),
) {
    if top_border {
        Panel::top(format!("{id}_line"))
            .exact_size(1.0)
            .frame(Frame::new().fill(p.line))
            .show_separator_line(false)
            .show(root_ui, |_ui| {});
    }
    Panel::top(id)
        .frame(
            Frame::new()
                .fill(p.fill)
                .inner_margin(Margin::symmetric(16, 9)),
        )
        .show_separator_line(false)
        .show(root_ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn draw_empty_card(ui: &mut Ui, snap: &AppSnapshot, p: &Palette) {
    let max_w = 440.0_f32.min(ui.available_width());
    let (title, body) = if snap.is_broken_stopped() {
        (
            "config.toml needs a fix",
            "Fix the mistake above to start mprisence.",
        )
    } else if snap.connection == ServiceConnection::Stopped {
        (
            "Nothing showing on Discord",
            "Turn on Show on Discord to start sharing what is playing.",
        )
    } else if !snap.discord_connected() {
        (
            "Waiting for Discord",
            "Open Discord to start showing your activity.",
        )
    } else {
        (
            "Nothing playing",
            "Play something in a supported player to see it here.",
        )
    };

    Frame::new()
        .fill(p.dc_bg)
        .stroke(Stroke::new(1.0, p.dc_border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_max_width((max_w - 32.0).max(160.0));
            ui.set_min_width((max_w - 32.0).max(160.0));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(title)
                        .font(theme::font_semibold(ui.ctx(), 15.0))
                        .color(p.dc_dimmed_ink),
                );
                ui.label(
                    RichText::new(body)
                        .font(theme::font_regular(14.0))
                        .color(p.dc_dim),
                );
            });
        });
}

fn draw_progress_bar(
    ui: &mut Ui,
    pos_ms: u64,
    dur_ms: u64,
    fill_color: egui::Color32,
    text_color: egui::Color32,
    track_color: egui::Color32,
) {
    let frac = (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
    let left_txt = format_duration(pos_ms);
    let right_txt = format_duration(dur_ms);
    let font = theme::font_regular(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(left_txt).font(font.clone()).color(text_color));
        let bar_w = (ui.available_width() - 40.0).max(40.0);
        let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, 4.0), Sense::hover());
        ui.painter()
            .rect_filled(bar_rect, CornerRadius::same(4), track_color);
        let filled = Rect::from_min_size(bar_rect.min, Vec2::new(bar_rect.width() * frac, 4.0));
        ui.painter()
            .rect_filled(filled, CornerRadius::same(4), fill_color);
        ui.label(RichText::new(right_txt).font(font).color(text_color));
    });
}

pub struct DesktopApp {
    view: StatusView,
    backend: BackendClient,
    backend_rx: mpsc::Receiver<BackendEvent>,
    _portal: PortalWatcher,
    portal_rx: mpsc::Receiver<PortalEvent>,
    instance: Option<InstanceGuard>,
    last_tick: Instant,
}

impl DesktopApp {
    pub fn new(ctx: &Context, instance: Option<InstanceGuard>) -> Self {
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

        Self {
            view: StatusView::new(AppSnapshot::default()),
            backend,
            backend_rx,
            _portal: portal,
            portal_rx,
            instance,
            last_tick: Instant::now(),
        }
    }

    fn drain_events(&mut self, ctx: &Context) {
        if let Some(guard) = self.instance.as_ref() {
            if guard.try_recv_activate().is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }

        while let Ok(ev) = self.portal_rx.try_recv() {
            match ev {
                PortalEvent::Theme(scheme) => self.view.snapshot.theme = scheme,
                PortalEvent::Tray(tray) => self.view.snapshot.tray = tray,
            }
        }

        while let Ok(ev) = self.backend_rx.try_recv() {
            match ev {
                BackendEvent::Snapshot {
                    connection,
                    state,
                    fetched_at,
                    players,
                    local_config_path,
                    local_config_error,
                    local_config_writable,
                } => {
                    let s = &mut self.view.snapshot;
                    s.connection = connection;
                    s.state = state;
                    s.state_fetched_at = Some(fetched_at);
                    s.players = players;
                    s.local_config_path = local_config_path;
                    s.local_config_error = local_config_error;
                    s.local_config_writable = local_config_writable;
                    if let Some(tr) = s.transition {
                        if (tr == PowerTransition::Starting
                            && connection == ServiceConnection::Running)
                            || (tr == PowerTransition::Stopping
                                && connection == ServiceConnection::Stopped)
                        {
                            s.transition = None;
                        }
                    }
                }
                BackendEvent::PlayerUpdated { id, ok, message } => {
                    self.view.snapshot.busy_players.retain(|b| b != &id);
                    if !ok {
                        self.view.snapshot.status_message = message;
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
                    let path = self.view.snapshot.config_path().to_string();
                    self.backend.send(BackendCommand::OpenPath(path));
                }
                UiAction::RecheckConfig => {
                    self.view.snapshot.status_message = None;
                    self.backend.send(BackendCommand::Refresh);
                }
                UiAction::BackupAndUseDefaults => {
                    self.backend.send(BackendCommand::BackupAndReset);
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
        self.drain_events(&ctx);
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
}
