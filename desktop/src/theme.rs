use egui::{
    Align2, Color32, Context, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, Role, Sense,
    Shadow, Stroke, StrokeKind, ThemePreference, Ui, Vec2, Visuals, WidgetInfo,
};

use crate::fonts::SEMIBOLD_FAMILY;
use crate::model::ColorScheme;

pub const SPACE_4: f32 = 4.0;
pub const SPACE_8: f32 = 8.0;
pub const SPACE_12: f32 = 12.0;
pub const SPACE_16: f32 = 16.0;

/// Left and right edge shared by the header, headings, cards and rows.
pub fn edge(window_width: f32) -> f32 {
    if window_width <= 560.0 {
        SPACE_12
    } else {
        SPACE_16
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub field: Color32,
    pub fill: Color32,
    pub hov: Color32,
    pub ink: Color32,
    pub dim: Color32,
    pub line: Color32,
    pub edge: Color32,
    pub ac: Color32,
    pub onac: Color32,
    pub sel: Color32,
    pub bad: Color32,
    pub bad_bg: Color32,
    pub dc_bg: Color32,
    pub dc_ink: Color32,
    pub dc_dim: Color32,
    pub dc_border: Color32,
    pub dc_track: Color32,
    pub dc_elapsed: Color32,
    pub dc_dimmed_ink: Color32,
    pub dc_part: Color32,
    pub dc_part_hover: Color32,
    pub code_value: Color32,
    pub code_block: Color32,
    pub knob_light: Color32,
    pub btn_on_notice: Color32,
    pub ck_disabled_edge: Color32,
}

impl Palette {
    pub fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Light => Self::light(),
            ColorScheme::Dark => Self::dark(),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: rgb(0xf7, 0xf7, 0xf7),
            field: rgb(0xff, 0xff, 0xff),
            fill: rgb(0xe7, 0xe7, 0xe7),
            hov: rgb(0xda, 0xda, 0xda),
            ink: rgb(0x1b, 0x1b, 0x1b),
            dim: rgb(0x57, 0x57, 0x57),
            line: rgb(0xda, 0xda, 0xda),
            edge: rgb(0x8a, 0x8a, 0x8a),
            ac: rgb(0x1d, 0x74, 0x43),
            onac: rgb(0xff, 0xff, 0xff),
            sel: rgb(0xd3, 0xe8, 0xdb),
            bad: rgb(0xb3, 0x26, 0x1e),
            bad_bg: rgb(0xfa, 0xe2, 0xdf),
            dc_bg: rgb(0xff, 0xff, 0xff),
            dc_ink: rgb(0x17, 0x18, 0x1b),
            dc_dim: rgb(0x4b, 0x4e, 0x56),
            dc_border: rgb(0xd9, 0xdb, 0xe0),
            dc_track: rgb(0xcf, 0xd0, 0xd5),
            dc_elapsed: rgb(0x1a, 0x6d, 0x3c),
            dc_dimmed_ink: rgb(0x55, 0x58, 0x5f),
            dc_part: rgb(0xef, 0xef, 0xf1),
            dc_part_hover: rgb(0xe0, 0xe0, 0xe5),
            code_value: rgb(0x7a, 0x3e, 0x9d),
            code_block: rgb(0x1f, 0x62, 0xb8),
            knob_light: rgb(0xff, 0xff, 0xff),
            btn_on_notice: rgb(0xff, 0xff, 0xff),
            ck_disabled_edge: rgb(0xb9, 0xb9, 0xb9),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg: rgb(0x1e, 0x1e, 0x1e),
            field: rgb(0x15, 0x15, 0x15),
            fill: rgb(0x2e, 0x2e, 0x2e),
            hov: rgb(0x3b, 0x3b, 0x3b),
            ink: rgb(0xe8, 0xe8, 0xe8),
            dim: rgb(0xab, 0xab, 0xab),
            line: rgb(0x36, 0x36, 0x36),
            edge: rgb(0x74, 0x74, 0x74),
            ac: rgb(0x62, 0xc0, 0x88),
            onac: rgb(0x0d, 0x20, 0x15),
            sel: rgb(0x26, 0x44, 0x2f),
            bad: rgb(0xff, 0x9a, 0x90),
            bad_bg: rgb(0x44, 0x22, 0x1f),
            dc_bg: rgb(0x2b, 0x2c, 0x31),
            dc_ink: rgb(0xf4, 0xf5, 0xf7),
            dc_dim: rgb(0xbc, 0xbf, 0xc7),
            dc_border: rgb(0x3a, 0x3c, 0x43),
            dc_track: rgb(0x5a, 0x5c, 0x64),
            dc_elapsed: rgb(0x6f, 0xd3, 0x9b),
            dc_dimmed_ink: rgb(0xb4, 0xb8, 0xc0),
            dc_part: rgb(0x39, 0x3a, 0x41),
            dc_part_hover: rgb(0x48, 0x4a, 0x52),
            code_value: rgb(0xd0, 0xa2, 0xee),
            code_block: rgb(0x86, 0xb7, 0xf5),
            knob_light: rgb(0x1e, 0x1e, 0x1e),
            btn_on_notice: rgb(0x1e, 0x1e, 0x1e),
            ck_disabled_edge: rgb(0x5a, 0x5a, 0x5a),
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_semibold(ctx: &Context, size: f32) -> FontId {
    let has_semi = ctx.fonts(|f| {
        f.families()
            .contains(&FontFamily::Name(SEMIBOLD_FAMILY.into()))
    });
    if has_semi {
        FontId::new(size, FontFamily::Name(SEMIBOLD_FAMILY.into()))
    } else {
        FontId::new(size, FontFamily::Proportional)
    }
}

pub fn heading(ui: &mut Ui, text: &str, p: &Palette) -> Response {
    let font = font_semibold(ui.ctx(), 16.0);
    ui.label(egui::RichText::new(text).font(font).color(p.ink))
}

pub fn apply_theme(ctx: &Context, scheme: ColorScheme) -> Palette {
    let p = Palette::for_scheme(scheme);
    let mut visuals = match scheme {
        ColorScheme::Light => Visuals::light(),
        ColorScheme::Dark => Visuals::dark(),
    };
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.bg;
    visuals.extreme_bg_color = p.field;
    visuals.faint_bg_color = p.fill;
    visuals.override_text_color = Some(p.ink);
    visuals.window_stroke = Stroke::new(1.0, p.line);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_corner_radius = CornerRadius::same(4);
    visuals.menu_corner_radius = CornerRadius::same(4);
    visuals.selection.bg_fill = p.sel;
    visuals.selection.stroke = Stroke::new(1.0, p.ac);

    visuals.widgets.noninteractive.bg_fill = p.bg;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.ink);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);

    visuals.widgets.inactive.bg_fill = p.field;
    visuals.widgets.inactive.weak_bg_fill = p.fill;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.edge);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.ink);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

    visuals.widgets.hovered.bg_fill = p.hov;
    visuals.widgets.hovered.weak_bg_fill = p.hov;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.edge);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.ink);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

    visuals.widgets.active.bg_fill = p.sel;
    visuals.widgets.active.weak_bg_fill = p.sel;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.ac);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.ink);
    visuals.widgets.active.corner_radius = CornerRadius::same(4);

    visuals.widgets.open.bg_fill = p.field;
    visuals.widgets.open.weak_bg_fill = p.fill;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.ac);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.ink);
    visuals.widgets.open.corner_radius = CornerRadius::same(4);

    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let egui_theme = match scheme {
        ColorScheme::Light => egui::Theme::Light,
        ColorScheme::Dark => egui::Theme::Dark,
    };
    let heading_font = font_semibold(ctx, 16.0);
    ctx.set_theme(ThemePreference::from(egui_theme));
    ctx.style_mut_of(egui_theme, |style| {
        style.visuals = visuals;
        style.spacing.item_spacing = Vec2::new(SPACE_8, SPACE_4);
        style.spacing.button_padding = Vec2::new(11.0, 4.0);
        style.spacing.interact_size = Vec2::new(28.0, 28.0);
        style.text_styles.insert(
            egui::TextStyle::Body,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Small,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
        style
            .text_styles
            .insert(egui::TextStyle::Heading, heading_font);
        style.animation_time = 0.0;
    });

    p
}

