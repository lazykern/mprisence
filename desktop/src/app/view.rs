use std::collections::BTreeMap;
use std::time::Instant;

use egui::{
    Align, Align2, CentralPanel, CornerRadius, Frame, Layout, Margin, Panel, Pos2, Rect, RichText,
    Role, ScrollArea, Sense, Ui, UiBuilder, Vec2,
};

use crate::cover::CoverCache;
use crate::model::{shorten_home, AppSnapshot, ServiceConnection, TrayStatus, UiAction};
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};

pub const HEADING_ROW: f32 = 28.0;
const WIDE_FROM: f32 = 820.0;
const STAGE_WIDE: f32 = 350.0;

pub struct View {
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

impl View {
    pub fn new(snapshot: AppSnapshot) -> Self {
        Self {
            snapshot,
            selected_player: None,
            cover_cache: CoverCache::default(),
            layout: BTreeMap::new(),
        }
    }

    pub(super) fn mark(&mut self, key: impl Into<String>, rect: Rect) {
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
