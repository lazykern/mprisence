//! The first frame is drawn before anything asks for a second one.

use std::time::Instant;

use mprisence_desktop::app::View;
use mprisence_desktop::model::{AppSnapshot, ServiceConnection};

fn fills(shape: &egui::Shape, out: &mut Vec<egui::Color32>) {
    match shape {
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| fills(s, out)),
        egui::Shape::Rect(rect) => out.push(rect.fill),
        _ => {}
    }
}

#[test]
fn the_first_frame_is_already_in_the_theme_of_the_app() {
    let ctx = egui::Context::default();
    mprisence_desktop::fonts::install_fonts(&ctx);
    let mut view = View::new(AppSnapshot {
        connection: ServiceConnection::Connecting,
        ..Default::default()
    });
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        view.show(ui, Instant::now());
    });
    output.textures_delta.clear();
    let mut painted = Vec::new();
    output
        .shapes
        .iter()
        .for_each(|s| fills(&s.shape, &mut painted));
    let dark = egui::Visuals::dark().extreme_bg_color;
    assert!(!painted.contains(&dark), "{painted:?}");
}
