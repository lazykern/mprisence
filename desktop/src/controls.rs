//! Small controls the pages share. Each takes the name a screen reader says.

use egui::style::WidgetVisuals;
use egui::text::LayoutJob;
use egui::{Id, Key, Rect, Response, RichText, Role, Sense, TextEdit, Ui, Vec2, WidgetInfo};

use crate::theme::{self, Palette, SPACE_4, SPACE_8};

pub fn named(ui: &Ui, response: &Response, name: &str) {
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(name);
    });
}

pub fn button(ui: &mut Ui, label: &str, name: &str, enabled: bool, p: &Palette) -> bool {
    let response = theme::action_button(ui, label, false, false, enabled, p);
    named(ui, &response, name);
    response.clicked()
}

pub fn primary(ui: &mut Ui, label: &str, name: &str, enabled: bool, p: &Palette) -> bool {
    let response = theme::action_button(ui, label, true, false, enabled, p);
    named(ui, &response, name);
    response.clicked()
}

/// A checkbox with its words beside it. Clicking either one counts.
pub fn check(
    ui: &mut Ui,
    checked: bool,
    enabled: bool,
    name: &str,
    text: Option<&str>,
    p: &Palette,
) -> bool {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE_8;
        ui.spacing_mut().interact_size.y = 20.0;
        let mut clicked = theme::checkbox(ui, checked, enabled, name, p).clicked();
        if let Some(text) = text {
            let color = if enabled { p.ink } else { p.dim };
            let label = egui::Label::new(
                RichText::new(text)
                    .font(theme::font_regular(14.0))
                    .color(color),
            )
            .wrap()
            .selectable(false)
            .sense(Sense::hover() | Sense::CLICK);
            clicked |= ui.add(label).clicked();
        }
        enabled && clicked
    })
    .inner
}

/// One of a few choices side by side. Returns the one clicked.
pub fn segments(ui: &mut Ui, options: &[(&str, &str)], on: usize, p: &Palette) -> Option<usize> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        // Labels are cut only when all of them together do not fit.
        let natural: f32 = options
            .iter()
            .map(|(label, _)| {
                let font = theme::font_regular(14.0);
                let text = ui
                    .painter()
                    .layout_no_wrap((*label).to_owned(), font, p.ink);
                text.size().x + 24.0
            })
            .sum();
        let room = if natural <= ui.available_width() {
            f32::INFINITY
        } else {
            ui.available_width() / options.len() as f32 - 2.0
        };
        for (i, (label, name)) in options.iter().enumerate() {
            let chosen = on == i;
            let font = theme::font_regular(14.0);
            let mut job = LayoutJob::simple_singleline((*label).to_owned(), font, p.ink);
            job.wrap.max_width = room - 22.0;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let size = Vec2::new(galley.size().x + 22.0, 28.0);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let fill = if chosen {
                p.sel
            } else if response.hovered() {
                p.hov
            } else {
                egui::Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 4.0, fill);
            ui.painter()
                .galley(rect.center() - galley.size() / 2.0, galley, p.ink);
            response.widget_info(|| WidgetInfo::selected(Role::Button, true, chosen, *name));
            named(ui, &response, name);
            if response.has_focus() {
                theme::draw_focus_ring(ui, rect, 4.0, p);
            }
            if response.clicked() {
                picked = Some(i);
            }
        }
    });
    picked
}

