//! Daemon: tray + D-Bus control interface.

use std::process::Command as StdCommand;
use std::time::Duration;

use anyhow::{Context, Result};
use ksni::TrayMethods;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::helper;
use crate::ipc::{self, Command};
use crate::status::{self, FixStatus};
use crate::tray::GemTray;

pub async fn run_daemon() -> Result<()> {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Command>();

    let _conn = ipc::connect_as_daemon(cmd_tx.clone())
        .await
        .context("start Saphire daemon (already running?)")?;

    let mut status = status::probe();

    let tray = GemTray {
        status: status.clone(),
        cmd_tx: cmd_tx.clone(),
    };
    let tray_handle = tray.spawn().await.context("spawn tray icon")?;

    let mut ticker = tokio::time::interval(Duration::from_secs(3));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    eprintln!("saphire: tray running ({})", status.mode_summary());

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                status = status::probe();
                sync_tray(&tray_handle, &status).await;
            }
            maybe = cmd_rx.recv() => {
                let Some(cmd) = maybe else { break; };
                match cmd {
                    Command::GetStatus { reply } => {
                        status = status::probe();
                        let _ = reply.send(status.clone());
                        sync_tray(&tray_handle, &status).await;
                    }
                    Command::Start { reply } => {
                        let r = helper::start().map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::Stop { reply } => {
                        let r = helper::stop().map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::Toggle { reply } => {
                        let r = if status.active {
                            helper::stop()
                        } else {
                            helper::start()
                        }
                        .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::SetMode { width, height, fps, reply } => {
                        let r = helper::set_mode(width, height, fps).map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::Install { reply } => {
                        let r = helper::install().map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::Uninstall { reply } => {
                        let r = helper::uninstall().map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status).await;
                        }
                        let _ = reply.send(r);
                    }
                    Command::OpenPreferences { reply } => {
                        spawn_preferences();
                        let _ = reply.send(());
                    }
                    Command::Quit { reply } => {
                        let _ = reply.send(());
                        break;
                    }
                }
            }
        }
    }

    Ok(())
}

async fn sync_tray(handle: &ksni::Handle<GemTray>, status: &FixStatus) {
    handle
        .update(|tray| {
            tray.apply_status(status);
        })
        .await;
}

fn spawn_preferences() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = StdCommand::new(exe).arg("preferences").spawn();
    } else {
        let _ = StdCommand::new("saphire").arg("preferences").spawn();
    }
}

pub async fn ensure_daemon() -> Result<()> {
    if ipc::Client::connect().await.is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "saphire".into());
    StdCommand::new(exe)
        .arg("daemon")
        .spawn()
        .context("spawn saphire daemon")?;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if ipc::Client::connect().await.is_ok() {
            return Ok(());
        }
    }
    anyhow::bail!("timed out waiting for Saphire daemon")
}
