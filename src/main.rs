use clap::Parser;
use mprisence::{config, error, service, web_bridge};

mod cli;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> Result<(), error::Error> {
    let raw_args: Vec<String> = std::env::args().collect();
    let cli_args = raw_args.get(1..).unwrap_or(&[]);

    if web_bridge::looks_like_native_host_invocation(cli_args)
        || web_bridge::is_explicit_host_command(cli_args)
    {
        web_bridge::init_host_logging();
        web_bridge::run_host().await;
        return Ok(());
    }

    env_logger::init();

    let cli = Cli::parse();

    match cli.command {
        Some(cmd) => {
            let result = if cmd.requires_config() {
                config::initialize().map_err(error::Error::from)
            } else {
                Ok(())
            };
            let result = match result {
                Ok(()) => cmd.execute().await,
                Err(err) => Err(err),
            };
            if let Err(err) = result {
                match err {
                    error::Error::Settings(msg) | error::Error::Autostart(msg) => {
                        eprintln!("{msg}");
                    }
                    other => eprintln!("{other}"),
                }
                std::process::exit(1);
            }
        }
        None => {
            if let Err(msg) = service::exec_daemon() {
                eprintln!("{msg}");
                std::process::exit(1);
            }
        }
    }

    Ok(())
}
