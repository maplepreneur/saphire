//! Daemon: tray + D-Bus control interface.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::time::Duration;

use anyhow::{Context, Result};
use ksni::TrayMethods;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::config::Config;
use crate::helper;
use crate::ipc::{self, Command};
use crate::status::{self, FixStatus};
use crate::tray::GemTray;

/// True when this process is in a *system* unit cgroup (e.g. keyd.service).
///
/// Super+Shift+S is bound in keyd; if that hotkey is the first thing to start
/// the daemon, the process inherits `system.slice/keyd.service`. pkexec then
/// cannot reach the graphical polkit agent and start/stop fail with:
/// "Error creating textual authentication agent... /dev/tty".
fn in_foreign_system_cgroup() -> bool {
    let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup") else {
        return false;
    };
    // system.slice unit that is not a user session / app launched from the session
    cgroup.contains("system.slice/") && !cgroup.contains("user@") && !cgroup.contains("session-")
}

/// Re-exec the daemon under `systemd-run --user` so polkit/pkexec work.
///
/// Returns `Ok(true)` if a replacement process was started and this process
/// should exit immediately. `Ok(false)` means we are already in a good scope.
fn reexec_into_user_scope_if_needed() -> Result<bool> {
    if !in_foreign_system_cgroup() {
        return Ok(false);
    }
    if std::env::var_os("SAPHIRE_USER_SCOPE").is_some() {
        // Avoid infinite re-exec if systemd-run is unavailable / misconfigured.
        eprintln!("saphire: still under system cgroup after re-exec; continuing anyway");
        return Ok(false);
    }

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("saphire"));
    eprintln!("saphire: re-exec into user session scope (was under system service cgroup)");

    let mut cmd = StdCommand::new("systemd-run");
    cmd.args([
        "--user",
        "--scope",
        "--collect",
        "--quiet",
        // Do not wait for the long-lived daemon; only enqueue the scope.
        "--no-block",
        "--setenv=SAPHIRE_USER_SCOPE=1",
    ]);
    // Preserve session bus / display for the new scope when present.
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
    ] {
        if let Ok(val) = std::env::var(key) {
            cmd.arg(format!("--setenv={key}={val}"));
        }
    }
    cmd.arg(&exe).arg("daemon");

    match cmd.status() {
        Ok(status) if status.success() => Ok(true),
        Ok(status) => {
            anyhow::bail!(
                "systemd-run --user failed (exit {:?}); start Saphire from the session instead",
                status.code()
            );
        }
        Err(e) => {
            // No systemd-run — fall back to continuing (start/stop may still fail).
            eprintln!("saphire: systemd-run unavailable ({e}); daemon may lack polkit GUI auth");
            Ok(false)
        }
    }
}