pub fn draw_focus_ring(ui: &Ui, rect: Rect, rounding: f32, p: &Palette) {
    ui.painter().rect_stroke(
        rect.expand(1.0),
        CornerRadius::same(rounding.round() as u8),
        Stroke::new(2.0, p.ac),
        StrokeKind::Outside,
    );
}

/// The glass inside the left edge of the search field.
pub fn draw_magnifier(ui: &Ui, field: Rect, p: &Palette) {
    let center = egui::pos2(field.left() + 12.0, field.center().y - 1.0);
    let stroke = Stroke::new(1.5, p.dim);
    ui.painter().circle_stroke(center, 4.5, stroke);
    ui.painter().line_segment(
        [center + Vec2::splat(3.2), center + Vec2::splat(6.5)],
        stroke,
    );
}

pub fn switch(ui: &mut Ui, on: bool, enabled: bool, label: &str, p: &Palette) -> Response {
    let desired = Vec2::new(36.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(
        desired,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let activated = enabled && response.clicked();

    response.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, on, label));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(Role::Switch);
        node.set_label(label);
    });

    if ui.is_rect_visible(rect) {
        let track_color = if on { p.ac } else { p.edge };
        let track_color = if enabled {
            track_color
        } else {
            track_color.gamma_multiply(0.6)
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), track_color);

        let knob_radius = 7.0;
        let knob_x = if on {
            rect.right() - 3.0 - knob_radius
        } else {
            rect.left() + 3.0 + knob_radius
        };
        let knob_center = Pos2::new(knob_x, rect.center().y);
        ui.painter()
            .circle_filled(knob_center, knob_radius, p.knob_light);

        if response.has_focus() {
            draw_focus_ring(ui, rect, 10.0, p);
        }
    }

    let mut response = response;
    if activated {
        response.mark_changed();
    }
    response
}

