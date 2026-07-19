//! Saphire — manage the Opal C1 virtual camera relay.

mod app;
mod config;
mod helper;
mod icons;
mod ipc;
mod status;
mod tray;
mod window;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::config::{resolution_dims, FPS_OPTIONS, RESOLUTIONS};

#[derive(Parser, Debug)]
#[command(
    name = "saphire",
    about = "Saphire: manage the Opal C1 virtual camera",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the tray daemon only (used by autostart)
    Daemon,
    /// Open the control window (starts daemon if needed)
    Preferences,
    /// Start the camera relay
    Start,
    /// Stop the camera relay
    Stop,
    /// Toggle relay on/off
    Toggle,
    /// Set resolution and frame rate
    Set {
        /// Resolution: 4K, 1440p, 1080p, 720p
        #[arg(long = "res", default_value = "1080p")]
        res: String,
        /// Frame rate: 30, 15, or 10
        #[arg(long, default_value_t = 30)]
        fps: u32,
    },
    /// Install the Opal C1 virtual camera fix
    InstallFix,
    /// Uninstall the Opal C1 virtual camera fix
    UninstallFix,
    /// Print status
    Status,
    /// Ask the running daemon to quit
    Quit,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        None | Some(Commands::Preferences) => window::run(),
        Some(cmd) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(async_main(cmd))
        }
    }
}

async fn async_main(cmd: Commands) -> Result<()> {
    match cmd {
        Commands::Daemon => app::run_daemon().await,
        Commands::Start => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.start().await?;
            print_status(&s);
            Ok(())
        }
        Commands::Stop => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.stop().await?;
            print_status(&s);
            Ok(())
        }
        Commands::Toggle => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.toggle().await?;
            print_status(&s);
            Ok(())
        }
        Commands::Set { res, fps } => {
            if !FPS_OPTIONS.contains(&fps) {
                anyhow::bail!("fps must be one of {:?}", FPS_OPTIONS);
            }
            let (w, h) = resolution_dims(&res).ok_or_else(|| {
                anyhow::anyhow!("unknown resolution {res:?}; use one of {:?}", RESOLUTIONS)
            })?;
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.set_mode(w, h, fps).await?;
            print_status(&s);
            Ok(())
        }
        Commands::InstallFix => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.install().await?;
            print_status(&s);
            Ok(())
        }
        Commands::UninstallFix => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let s = client.uninstall().await?;
            print_status(&s);
            Ok(())
        }
        Commands::Status => {
            // Prefer live probe; daemon optional
            match ipc::Client::connect().await {
                Ok(client) => {
                    let s = client.get_status().await?;
                    print_status(&s);
                }
                Err(_) => {
                    let s = status::probe();
                    print_status(&s);
                }
            }
            Ok(())
        }
        Commands::Quit => {
            let client = ipc::Client::connect().await?;
            client.quit().await?;
            println!("quit");
            Ok(())
        }
        Commands::Preferences => unreachable!(),
    }
}

fn print_status(s: &status::FixStatus) {
    for line in s.detail_lines() {
        println!("{line}");
    }
}
