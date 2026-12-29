//! Controls only the Players page draws.

use egui::{Color32, CornerRadius, RichText, Role, Sense, Stroke, Ui, Vec2, WidgetInfo};

use crate::controls;
use crate::theme::{self, Palette, SPACE_12, SPACE_4, SPACE_8};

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
        back = controls::back_button(ui, "Players", "Back to Players", p).clicked();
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

/// A name that opens something.
pub fn name_button(ui: &mut Ui, label: &str, name: &str, dim: bool, p: &Palette) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    controls::named(ui, &response, name);
    if response.hovered() {
        let around = rect.expand2(Vec2::new(4.0, 0.0));
        ui.painter()
            .rect_filled(around, CornerRadius::same(4), p.hov);
    }
    if response.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    let color = if dim { p.dim } else { p.ink };
    let shown = crate::bidi::reorder_for_display(label).into_owned();
    let mut job = egui::text::LayoutJob::simple_singleline(shown, theme::font_regular(14.0), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let text = ui.painter().layout_job(job);
    let at = rect.left_center() - Vec2::new(0.0, text.size().y / 2.0);
    let elided = text.elided;
    ui.painter().galley(at, text, color);
    let response = if elided {
        response.on_hover_text(label)
    } else {
        response
    };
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