pub fn checkbox(ui: &mut Ui, checked: bool, enabled: bool, label: &str, p: &Palette) -> Response {
    let desired = Vec2::new(16.0, 16.0);
    let (rect, response) = ui.allocate_exact_size(
        desired,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, checked, label));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
    });

    if ui.is_rect_visible(rect) {
        let (fill, border, check_color) = if !enabled {
            let border = if checked { p.edge } else { p.ck_disabled_edge };
            let check = if checked { p.dim } else { Color32::TRANSPARENT };
            (Color32::TRANSPARENT, border, check)
        } else if checked {
            (p.ac, p.ac, p.onac)
        } else if response.hovered() {
            (p.field, p.ink, Color32::TRANSPARENT)
        } else {
            (p.field, p.edge, Color32::TRANSPARENT)
        };

        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
        }
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        if check_color != Color32::TRANSPARENT {
            let s = rect.size();
            let o = rect.min;
            let pts = [
                Pos2::new(o.x + s.x * 0.22, o.y + s.y * 0.53),
                Pos2::new(o.x + s.x * 0.43, o.y + s.y * 0.74),
                Pos2::new(o.x + s.x * 0.79, o.y + s.y * 0.29),
            ];
            ui.painter()
                .line_segment([pts[0], pts[1]], Stroke::new(2.0, check_color));
            ui.painter()
                .line_segment([pts[1], pts[2]], Stroke::new(2.0, check_color));
        }

        if response.has_focus() {
            draw_focus_ring(ui, rect, 4.0, p);
        }
    }

    let mut response = response;
    if enabled && response.clicked() {
        response.mark_changed();
    }
    response
}

pub fn action_button(
    ui: &mut Ui,
    label: &str,
    primary: bool,
    on_notice: bool,
    enabled: bool,
    p: &Palette,
) -> Response {
    let font = font_regular(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.ink);
    let desired = Vec2::new((galley.size().x + 22.0).max(28.0), 28.0);
    let (rect, response) = ui.allocate_exact_size(
        desired,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
    });

    if ui.is_rect_visible(rect) {
        let (bg, fg, stroke) = if !enabled {
            (Color32::TRANSPARENT, p.dim, Stroke::new(1.0, p.line))
        } else if primary {
            let bg = if response.hovered() {
                brighten(p.ac, 0.08)
            } else {
                p.ac
            };
            (bg, p.onac, Stroke::NONE)
        } else if response.hovered() {
            (p.hov, p.ink, Stroke::NONE)
        } else {
            let bg = if on_notice { p.btn_on_notice } else { p.fill };
            (bg, p.ink, Stroke::NONE)
        };

        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
        }
        if stroke != Stroke::NONE {
            ui.painter()
                .rect_stroke(rect, CornerRadius::same(4), stroke, StrokeKind::Inside);
        }
        ui.painter()
            .text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
        if response.has_focus() {
            draw_focus_ring(ui, rect, 4.0, p);
        }
    }

    response
}

