//! Saphire — manage the Opal C1 virtual camera relay.

mod app;
mod config;
mod helper;
mod icons;
mod ipc;
mod notify;
mod session;
mod status;
mod tray;
mod window;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::config::{resolution_dims, Config, FPS_OPTIONS, RESOLUTIONS};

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
    Start {
        /// Show a GNOME notification (used by the global hotkey)
        #[arg(long, default_value_t = false)]
        notify: bool,
    },
    /// Stop the camera relay
    Stop {
        #[arg(long, default_value_t = false)]
        notify: bool,
    },
    /// Toggle relay on/off
    Toggle {
        /// Show start/stop notifications (used by Super+Shift+S)
        #[arg(long, default_value_t = false)]
        notify: bool,
    },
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
    /// Apply dash-icon + hotkey settings from config (also done on daemon start)
    ApplySession,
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
        Commands::Start { notify } => {
            if notify {
                notify::starting();
            }
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            match client.start().await {
                Ok(s) => {
                    if notify {
                        notify::started_ok();
                    }
                    print_status(&s);
                    Ok(())
                }
                Err(e) => {
                    if notify {
                        notify::failed(&e.to_string());
                    }
                    Err(e)
                }
            }
        }
        Commands::Stop { notify } => {
            if notify {
                notify::stopping();
            }
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            match client.stop().await {
                Ok(s) => {
                    if notify {
                        notify::stopped_ok();
                    }
                    print_status(&s);
                    Ok(())
                }
                Err(e) => {
                    if notify {
                        notify::failed(&e.to_string());
                    }
                    Err(e)
                }
            }
        }
        Commands::Toggle { notify } => {
            app::ensure_daemon().await?;
            let client = ipc::Client::connect().await?;
            let before = client.get_status().await?;
            if notify {
                if before.active {
                    notify::stopping();
                } else {
                    notify::starting();
                }
            }
            match client.toggle().await {
                Ok(s) => {
                    if notify {
                        if s.active {
                            notify::started_ok();
                        } else {
                            notify::stopped_ok();
                        }
                    }
                    print_status(&s);
                    Ok(())
                }
                Err(e) => {
                    if notify {
                        notify::failed(&e.to_string());
                    }
                    Err(e)
                }
            }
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
        Commands::ApplySession => {
            let cfg = Config::load().unwrap_or_default();
            session::apply(&cfg)?;
            println!("session settings applied");
            println!(
                "  hide_dash_icon={}  hide_tray_icon={}  hotkeys_enabled={}",
                cfg.hide_dash_icon, cfg.hide_tray_icon, cfg.hotkeys_enabled
            );
            println!(
                "  toggle={}  settings={}",
                session::from_gnome_accelerator(&cfg.hotkey_toggle),
                session::from_gnome_accelerator(&cfg.hotkey_settings)
            );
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