/// A drawn chevron and where it leads back to.
pub fn back_button(ui: &mut Ui, label: &str, name: &str, p: &Palette) -> Response {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font_regular(14.0), p.ink);
    let size = Vec2::new(text.size().x + 28.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if response.hovered() { p.hov } else { p.fill };
    ui.painter().rect_filled(rect, 4.0, fill);
    let c = rect.left_center() + Vec2::new(10.0, 0.0);
    let stroke = egui::Stroke::new(1.5, p.ink);
    ui.painter()
        .line_segment([c + Vec2::new(3.0, -4.0), c + Vec2::new(-1.0, 0.0)], stroke);
    ui.painter()
        .line_segment([c + Vec2::new(-1.0, 0.0), c + Vec2::new(3.0, 4.0)], stroke);
    ui.painter().galley(
        rect.left_center() + Vec2::new(19.0, -text.size().y / 2.0),
        text,
        p.ink,
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    named(ui, &response, name);
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    response
}

/// The mark that says a box opens a list.
pub fn chevron(ui: &Ui, rect: Rect, visuals: &WidgetVisuals, _open: bool) {
    let c = rect.center();
    let at = |x: f32, y: f32| c + Vec2::new(x, y);
    let stroke = egui::Stroke::new(1.5, visuals.fg_stroke.color);
    ui.painter()
        .line_segment([at(-4.0, -2.0), at(0.0, 2.0)], stroke);
    ui.painter()
        .line_segment([at(0.0, 2.0), at(4.0, -2.0)], stroke);
}

/// Returns the option picked, when it differs from the one shown.
pub fn choice(
    ui: &mut Ui,
    id: Id,
    name: &str,
    options: &[&str],
    selected: Option<usize>,
    enabled: bool,
    p: &Palette,
) -> Option<usize> {
    let shown = selected.and_then(|i| options.get(i)).copied().unwrap_or("");
    let mut picked = None;
    let response = ui
        .add_enabled_ui(enabled, |ui| {
            egui::ComboBox::from_id_salt(id)
                .icon(chevron)
                .selected_text(RichText::new(shown).color(if enabled { p.ink } else { p.dim }))
                .show_ui(ui, |ui| {
                    for (i, option) in options.iter().enumerate() {
                        if ui.selectable_label(selected == Some(i), *option).clicked() {
                            picked = Some(i);
                        }
                    }
                })
                .response
        })
        .inner;
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ComboBox, enabled, name);
        info.current_text_value = Some(shown.to_string());
        info
    });
    named(ui, &response, name);
    if response.has_focus() {
        theme::draw_focus_ring(ui, response.rect, 4.0, p);
    }
    picked.filter(|i| selected != Some(*i))
}

pub struct Edited {
    pub response: Response,
    pub changed: bool,
    pub entered: bool,
    pub escaped: bool,
}

pub struct Field<'a> {
    pub id: Id,
    pub name: &'a str,
    pub hint: &'a str,
    pub width: f32,
    pub enabled: bool,
    pub password: bool,
    pub lines: usize,
}

impl Field<'_> {
    pub fn show(self, ui: &mut Ui, text: &mut String) -> Edited {
        let edit = if self.lines > 1 {
            TextEdit::multiline(text)
                .desired_rows(self.lines)
                .font(egui::TextStyle::Monospace)
        } else {
            TextEdit::singleline(text).password(self.password)
        };
        let response = ui.add_enabled(
            self.enabled,
            edit.id(self.id)
                .hint_text(self.hint)
                .desired_width(self.width)
                .margin(egui::Margin::symmetric(6, 4)),
        );
        named(ui, &response, self.name);
        let escaped = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
        let entered =
            self.lines == 1 && response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        Edited {
            changed: response.changed(),
            entered,
            escaped,
            response,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Up,
    Down,
    Remove,
}

/// The ground of a small square button.
pub fn square_button(
    ui: &mut Ui,
    name: &str,
    enabled: bool,
    p: &Palette,
) -> (egui::Rect, Response) {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.0), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    named(ui, &response, name);
    if enabled && response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), p.hov);
    }
    (rect, response)
}

/// A square button drawn as an arrow or a cross.
pub fn mark_button(ui: &mut Ui, mark: Mark, name: &str, enabled: bool, p: &Palette) -> bool {
    let (rect, response) = square_button(ui, name, enabled, p);
    let color = if enabled { p.ink } else { p.line };
    let stroke = egui::Stroke::new(1.5, color);
    let c = rect.center();
    let at = |x: f32, y: f32| c + Vec2::new(x, y);
    let painter = ui.painter();
    match mark {
        Mark::Up => {
            painter.line_segment([at(0.0, 5.0), at(0.0, -5.0)], stroke);
            painter.line_segment([at(-4.0, -1.0), at(0.0, -5.0)], stroke);
            painter.line_segment([at(0.0, -5.0), at(4.0, -1.0)], stroke);
        }
        Mark::Down => {
            painter.line_segment([at(0.0, -5.0), at(0.0, 5.0)], stroke);
            painter.line_segment([at(-4.0, 1.0), at(0.0, 5.0)], stroke);
            painter.line_segment([at(0.0, 5.0), at(4.0, 1.0)], stroke);
        }
        Mark::Remove => {
            painter.line_segment([at(-3.5, -3.5), at(3.5, 3.5)], stroke);
            painter.line_segment([at(-3.5, 3.5), at(3.5, -3.5)], stroke);
        }
    }
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    enabled && response.clicked()
}

fn text_line(ui: &mut Ui, text: &str, color: egui::Color32) {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(theme::font_regular(13.0))
                .color(color),
        )
        .wrap(),
    );
}

pub fn hint(ui: &mut Ui, text: &str, p: &Palette) {
    text_line(ui, text, p.dim);
}

/// Said under the control it is about.
pub fn error_line(ui: &mut Ui, text: &str, p: &Palette) {
    ui.add_space(SPACE_4);
    text_line(ui, text, p.bad);
}