fn brighten(c: Color32, amt: f32) -> Color32 {
    let f = |v: u8| -> u8 { ((v as f32) + (255.0 - v as f32) * amt).clamp(0.0, 255.0) as u8 };
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

pub fn draw_player_icon(ui: &Ui, rect: Rect, player_id: &str, name: &str) {
    let key = player_id
        .split_once(':')
        .map(|(_, k)| k)
        .unwrap_or(player_id)
        .to_ascii_lowercase();
    let (bg, kind) = match key.as_str() {
        "youtube_music" => (rgb(0xe8, 0x11, 0x2d), IconGlyph::YtMusic),
        "youtube" => (rgb(0xe8, 0x11, 0x2d), IconGlyph::Play),
        "vlc" => (rgb(0xff, 0xff, 0xff), IconGlyph::Vlc),
        "mpv" => (rgb(0x5a, 0x24, 0x60), IconGlyph::Mpv),
        "spotify" => (rgb(0x1e, 0xd7, 0x60), IconGlyph::Spotify),
        "strawberry" => (rgb(0xff, 0xff, 0xff), IconGlyph::Strawberry),
        "soundcloud" => (rgb(0xff, 0x5a, 0x1f), IconGlyph::Initial('S')),
        "bandcamp" => (rgb(0x1f, 0x9b, 0xc1), IconGlyph::Initial('B')),
        "tidal" => (rgb(0x11, 0x11, 0x11), IconGlyph::Initial('T')),
        "deezer" => (rgb(0x15, 0x12, 0x17), IconGlyph::Initial('D')),
        "apple_music" => (rgb(0xf2, 0x3b, 0x57), IconGlyph::Note),
        "cmus" => (rgb(0x1d, 0x1f, 0x21), IconGlyph::Cmus),
        "elisa" => (rgb(0x1c, 0x86, 0xc7), IconGlyph::Note),
        "mpd" => (rgb(0x3a, 0x5f, 0x8a), IconGlyph::Initial('M')),
        _ => (
            hash_hue(&key),
            IconGlyph::Initial(first_initial(name, &key)),
        ),
    };

    let rounding = CornerRadius::same((rect.width() * 0.23).round() as u8);
    let painter = ui.painter();
    painter.rect_filled(rect, rounding, bg);
    painter.rect_stroke(
        rect,
        rounding,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(128, 128, 128, 90)),
        StrokeKind::Inside,
    );

    let c = rect.center();
    let s = rect.width() / 24.0;
    let pt = |x: f32, y: f32| Pos2::new(rect.left() + x * s, rect.top() + y * s);

    match kind {
        IconGlyph::YtMusic => {
            painter.circle_stroke(c, 6.3 * s, Stroke::new(1.4 * s, Color32::WHITE));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(10.3, 9.0), pt(10.3, 15.0), pt(15.3, 12.0)],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        IconGlyph::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![pt(9.5, 7.8), pt(9.5, 16.2), pt(16.5, 12.0)],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        IconGlyph::Vlc => {
            let orange = rgb(0xf0, 0x8a, 0x1c);
            let dark_orange = rgb(0xd9, 0x6f, 0x0a);
            painter.add(egui::Shape::convex_polygon(
                vec![pt(9.7, 4.0), pt(14.3, 4.0), pt(15.2, 7.0), pt(8.8, 7.0)],
                orange,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(8.3, 9.0), pt(15.7, 9.0), pt(16.7, 12.4), pt(7.3, 12.4)],
                orange,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(6.8, 14.4), pt(17.2, 14.4), pt(18.1, 17.4), pt(5.9, 17.4)],
                orange,
                Stroke::NONE,
            ));
            painter.rect_filled(
                Rect::from_min_max(pt(4.0, 18.6), pt(20.0, 21.0)),
                CornerRadius::ZERO,
                dark_orange,
            );
        }
        IconGlyph::Mpv => {
            painter.circle_filled(c, 7.5 * s, rgb(0xe9, 0xdc, 0xea));
            painter.circle_filled(pt(12.6, 11.6), 5.0 * s, rgb(0x7d, 0x3f, 0x84));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(11.0, 8.8), pt(11.0, 14.6), pt(15.6, 11.7)],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        IconGlyph::Spotify => {
            let dark = rgb(0x0b, 0x1a, 0x10);
            painter.line_segment([pt(6.0, 9.4), pt(18.0, 10.4)], Stroke::new(1.7 * s, dark));
            painter.line_segment([pt(6.6, 12.7), pt(16.5, 13.7)], Stroke::new(1.6 * s, dark));
            painter.line_segment([pt(7.2, 15.7), pt(14.9, 16.6)], Stroke::new(1.5 * s, dark));
        }
        IconGlyph::Strawberry => {
            painter.circle_filled(pt(12.0, 13.2), 5.8 * s, rgb(0xd8, 0x22, 0x3a));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(8.0, 7.5), pt(12.0, 9.2), pt(16.0, 7.5), pt(12.0, 4.5)],
                rgb(0x3c, 0x8f, 0x3c),
                Stroke::NONE,
            ));
            let seed = rgb(0xff, 0xe0, 0x8a);
            painter.circle_filled(pt(9.8, 12.5), 0.7 * s, seed);
            painter.circle_filled(pt(12.0, 12.5), 0.7 * s, seed);
            painter.circle_filled(pt(14.2, 12.5), 0.7 * s, seed);
            painter.circle_filled(pt(10.8, 15.2), 0.7 * s, seed);
            painter.circle_filled(pt(13.2, 15.2), 0.7 * s, seed);
        }
        IconGlyph::Cmus => {
            let green = rgb(0x8a, 0xbf, 0x6a);
            let st = Stroke::new(1.7 * s, green);
            painter.line_segment([pt(7.0, 9.0), pt(10.0, 12.0)], st);
            painter.line_segment([pt(10.0, 12.0), pt(7.0, 15.0)], st);
            painter.line_segment([pt(12.0, 15.5), pt(17.0, 15.5)], st);
        }
        IconGlyph::Note => {
            painter.circle_filled(pt(9.5, 16.0), 2.3 * s, Color32::WHITE);
            painter.line_segment(
                [pt(11.3, 16.0), pt(11.3, 7.5)],
                Stroke::new(1.6 * s, Color32::WHITE),
            );
            painter.line_segment(
                [pt(11.3, 7.5), pt(16.5, 6.2)],
                Stroke::new(2.0 * s, Color32::WHITE),
            );
        }
        IconGlyph::Initial(ch) => {
            painter.text(
                c,
                Align2::CENTER_CENTER,
                ch.to_string(),
                font_semibold(ui.ctx(), rect.width() * 0.50),
                Color32::WHITE,
            );
        }
    }
}

enum IconGlyph {
    YtMusic,
    Play,
    Vlc,
    Mpv,
    Spotify,
    Strawberry,
    Cmus,
    Note,
    Initial(char),
}

fn first_initial(name: &str, fallback: &str) -> char {
    name.chars()
        .find(|c| !c.is_whitespace())
        .or_else(|| fallback.chars().next())
        .unwrap_or('?')
        .to_ascii_uppercase()
}

fn hash_hue(key: &str) -> Color32 {
    const HUES: [Color32; 8] = [
        rgb(0x5b, 0x6f, 0xb5),
        rgb(0xa0, 0x56, 0x7c),
        rgb(0x3f, 0x82, 0x79),
        rgb(0x9a, 0x6a, 0x2f),
        rgb(0x6d, 0x5a, 0xa8),
        rgb(0x4a, 0x7d, 0x46),
        rgb(0xb0, 0x56, 0x4a),
        rgb(0x3d, 0x7a, 0x9c),
    ];
    let mut h: usize = 0;
    for ch in key.chars() {
        h = (h * 31 + ch as usize) % 997;
    }
    HUES[h % HUES.len()]
}
