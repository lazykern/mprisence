use std::collections::BTreeMap;
use std::time::Instant;

use egui::{
    Align, Align2, CentralPanel, Context, CornerRadius, Frame, Id, Key, Layout, Margin, Modifiers,
    Panel, Pos2, Rect, Response, RichText, Role, ScrollArea, Sense, TextEdit, Ui, UiBuilder, Vec2,
};

use super::card::{CardEditor, Part};
use super::forms::{Forms, Undo};
use super::players::{self, PlayersPage};
use super::rows::Rows;
use super::search::{self, Search};
use super::settings;
use crate::controls::{self, Mark};
use crate::cover::CoverCache;
use crate::model::{shorten_home, AppSnapshot, ServiceConnection, TrayStatus, UiAction};
use crate::report::ReportSnapshot;
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};
use crate::uninstall::Outcome as UninstallOutcome;

pub const HEADING_ROW: f32 = 28.0;
const WIDE_FROM: f32 = 820.0;
/// From this height a narrow window keeps the preview above an inner page.
const PIN_PREVIEW_FROM: f32 = 560.0;
const STAGE_WIDE: f32 = 350.0;

fn search_id() -> Id {
    Id::unique("search")
}

/// Gives the keyboard to the first control drawn after this.
fn focus_what_follows(ui: &mut Ui) {
    let id = Id::unique("focus_anchor");
    ui.memory_mut(|m| {
        m.request_focus(id);
        m.move_focus(egui::FocusDirection::Next);
    });
    ui.interact(
        Rect::from_min_size(ui.cursor().min, Vec2::ZERO),
        id,
        Sense::focusable_noninteractive(),
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemReportWindow {
    pub text: String,
    pub copied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallWindow {
    pub path: String,
    pub running: bool,
    pub focus_cancel: bool,
    pub reasons: Vec<String>,
    pub nothing_deleted: bool,
    pub trash_reason: Option<String>,
}

pub struct View {
    pub snapshot: AppSnapshot,
    pub selected_player: Option<String>,
    pub cover_cache: CoverCache,
    pub tab: Tab,
    pub search: Search,
    pub forms: Forms,
    pub players: PlayersPage,
    pub card: CardEditor,
    pub problem_report: Option<ProblemReportWindow>,
    pub uninstall: Option<UninstallWindow>,
    pub(crate) skip_close_guard: bool,
    pub(crate) close_after_uninstall: bool,
    pub(super) asked: Option<Asked>,
    /// Where the last frame put the things that have to line up.
    pub layout: BTreeMap<String, Rect>,
}

/// Where the preview leads away from the page it is on, once the frame is drawn.
pub(super) enum Asked {
    Settings(String),
    Part(Part, String, String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Status,
    Players,
    Settings,
}

impl Tab {
    pub const ALL: [(Tab, &'static str); 3] = [
        (Tab::Status, "Status"),
        (Tab::Players, "Players"),
        (Tab::Settings, "Settings"),
    ];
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
            cover_cache: CoverCache::with_loader(std::sync::Arc::new(|_| None)),
            tab: Tab::default(),
            search: Search::default(),
            forms: Forms::default(),
            players: PlayersPage::default(),
            card: CardEditor::default(),
            problem_report: None,
            uninstall: None,
            skip_close_guard: false,
            close_after_uninstall: false,
            asked: None,
            layout: BTreeMap::new(),
        }
    }

    pub fn open_problem_report(&mut self) -> ReportSnapshot {
        self.problem_report = Some(ProblemReportWindow {
            text: "Building the report...".to_string(),
            copied: false,
        });
        ReportSnapshot::from(&self.snapshot)
    }

    pub fn problem_report_ready(&mut self, text: String) {
        if let Some(report) = &mut self.problem_report {
            report.text = text;
        }
    }

    pub fn open_uninstall(&mut self) {
        let Some(path) = self.snapshot.appimage.as_ref() else {
            return;
        };
        self.problem_report = None;
        self.uninstall = Some(UninstallWindow {
            path: shorten_home(&path.display().to_string()),
            running: false,
            focus_cancel: true,
            reasons: Vec::new(),
            nothing_deleted: false,
            trash_reason: None,
        });
    }

    pub fn begin_uninstall(&mut self) -> bool {
        let Some(window) = self.uninstall.as_mut() else {
            return false;
        };
        if window.running {
            return false;
        }
        window.running = true;
        window.focus_cancel = false;
        window.reasons.clear();
        window.nothing_deleted = false;
        window.trash_reason = None;
        true
    }

    pub fn uninstall_finished(&mut self, outcome: UninstallOutcome) {
        match outcome {
            UninstallOutcome::Closed => {
                self.uninstall = None;
                self.skip_close_guard = true;
                self.close_after_uninstall = true;
            }
            UninstallOutcome::Failed {
                reasons,
                nothing_deleted,
            } => {
                if let Some(window) = self.uninstall.as_mut() {
                    window.running = false;
                    window.focus_cancel = true;
                    window.reasons = reasons;
                    window.nothing_deleted = nothing_deleted;
                    window.trash_reason = None;
                }
            }
            UninstallOutcome::TrashFailed { reason, path } => {
                log::warn!("Could not move {} to the trash: {reason}", path.display());
                if let Some(window) = self.uninstall.as_mut() {
                    window.running = false;
                    window.focus_cancel = true;
                    window.path = shorten_home(&path.display().to_string());
                    window.reasons.clear();
                    window.nothing_deleted = false;
                    window.trash_reason = Some(reason);
                }
            }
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
        // An open menu takes Escape for itself.
        let menu_open = egui::Popup::is_any_open(&ctx);
        let modal_open = self.problem_report.is_some() || self.uninstall.is_some();
        let palette = theme::apply_theme(&ctx, self.snapshot.theme);
        // This ui was made before the theme was set, and its panels copy its style.
        ui.set_style(ctx.global_style());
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

        crate::icons::set_players(ui.ctx(), &self.snapshot.icons);
        self.forms.observe_mode(&self.snapshot);
        // Answered writes settle before a mended file clears their errors.
        self.card.settle_drafts(&self.forms);
        if self.forms.observe_file(&self.snapshot) {
            self.card.mended();
            self.players.mended();
        }
        self.request_preview(&mut actions);
        if self.skip_close_guard {
            // The successful uninstall closes without saving drafts or restarting anything.
        } else if self.uninstall.as_ref().is_some_and(|window| window.running) {
            if ctx.input(|input| input.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        } else {
            self.guard_close(&ctx, &palette, &mut actions);
        }
        self.draw_notices(ui, edge, &palette, &mut actions);

        let status = self.tab == Tab::Status && !self.search.open;
        let idle = self.idle().filter(|_| status && self.card.open.is_none());
        let footer = self.snapshot.status_message.clone().or_else(|| {
            (idle != Some(Idle::NoList))
                .then(|| self.snapshot.problem.clone())
                .flatten()
        });
        self.draw_footer(ui, footer, edge, &palette, &mut actions);
        self.card.note_input(ui);

        CentralPanel::default()
            .frame(Frame::new().fill(palette.bg))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if !status {
                    let area = ui.available_rect_before_wrap();
                    if wide && self.has_stage() {
                        let right = self.draw_stage_column(ui, area, edge, now, &palette);
                        ui.scope_builder(UiBuilder::new().max_rect(right), |ui| {
                            self.draw_page(ui, edge, &palette, &mut actions);
                        });
                    } else {
                        self.draw_page(ui, edge, &palette, &mut actions);
                    }
                    return;
                }
                if let Some(idle) = idle {
                    draw_idle(ui, idle, edge, &palette, &mut actions);
                    return;
                }
                let area = ui.available_rect_before_wrap();
                let margin = Margin::symmetric(edge as i8, SPACE_12 as i8);
                let stage = self.has_stage();
                if wide && stage {
                    let right = self.draw_stage_column(ui, area, edge, now, &palette);
                    ui.scope_builder(UiBuilder::new().max_rect(right), |ui| {
                        ScrollArea::vertical()
                            .id_salt("open_now_scroll_wide")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::new().inner_margin(margin).show(ui, |ui| {
                                    self.draw_inspector(ui, &palette, &mut actions);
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
                                self.draw_inspector(ui, &palette, &mut actions);
                            });
                        });
                }
            });

        self.draw_problem_report(&ctx, &palette, &mut actions);
        self.draw_uninstall(&ctx, &palette, &mut actions);
        self.open_asked(&mut actions);
        if !menu_open && !modal_open {
            self.close_search_on_escape(&ctx, &mut actions);
        }
        actions
    }

    fn draw_problem_report(&mut self, ctx: &Context, p: &Palette, actions: &mut Vec<UiAction>) {
        let Some(report) = self.problem_report.as_mut() else {
            return;
        };
        let mut copy = false;
        let mut open = false;
        let mut close = false;
        let width = (ctx.content_rect().width() - 32.0).clamp(240.0, 620.0);
        let height = (ctx.content_rect().height() - 220.0).max(80.0);
        let modal = egui::Modal::new(Id::unique("problem_report")).show(ctx, |ui| {
            ui.set_max_width(width);
            ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
            theme::heading(ui, "Problem report", p);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Read this before you share it. It can contain file names and links.",
                    )
                    .font(theme::font_regular(13.0))
                    .color(p.dim),
                )
                .wrap(),
            );
            ScrollArea::vertical()
                .id_salt("problem_report_text")
                .max_height(height)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&report.text)
                                .font(egui::FontId::monospace(12.0))
                                .color(p.ink),
                        )
                        .selectable(true)
                        .wrap(),
                    );
                });
            if report.copied {
                controls::hint(ui, "Copied. Paste it into your GitHub issue.", p);
            }
            ui.add_space(SPACE_8);
            ui.horizontal_wrapped(|ui| {
                copy = controls::button(ui, "Copy", "Copy", true, p);
                open = controls::button(ui, "Open GitHub", "Open GitHub", true, p);
                close = controls::button(ui, "Close", "Close", true, p);
            });
        });
        if copy {
            ctx.copy_text(report.text.clone());
            report.copied = true;
            ctx.request_repaint();
        }
        if open {
            actions.push(UiAction::OpenGitHubIssue);
        }
        if close || modal.should_close() || ctx.input(|input| input.key_pressed(Key::Escape)) {
            self.problem_report = None;
        }
    }

    fn draw_uninstall(&mut self, ctx: &Context, p: &Palette, actions: &mut Vec<UiAction>) {
        let Some(window) = self.uninstall.as_ref() else {
            return;
        };
        let path = window.path.clone();
        let running = window.running;
        let focus_cancel = window.focus_cancel;
        let reasons = window.reasons.clone();
        let trash_failed = window.trash_reason.is_some();
        let mut cancel = false;
        let mut confirm = false;
        let width = (ctx.content_rect().width() - 32.0).clamp(240.0, 440.0);
        let modal = egui::Modal::new(Id::unique("uninstall")).show(ctx, |ui| {
            ui.set_max_width(width);
            ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
            theme::heading(ui, "Uninstall mprisence?", p);
            if trash_failed {
                ui.add(
                    egui::Label::new(
                        "mprisence is turned off, but the file could not be moved to the trash. Delete it yourself:",
                    )
                    .wrap(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&path)
                            .font(egui::FontId::monospace(12.0))
                            .color(p.ink),
                    )
                    .wrap(),
                );
            } else {
                ui.add(
                    egui::Label::new(
                        "This stops mprisence and removes it from login, the app menu and your browser. It also moves this file to the trash:",
                    )
                    .wrap(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&path)
                            .font(egui::FontId::monospace(12.0))
                            .color(p.ink),
                    )
                    .wrap(),
                );
                ui.add(egui::Label::new("Your settings are kept.").wrap());
                if let Some((first, rest)) = reasons.split_first() {
                    controls::error_line(ui, &format!("Could not finish: {first}"), p);
                    for reason in rest {
                        controls::error_line(ui, reason, p);
                    }
                    controls::hint(ui, "The AppImage was not deleted.", p);
                }
            }
            if running {
                controls::hint(ui, "Uninstalling...", p);
            }
            ui.add_space(SPACE_8);
            ui.horizontal_wrapped(|ui| {
                if trash_failed {
                    let close_button = theme::action_button(ui, "Close", false, false, true, p);
                    controls::named(ui, &close_button, "Close");
                    if focus_cancel {
                        close_button.request_focus();
                    }
                    cancel = close_button.clicked();
                } else {
                    let cancel_button =
                        theme::action_button(ui, "Cancel", false, false, !running, p);
                    controls::named(ui, &cancel_button, "Cancel");
                    let uninstall_button =
                        theme::action_button(ui, "Uninstall", false, false, !running, p);
                    controls::named(ui, &uninstall_button, "Uninstall");
                    if focus_cancel && !running {
                        cancel_button.request_focus();
                    }
                    cancel = cancel_button.clicked();
                    confirm = uninstall_button.clicked();
                }
            });
        });
        if focus_cancel {
            if let Some(window) = self.uninstall.as_mut() {
                window.focus_cancel = false;
            }
        }
        if confirm && !running {
            actions.push(UiAction::Uninstall);
        } else if !running
            && (cancel || modal.should_close() || ctx.input(|input| input.key_pressed(Key::Escape)))
        {
            self.uninstall = None;
        }
    }

    fn open_asked(&mut self, actions: &mut Vec<UiAction>) {
        match self.asked.take() {
            Some(Asked::Settings(id)) => {
                self.open_tab(Tab::Players, actions);
                self.players.open_settings(&id);
            }
            Some(Asked::Part(part, id, name)) => {
                self.open_tab(Tab::Status, actions);
                self.card.open(part, &id, &name);
            }
            None => {}
        }
    }

    /// With Discord closed the service publishes nothing, so there is no card to show.
    fn has_stage(&self) -> bool {
        self.card.open.is_some()
            || self.snapshot.discord_connected()
            || self
                .snapshot
                .state
                .as_ref()
                .is_some_and(|s| !s.activities.is_empty())
    }

    /// The preview on the left of a wide window. Returns what is left of it.
    fn draw_stage_column(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        edge: f32,
        now: Instant,
        p: &Palette,
    ) -> Rect {
        let margin = Margin::symmetric(edge as i8, SPACE_12 as i8);
        let (left, right) = area.split_left_right_at_x(area.left() + STAGE_WIDE);
        ui.painter().rect_filled(
            Rect::from_min_size(right.min, Vec2::new(1.0, right.height())),
            CornerRadius::ZERO,
            p.line,
        );
        ui.scope_builder(UiBuilder::new().max_rect(left), |ui| {
            ScrollArea::vertical()
                .id_salt("stage_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::new().inner_margin(margin).show(ui, |ui| {
                        self.draw_stage(ui, true, now, p);
                    });
                });
        });
        Rect::from_min_max(right.min + Vec2::new(1.0, 0.0), right.max)
    }

    fn draw_header(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<UiAction>) {
        let width = ui.ctx().content_rect().width();
        let narrow = width <= 560.0;
        // A narrow window gives the whole header to the search while it is open.
        let crowded = narrow && self.search.open;
        ui.horizontal(|ui| {
            ui.set_min_height(HEADING_ROW);
            ui.set_width(ui.available_width());

            if !crowded {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (tab, label) in Tab::ALL {
                    let chosen = self.tab == tab && !self.search.open;
                    let resp = draw_tab(ui, label, chosen, narrow, p);
                    if tab == Tab::Status {
                        self.mark("tab", resp.rect);
                    }
                    if resp.clicked() {
                        self.open_tab(tab, actions);
                    }
                }
                ui.spacing_mut().item_spacing.x = SPACE_8;
                ui.add_space(SPACE_4);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = SPACE_8;
                if !crowded {
                    let on = self.snapshot.connection.is_on();
                    let enabled = self.snapshot.transition.is_none()
                        && !self.snapshot.is_broken_stopped()
                        && self.snapshot.connection != ServiceConnection::Connecting;
                    let label = crate::model::power_label(self.snapshot.transition);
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
                    ui.add_space(SPACE_4);
                }
                self.draw_search_field(ui, narrow, p, actions);
            });
        });
    }

    fn draw_search_field(
        &mut self,
        ui: &mut Ui,
        narrow: bool,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let id = search_id();
        if self.search.open && controls::mark_button(ui, Mark::Remove, "Close search", true, p) {
            self.leave_page(p, actions);
            self.search.close();
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        let wanted = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F));
        let down = ui.memory(|m| m.has_focus(id))
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        let hint = if narrow && !self.search.open {
            "Search"
        } else {
            "Find a player or setting"
        };
        let field = ui.add(
            TextEdit::singleline(&mut self.search.text)
                .id(id)
                .hint_text(hint)
                .desired_width(if narrow && self.search.open {
                    ui.available_width()
                } else {
                    ui.available_width().min(380.0)
                })
                .margin(Margin {
                    left: 25,
                    right: 6,
                    top: 4,
                    bottom: 4,
                }),
        );
        theme::draw_magnifier(ui, field.rect, p);
        controls::named(ui, &field, "Find a player or setting");
        self.mark("search", field.rect);
        if wanted {
            field.request_focus();
        }
        // Focus alone leaves the page as it is, so the keyboard can pass through.
        if (wanted || down || field.clicked() || field.changed()) && !self.search.open {
            self.leave_page(p, actions);
            self.search.open = true;
            actions.push(UiAction::ReadStartup);
        }
        self.search.enter_results |= down;
    }

    /// Runs after the page, so a field among the results drops its text first.
    fn close_search_on_escape(&mut self, ctx: &Context, actions: &mut Vec<UiAction>) {
        if !self.search.open || !ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        let palette = Palette::for_scheme(self.snapshot.theme);
        self.leave_page(&palette, actions);
        self.search.close();
        ctx.memory_mut(|m| m.request_focus(search_id()));
        ctx.request_repaint();
    }

    /// A player that gets its own section may be named differently from then on.
    pub fn player_renamed(&mut self, from: &str, to: &str) {
        if self.selected_player.as_deref() == Some(from) {
            self.selected_player = Some(to.to_string());
        }
        self.card.renamed(from, to);
    }

    pub fn restored(&mut self, result: Result<String, String>, can_undo: bool) {
        // The broken-file notice asks from any page, and only Settings has the row.
        let row_shown = self.tab == Tab::Settings && !self.search.open;
        self.snapshot.status_message = result.as_ref().err().filter(|_| !row_shown).cloned();
        let by_service = self.snapshot.is_running();
        if result.is_ok() {
            self.card.restored();
            self.players.close_editors();
        }
        self.forms.restored(result, can_undo, by_service);
    }

    /// Before the page or the results go away.
    fn leave_page(&mut self, p: &Palette, actions: &mut Vec<UiAction>) {
        Rows {
            forms: &mut self.forms,
            snapshot: &self.snapshot,
            p: *p,
            actions,
        }
        .commit_numbers();
        self.forms.reveal = None;
        self.forms.hit = None;
    }

    /// Differs from one page to another.
    pub(super) fn page(&self) -> (Tab, Id, bool) {
        (self.tab, self.players.page_id(), self.search.open)
    }

    pub fn open_tab(&mut self, tab: Tab, actions: &mut Vec<UiAction>) {
        let palette = Palette::for_scheme(self.snapshot.theme);
        self.leave_page(&palette, actions);
        self.players.leave();
        self.tab = tab;
        self.search.close();
        self.card.close();
        self.forms.ask = None;
        self.forms.open_editor = None;
        self.forms.allowed.close();
        if tab == Tab::Settings {
            actions.push(UiAction::ReadStartup);
        }
    }

    /// Opens a card panel on the player in the preview, for every player.
    fn open_card(&mut self, part: Part, actions: &mut Vec<UiAction>) {
        let state = self.snapshot.state.as_ref();
        let playing = state.and_then(|s| {
            let chosen = s
                .activities
                .iter()
                .find(|a| Some(&a.player_id) == self.selected_player.as_ref());
            chosen.or(s.activities.first())
        });
        let (id, name) = match playing {
            Some(act) => (act.player_id.clone(), act.player_name.clone()),
            None => self
                .snapshot
                .open_players()
                .first()
                .map(|row| (row.id.clone(), row.name.clone()))
                .unwrap_or_default(),
        };
        self.open_tab(Tab::Status, actions);
        self.card.open_for_every(part, &id, &name);
    }

    /// A narrow window has the preview above the settings of a player that is showing.
    fn draw_player_preview(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(id) = self.players.previewed() else {
            return;
        };
        let state = self.snapshot.state.as_ref();
        if state.is_some_and(|s| s.activities.iter().any(|a| a.player_id == id)) {
            self.draw_stage(ui, false, Instant::now(), p);
            ui.add_space(SPACE_12);
        }
    }

    /// The Allowed players row of the Settings page.
    fn show_allowed(&mut self, actions: &mut Vec<UiAction>) {
        self.open_tab(Tab::Settings, actions);
        let path = crate::store::key("allowed_players");
        self.forms.reveal = Some(path.clone());
        self.forms.hit = Some(path);
    }

    /// Search results, Players and Settings: one scrolling column, under the head of an
    /// inner page of Players.
    fn draw_page(&mut self, ui: &mut Ui, edge: f32, p: &Palette, actions: &mut Vec<UiAction>) {
        let players = !self.search.open && self.tab == Tab::Players;
        let narrow = players && ui.ctx().content_rect().width() < WIDE_FROM;
        let headed = players && self.players.has_head();
        // A short window has no room to keep the preview in place as well.
        let pinned = narrow && headed && ui.available_height() >= PIN_PREVIEW_FROM;
        let side = edge as i8;
        if headed {
            let margin = Margin {
                left: side,
                right: side,
                top: SPACE_12 as i8,
                bottom: 0,
            };
            Frame::new().inner_margin(margin).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if pinned {
                    self.draw_player_preview(ui, p);
                }
                let mut rows = Rows {
                    forms: &mut self.forms,
                    snapshot: &self.snapshot,
                    p: *p,
                    actions,
                };
                self.players.head(ui, &mut rows);
            });
        }
        let salt = if self.search.open {
            Id::unique("search_scroll")
        } else if self.tab == Tab::Settings {
            Id::unique("settings_scroll")
        } else {
            self.players.page_id()
        };
        ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let top = if headed { 3 } else { SPACE_12 as i8 };
                let margin = Margin {
                    left: side,
                    right: side,
                    top,
                    bottom: SPACE_12 as i8,
                };
                Frame::new().inner_margin(margin).show(ui, |ui| {
                    if narrow && !pinned {
                        self.draw_player_preview(ui, p);
                    }
                    if std::mem::take(&mut self.search.enter_results) {
                        focus_what_follows(ui);
                    }
                    let mut rows = Rows {
                        forms: &mut self.forms,
                        snapshot: &self.snapshot,
                        p: *p,
                        actions,
                    };
                    if players {
                        let shown = self.players.page_id();
                        let asked = self.players.show(ui, &mut rows, &mut self.cover_cache);
                        let state = self.snapshot.state.as_ref();
                        let has = |id: &str| {
                            state.is_some_and(|s| s.activities.iter().any(|a| a.player_id == id))
                        };
                        if let Some(id) = self.players.take_preview(has) {
                            self.selected_player = Some(id);
                        }
                        if asked {
                            self.show_allowed(actions);
                        }
                        // The head of another page is drawn above what has just been drawn.
                        if self.players.page_id() != shown {
                            ui.ctx().request_discard("another inner page");
                        }
                        return;
                    }
                    if self.search.open {
                        let found = search::show(ui, &mut rows, &mut self.search);
                        if let Some(id) = self.search.leads.take() {
                            self.open_tab(Tab::Players, actions);
                            self.players.open_settings(&id);
                            ui.ctx().request_discard("another inner page");
                        } else if let Some(path) = found {
                            self.open_tab(Tab::Settings, actions);
                            self.forms.reveal = Some(path.clone());
                            self.forms.hit = Some(path);
                        }
                    } else {
                        match settings::show(ui, &mut rows) {
                            Some(settings::Leads::Card(part)) => self.open_card(part, actions),
                            Some(settings::Leads::Every { website }) => {
                                self.open_tab(Tab::Players, actions);
                                self.players.open_every(website);
                            }
                            None => {}
                        }
                    }
                });
            });
    }

    fn draw_footer(
        &mut self,
        root_ui: &mut Ui,
        message: Option<String>,
        edge: f32,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let restart = self.forms.restart_needed(&self.snapshot);
        let saved = self.forms.saved.clone();
        if message.is_none() && !restart && saved.is_none() {
            return;
        }
        Panel::bottom("footer")
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(edge as i8, SPACE_8 as i8)),
            )
            .show_separator_line(true)
            .show(root_ui, |ui| {
                let small = |text: &str| {
                    RichText::new(text)
                        .font(theme::font_regular(13.0))
                        .color(p.dim)
                };
                if let Some(message) = message {
                    ui.label(small(&message));
                }
                if !restart && saved.is_none() {
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    if restart {
                        ui.label("Restart mprisence to change how it updates.");
                        if controls::button(ui, "Restart", "Restart mprisence", true, p) {
                            actions.push(UiAction::RestartService);
                        }
                    }
                    if let Some(saved) = saved {
                        ui.label(small(&saved.text));
                        if saved.undo != Undo::None && controls::button(ui, "Undo", "Undo", true, p)
                        {
                            self.card.undone(saved.ticket);
                            self.undo(saved.undo, actions);
                        }
                    }
                });
            });
    }

    fn undo(&mut self, undo: Undo, actions: &mut Vec<UiAction>) {
        self.forms.saved = None;
        match undo {
            Undo::None => {}
            Undo::Restore => actions.push(UiAction::UndoRestore),
            Undo::Remove { id, label } => {
                actions.push(UiAction::Players(players::Action::Remove {
                    id,
                    label,
                    undoable: false,
                }))
            }
            Undo::Write { token, changes } => {
                actions.push(self.forms.submit_undo(token, changes));
            }
            Undo::Changes(changes) => {
                if let Some(settings) = self.snapshot.settings.as_ref() {
                    actions.push(self.forms.submit(settings, changes, "Undone", false));
                }
            }
        }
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
                    let detail = broken.detail();
                    if !detail.is_empty() {
                        ui.label(
                            RichText::new(&detail)
                                .font(theme::font_regular(13.0))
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

        // With no card to say it, the notice does.
        let carded = self.has_stage() && self.idle().is_none();
        let status = self.tab == Tab::Status && !self.search.open && self.card.open.is_none();
        if let Some(line) = self.mistaken_line().filter(|_| status && !carded) {
            band(root_ui, "notice_line", p.bad_bg, &mut |ui| {
                ui.vertical(|ui| self.mistake_note(ui, line, p));
            });
        }

        // The Settings page says it under the setting itself.
        let said_below = self.tab == Tab::Settings && !self.search.open;
        if self.snapshot.show_tray_note() && !said_below {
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

fn draw_tab(ui: &mut Ui, label: &str, chosen: bool, narrow: bool, p: &Palette) -> Response {
    let font = theme::font_regular(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.ink);
    let pad = if narrow { 6.0 } else { SPACE_12 };
    let size = Vec2::new(galley.size().x + 2.0 * pad, HEADING_ROW);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if chosen {
        p.sel
    } else if response.hovered() {
        p.hov
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, p.ink);
    response.widget_info(|| egui::WidgetInfo::selected(Role::Tab, true, chosen, label));
    controls::named(ui, &response, label);
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    response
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
