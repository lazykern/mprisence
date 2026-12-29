use std::sync::{Arc, Mutex};

use eframe::egui;
use mprisence_desktop::{activation, app, ipc, single_instance, tray};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

fn main() -> eframe::Result<()> {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--tray") {
        let done = tray::run_tray();
        ipc::finish_spawns();
        if let Err(err) = done {
            eprintln!("mprisence-desktop --tray: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let message = args
        .iter()
        .position(|a| a == "--message")
        .and_then(|i| args.get(i + 1))
        .cloned();

    let raiser: Arc<Mutex<Option<activation::Raiser>>> = Arc::new(Mutex::new(None));
    let wake_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let wake_cb = {
        let slot = wake_slot.clone();
        let raiser = raiser.clone();
        move |request: Option<&single_instance::ActivateRequest>| {
            if let (Some(token), Some(raiser)) = (
                request.and_then(|r| r.activation_token.as_deref()),
                raiser.lock().unwrap().as_ref(),
            ) {
                raiser.raise(token);
            }
            if let Some(ctx) = slot.lock().unwrap().as_ref() {
                if single_instance::restores_window(request) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                ctx.request_repaint();
            }
        }
    };

    // On software GL (llvmpipe) Mesa spawns one thread per host CPU core by default.
    // Limiting lp threads keeps memory and thread count low in headless/VM runs.
    if std::env::var_os("LP_NUM_THREADS").is_none() {
        std::env::set_var("LP_NUM_THREADS", "1");
    }

    let instance_guard = match single_instance::acquire_or_activate(message.as_deref(), wake_cb) {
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

    let result = eframe::run_native(
        "mprisence",
        options,
        Box::new(move |cc| {
            *wake_slot.lock().unwrap() = Some(cc.egui_ctx.clone());
            if let (Ok(display), Ok(window)) = (cc.display_handle(), cc.window_handle()) {
                // The slot is emptied in `DesktopApp::on_exit`, while the window still exists.
                *raiser.lock().unwrap() =
                    unsafe { activation::Raiser::new(display.as_raw(), window.as_raw()) };
            }
            let mut desktop = app::DesktopApp::new(&cc.egui_ctx, instance_guard, message);
            let raiser = raiser.clone();
            desktop.on_close(move || *raiser.lock().unwrap() = None);
            Ok(Box::new(desktop))
        }),
    );
    ipc::finish_spawns();
    result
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
