use std::sync::{Arc, Mutex};

use eframe::egui;
use mprisence_desktop::{app, single_instance, tray};

fn main() -> eframe::Result<()> {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--tray") {
        if let Err(err) = tray::run_tray() {
            eprintln!("mprisence-desktop --tray: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let wake_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let wake_cb = {
        let slot = wake_slot.clone();
        move || {
            if let Some(ctx) = slot.lock().unwrap().as_ref() {
                ctx.request_repaint();
            }
        }
    };

    // On software GL (llvmpipe) Mesa spawns one thread per host CPU core by default.
    // Limiting lp threads keeps memory and thread count low in headless/VM runs.
    if std::env::var_os("LP_NUM_THREADS").is_none() {
        std::env::set_var("LP_NUM_THREADS", "1");
    }

    let instance_guard = match single_instance::acquire_or_activate(wake_cb) {
        single_instance::InstanceAcquire::Primary(guard) => Some(guard),
        single_instance::InstanceAcquire::ForwardedToExisting => return Ok(()),
        single_instance::InstanceAcquire::Unavailable => None,
    };

    let (win_w, win_h) = parse_window_size(&args).unwrap_or((700.0, 640.0));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("mprisence")
        .with_inner_size([win_w, win_h])
        .with_min_inner_size([440.0, 360.0])
        .with_app_id("io.github.lazykern.mprisence");

    if let Some(icon) = build_window_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        dithering: false,
        ..Default::default()
    };

    eframe::run_native(
        "mprisence",
        options,
        Box::new(move |cc| {
            *wake_slot.lock().unwrap() = Some(cc.egui_ctx.clone());
            Ok(Box::new(app::DesktopApp::new(&cc.egui_ctx, instance_guard)))
        }),
    )
}

fn parse_window_size(args: &[String]) -> Option<(f32, f32)> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--size" {
            let val = iter.next()?;
            let (w, h) = val.split_once('x')?;
            return Some((w.parse().ok()?, h.parse().ok()?));
        }
    }
    None
}

fn build_window_icon() -> Option<egui::IconData> {
    let (w, h, argb) = tray::build_logo_argb32();
    let mut rgba = Vec::with_capacity(argb.len());
    for chunk in argb.chunks_exact(4) {
        rgba.push(chunk[1]);
        rgba.push(chunk[2]);
        rgba.push(chunk[3]);
        rgba.push(chunk[0]);
    }
    Some(egui::IconData {
        rgba,
        width: w as u32,
        height: h as u32,
    })
}
