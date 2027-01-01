use std::alloc::System;

#[global_allocator]
static GLOBAL: System = System;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        match arg.as_str() {
            "-V" | "--version" if args.next().is_none() => {
                println!("mprisenced {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "-h" | "--help" if args.next().is_none() => {
                println!("mprisenced: background service for mprisence");
                println!("Usage: mprisenced [--help | --version]");
                return;
            }
            _ => {
                eprintln!("mprisenced does not accept command arguments; use `mprisence`.");
                std::process::exit(2);
            }
        }
    }

    mprisence::logfile::init_daemon();
    if let Err(err) = mprisence::daemon::run_service().await {
        // Write to service.log directly so stderr gets the message once for
        // every RUST_LOG setting.
        mprisence::logfile::record_service_error(&err.to_string());
        eprintln!("{err}");
        std::process::exit(1);
    }
}
