//! Controls only the Players page draws.

use egui::{Align2, Color32, CornerRadius, RichText, Role, Sense, Stroke, Ui, Vec2, WidgetInfo};

use crate::controls;
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};

/// One of a few choices side by side. Returns the one clicked.
pub fn segments(ui: &mut Ui, options: &[(&str, &str)], on: usize, p: &Palette) -> Option<usize> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let room = ui.available_width() / options.len() as f32 - 2.0;
        for (i, (label, name)) in options.iter().enumerate() {
            let chosen = on == i;
            let font = theme::font_regular(14.0);
            let wide = ui
                .painter()
                .layout_no_wrap((*label).to_owned(), font.clone(), p.ink)
                .size()
                .x;
            let size = Vec2::new((wide + 22.0).min(room), 28.0);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let fill = if chosen {
                p.sel
            } else if response.hovered() {
                p.hov
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
            ui.painter().with_clip_rect(rect.shrink(2.0)).text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                font,
                p.ink,
            );
            response.widget_info(|| WidgetInfo::selected(Role::Button, true, chosen, *name));
            controls::named(ui, &response, name);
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

/// A line that says why something is off, with the button that changes it.
pub fn note(ui: &mut Ui, text: &str, button: Option<(&str, &str, bool)>, p: &Palette) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
        words(ui, text, 14.0, p.ink);
        if let Some((label, name, enabled)) = button {
            clicked = controls::button(ui, label, name, enabled, p);
        }
    });
    ui.add_space(SPACE_4);
    clicked
}

pub fn words(ui: &mut Ui, text: &str, size: f32, color: Color32) {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(theme::font_regular(size))
                .color(color),
        )
        .wrap(),
    );
}

pub fn warning(ui: &mut Ui, text: &str, p: &Palette) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE_4 + 2.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        let c = rect.center() + Vec2::new(0.0, 2.0);
        let at = |x: f32, y: f32| c + Vec2::new(x, y);
        let stroke = Stroke::new(1.3, p.bad);
        ui.painter().add(egui::Shape::closed_line(
            vec![at(0.0, -7.0), at(6.5, 5.0), at(-6.5, 5.0)],
            stroke,
        ));
        ui.painter()
            .line_segment([at(0.0, -3.0), at(0.0, 1.0)], stroke);
        ui.painter().circle_filled(at(0.0, 3.0), 0.9, p.bad);
        words(ui, text, 13.0, p.bad);
    });
}

/// A subheading inside a page of settings.
pub fn section(ui: &mut Ui, title: &str, p: &Palette) {
    ui.add_space(SPACE_12 + SPACE_4);
    ui.label(
        RichText::new(title)
            .font(theme::font_semibold(ui.ctx(), 14.0))
            .color(p.ink),
    );
    ui.add_space(SPACE_4);
}

/// The back button and the title of a page inside the Players page.
pub fn page_head(ui: &mut Ui, title: &str, p: &Palette) -> bool {
    let mut back = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let font = theme::font_regular(14.0);
        let text = ui
            .painter()
            .layout_no_wrap("Players".to_owned(), font.clone(), p.ink);
        let size = Vec2::new(text.size().x + 28.0, 28.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let fill = if response.hovered() { p.hov } else { p.fill };
        ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
        let c = rect.left_center() + Vec2::new(10.0, 0.0);
        let stroke = Stroke::new(1.5, p.ink);
        ui.painter()
            .line_segment([c + Vec2::new(3.0, -4.0), c + Vec2::new(-1.0, 0.0)], stroke);
        ui.painter()
            .line_segment([c + Vec2::new(-1.0, 0.0), c + Vec2::new(3.0, 4.0)], stroke);
        ui.painter().text(
            rect.left_center() + Vec2::new(19.0, 0.0),
            Align2::LEFT_CENTER,
            "Players",
            font,
            p.ink,
        );
        let name = "Back to Players";
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
        controls::named(ui, &response, name);
        if response.has_focus() {
            theme::draw_focus_ring(ui, rect, 4.0, p);
        }
        back = response.clicked();
        ui.add(
            egui::Label::new(
                RichText::new(title)
                    .font(theme::font_semibold(ui.ctx(), 16.0))
                    .color(p.ink),
            )
            .truncate(),
        );
    });
    ui.add_space(SPACE_8);
    back
}

/// A name that opens something, over an optional dim line.
pub fn name_button(
    ui: &mut Ui,
    label: &str,
    name: &str,
    under: Option<&str>,
    dim: bool,
    p: &Palette,
) -> bool {
    let width = ui.available_width();
    let backdrop = ui.painter().add(egui::Shape::Noop);
    let drawn = ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_width(width);
        let line = |ui: &mut Ui, text: &str, size: f32, color: Color32| {
            let shown = crate::bidi::reorder_for_display(text);
            let text = RichText::new(shown.as_ref())
                .font(theme::font_regular(size))
                .color(color);
            ui.add(egui::Label::new(text).truncate().selectable(false));
        };
        line(ui, label, 14.0, if dim { p.dim } else { p.ink });
        if let Some(under) = under {
            line(ui, under, 13.0, p.dim);
        }
    });
    let rect = drawn.response.rect;
    let id = ui.scope_id().with(("name", name));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    controls::named(ui, &response, name);
    if response.hovered() {
        let shape = egui::Shape::rect_filled(rect.expand(3.0), 4, p.hov);
        ui.painter().set(backdrop, shape);
    }
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    response.clicked()
}

/// A square button with a pen on it.
pub fn pen_button(ui: &mut Ui, name: &str, enabled: bool, p: &Palette) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.0), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    controls::named(ui, &response, name);
    if enabled && response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(4), p.hov);
    }
    let stroke = Stroke::new(1.4, if enabled { p.ink } else { p.line });
    let c = rect.center();
    let at = |x: f32, y: f32| c + Vec2::new(x, y);
    ui.painter().add(egui::Shape::closed_line(
        vec![
            at(-5.0, 5.0),
            at(-4.0, 1.5),
            at(2.5, -5.0),
            at(5.0, -2.5),
            at(-1.5, 4.0),
        ],
        stroke,
    ));
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    enabled && response.clicked()
}
