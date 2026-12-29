use std::sync::{Arc, Mutex};

use eframe::egui;
use mprisence_desktop::{activation, app, ipc, single_instance, tray};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

const HELP: &str = "Usage: mprisence-desktop [--tray]

  --tray         Show only the tray icon
  -h, --help     Show this help
  -V, --version  Show the version";

#[derive(Debug, Default, PartialEq)]
struct Args {
    tray: bool,
    message: Option<String>,
    size: Option<(f32, f32)>,
}

#[derive(Debug, PartialEq)]
enum Command {
    Run(Args),
    Help,
    Version,
    Unknown(String),
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Command {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Command::Help,
            "-V" | "--version" => return Command::Version,
            "--tray" => parsed.tray = true,
            "--message" => parsed.message = args.next(),
            "--size" => parsed.size = args.next().as_deref().and_then(parse_size),
            _ => return Command::Unknown(arg),
        }
    }
    Command::Run(parsed)
}

fn parse_size(value: &str) -> Option<(f32, f32)> {
    let (w, h) = value.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

fn main() -> eframe::Result<()> {
    let raw = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned());
    let args = match parse_args(raw) {
        Command::Run(args) => args,
        Command::Help => {
            println!("{HELP}");
            return Ok(());
        }
        Command::Version => {
            println!("mprisence-desktop {}", mprisence::VERSION);
            return Ok(());
        }
        Command::Unknown(arg) => {
            eprintln!("mprisence-desktop: unknown argument '{arg}'. Try --help.");
            std::process::exit(2);
        }
    };
    env_logger::init();
    if args.tray {
        let done = tray::run_tray();
        ipc::finish_spawns();
        if let Err(err) = done {
            eprintln!("mprisence-desktop --tray: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let message = args.message;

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

    let (win_w, win_h) = args.size.unwrap_or((700.0, 640.0));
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
            desktop.use_desktop_pictures(&cc.egui_ctx);
            let raiser = raiser.clone();
            desktop.on_close(move || *raiser.lock().unwrap() = None);
            Ok(Box::new(desktop))
        }),
    );
    ipc::finish_spawns();
    result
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Command {
        parse_args(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn reads_every_argument() {
        assert_eq!(parse(&[]), Command::Run(Args::default()));
        for help in ["-h", "--help"] {
            assert_eq!(parse(&[help]), Command::Help);
        }
        for version in ["-V", "--version"] {
            assert_eq!(parse(&[version]), Command::Version);
        }
        assert_eq!(
            parse(&["--tray"]),
            Command::Run(Args {
                tray: true,
                ..Default::default()
            })
        );
        assert_eq!(
            parse(&["--message", "--help", "--size", "440x360"]),
            Command::Run(Args {
                message: Some("--help".into()),
                size: Some((440.0, 360.0)),
                ..Default::default()
            })
        );
        assert_eq!(parse(&["--size", "big"]), Command::Run(Args::default()));
        for unknown in ["--bogus", "-x", "file.mp3", ""] {
            assert_eq!(
                parse(&["--tray", unknown]),
                Command::Unknown(unknown.into())
            );
        }
    }
}