pub async fn run_daemon() -> Result<()> {
    // NOTE: Do not set SIGCHLD to SIG_IGN — that breaks `std::process::Command`
    // waits (helper status/start/stop all report failure, tray stuck "off").

    if reexec_into_user_scope_if_needed()? {
        // Replacement daemon is running under a user scope.
        return Ok(());
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Command>();

    let _conn = ipc::connect_as_daemon(cmd_tx.clone())
        .await
        .context("start Saphire daemon (already running?)")?;

    let mut status = status::probe();

    // Install GNOME hotkeys + dash visibility from ~/.config/saphire/config.toml
    let mut hide_tray = false;
    match Config::load() {
        Ok(cfg) => {
            hide_tray = cfg.hide_tray_icon;
            if let Err(e) = crate::session::apply(&cfg) {
                eprintln!("saphire: session settings: {e:#}");
            }
        }
        Err(e) => eprintln!("saphire: config load: {e:#}"),
    }

    let tray = GemTray {
        status: status.clone(),
        cmd_tx: cmd_tx.clone(),
        hidden: hide_tray,
    };
    // At login, AppIndicator / StatusNotifierWatcher can lag autostart by a second.
    let tray_handle = {
        let mut last_err: Option<String> = None;
        let mut handle = None;
        for attempt in 1..=15 {
            match tray.clone().spawn().await {
                Ok(h) => {
                    handle = Some(h);
                    break;
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                    if attempt < 15 {
                        eprintln!("saphire: tray not ready (attempt {attempt}/15), retrying…");
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                }
            }
        }
        handle.with_context(|| {
            format!(
                "spawn tray icon: {}",
                last_err.unwrap_or_else(|| "unknown error".into())
            )
        })?
    };

    let mut ticker = tokio::time::interval(Duration::from_secs(3));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    eprintln!(
        "saphire: daemon running ({}){}",
        status.mode_summary(),
        if hide_tray { " [tray hidden]" } else { "" }
    );

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                status = status::probe();
                hide_tray = Config::load().map(|c| c.hide_tray_icon).unwrap_or(false);
                sync_tray(&tray_handle, &status, hide_tray).await;
            }
            maybe = cmd_rx.recv() => {
                let Some(cmd) = maybe else { break; };
                // Pick up hide_tray_icon changes immediately after settings save
                hide_tray = Config::load().map(|c| c.hide_tray_icon).unwrap_or(hide_tray);
                match cmd {
                    Command::GetStatus { reply } => {
                        status = status::probe();
                        let _ = reply.send(status.clone());
                        sync_tray(&tray_handle, &status, hide_tray).await;
                    }
                    Command::Start { reply } => {
                        // pkexec + systemctl block; keep the async loop free for tray/status
                        let r = tokio::task::spawn_blocking(helper::start)
                            .await
                            .unwrap_or_else(|e| Err(anyhow::anyhow!("start task: {e}")))
                            .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: start failed: {e}");
                        }
                        let _ = reply.send(r);
                    }
                    Command::Stop { reply } => {
                        let r = tokio::task::spawn_blocking(helper::stop)
                            .await
                            .unwrap_or_else(|e| Err(anyhow::anyhow!("stop task: {e}")))
                            .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: stop failed: {e}");
                        }
                        let _ = reply.send(r);
                    }
                    Command::Toggle { reply } => {
                        let want_start = !status.active;
                        let r = tokio::task::spawn_blocking(move || {
                            if want_start {
                                helper::start()
                            } else {
                                helper::stop()
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(anyhow::anyhow!("toggle task: {e}")))
                        .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: toggle failed: {e}");
                        }
                        let _ = reply.send(r);
                    }
                    Command::SetMode {
                        width,
                        height,
                        fps,
                        zoom,
                        pan_x,
                        pan_y,
                        reply,
                    } => {
                        let r = tokio::task::spawn_blocking(move || {
                            helper::set_mode(width, height, fps, zoom, pan_x, pan_y)
                        })
                            .await
                            .unwrap_or_else(|e| Err(anyhow::anyhow!("set-mode task: {e}")))
                            .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: set-mode failed: {e}");
                        }
                        let _ = reply.send(r);
                    }
                    Command::Install { reply } => {
                        let r = tokio::task::spawn_blocking(helper::install)
                            .await
                            .unwrap_or_else(|e| Err(anyhow::anyhow!("install task: {e}")))
                            .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: install failed: {e}");
                        }
                        let _ = reply.send(r);
                    }
                    Command::Uninstall { reply } => {
                        let r = tokio::task::spawn_blocking(helper::uninstall)
                            .await
                            .unwrap_or_else(|e| Err(anyhow::anyhow!("uninstall task: {e}")))
                            .map_err(|e| e.to_string());
                        if let Ok(ref s) = r {
                            status = s.clone();
                            sync_tray(&tray_handle, &status, hide_tray).await;
                        } else if let Err(ref e) = r {
                            eprintln!("saphire: uninstall failed: {e}");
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

async fn sync_tray(handle: &ksni::Handle<GemTray>, status: &FixStatus, hide_tray: bool) {
    handle
        .update(|tray| {
            tray.apply_status(status);
            tray.set_hidden(hide_tray);
        })
        .await;
}

fn spawn_preferences() {
    let exe = std::env::current_exe().unwrap_or_else(|_| "saphire".into());
    let mut cmd = StdCommand::new(&exe);
    cmd.arg("preferences");
    // Double-fork + setsid so the preferences process is reparented to init
    // and does not become a zombie under the daemon (and does not require
    // SIG_IGN on SIGCHLD, which breaks helper Command waits).
    unsafe {
        cmd.pre_exec(|| {
            // SAFETY: only async-signal-safe calls (fork, setsid, _exit).
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // Continue into exec as the detached grandchild.
                    Ok(())
                }
                _ => {
                    // Intermediate child: exit so Command::spawn can wait cleanly.
                    libc::_exit(0);
                }
            }
        });
    }
    match cmd.spawn() {
        Ok(mut child) => {
            // Intermediate exits immediately after forking the real prefs window.
            match child.wait() {
                Ok(status) if status.success() => {
                    eprintln!("saphire: opened preferences");
                }
                Ok(status) => {
                    eprintln!("saphire: preferences launcher exited with {status}");
                }
                Err(e) => {
                    eprintln!("saphire: failed to reap preferences launcher: {e}");
                }
            }
        }
        Err(e) => {
            eprintln!(
                "saphire: failed to open preferences via {}: {e}",
                exe.display()
            );
        }
    }
}

pub async fn ensure_daemon() -> Result<()> {
    if ipc::Client::connect().await.is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("saphire"));

    // Prefer a user session scope so the daemon is never left under keyd.service
    // (or another system unit) when first launched from a hotkey.
    let via_systemd = StdCommand::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--no-block",
            "--setenv=SAPHIRE_USER_SCOPE=1",
        ])
        .arg(&exe)
        .arg("daemon")
        .status();

    match via_systemd {
        Ok(status) if status.success() => {}
        Ok(status) => {
            eprintln!(
                "saphire: systemd-run --user exited {:?}; falling back to plain spawn",
                status.code()
            );
            StdCommand::new(&exe)
                .arg("daemon")
                .spawn()
                .context("spawn saphire daemon")?;
        }
        Err(e) => {
            eprintln!("saphire: systemd-run unavailable ({e}); plain spawn");
            StdCommand::new(&exe)
                .arg("daemon")
                .spawn()
                .context("spawn saphire daemon")?;
        }
    }

    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if ipc::Client::connect().await.is_ok() {
            return Ok(());
        }
    }
    anyhow::bail!("timed out waiting for Saphire daemon")
}
