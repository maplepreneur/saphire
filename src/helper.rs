//! Invoke saphire-helper (direct for status; pkexec for privileged actions).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::status::{parse_helper_json, FixStatus};

const HELPER_SYSTEM: &str = "/usr/local/lib/saphire/saphire-helper";

pub fn helper_path() -> PathBuf {
    if Path::new(HELPER_SYSTEM).exists() {
        return PathBuf::from(HELPER_SYSTEM);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("saphire-helper");
            if cand.exists() {
                return cand;
            }
        }
    }
    PathBuf::from(HELPER_SYSTEM)
}

/// Status without elevation (helper itself does not require root for status).
pub fn run_status_local() -> Result<FixStatus> {
    let path = helper_path();
    if !path.exists() {
        bail!("saphire-helper not installed at {}", path.display());
    }
    let out = Command::new(&path)
        .arg("status")
        .output()
        .with_context(|| format!("run {}", path.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        bail!("helper status failed: {stderr}{stdout}");
    }
    parse_helper_json(&stdout)
}

fn run_pkexec(args: &[&str]) -> Result<FixStatus> {
    let path = helper_path();
    if !path.exists() {
        bail!(
            "saphire-helper not found at {}.\nRun: ./scripts/install.sh",
            path.display()
        );
    }
    let mut cmd = Command::new("pkexec");
    cmd.arg(&path);
    for a in args {
        cmd.arg(a);
    }
    let out = cmd
        .output()
        .context("pkexec failed to start (is polkit available?)")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let msg = format!("{stderr}{stdout}").trim().to_string();
        if msg.is_empty() {
            bail!(
                "Authentication cancelled or helper failed (exit {:?})",
                out.status.code()
            );
        }
        bail!("{msg}");
    }
    if let Ok(s) = parse_helper_json(&stdout) {
        return Ok(s);
    }
    Ok(crate::status::probe_local())
}

pub fn install() -> Result<FixStatus> {
    run_pkexec(&["install"])
}

pub fn uninstall() -> Result<FixStatus> {
    run_pkexec(&["uninstall"])
}

pub fn start() -> Result<FixStatus> {
    run_pkexec(&["start"])
}

pub fn stop() -> Result<FixStatus> {
    run_pkexec(&["stop"])
}

pub fn set_mode(
    width: u32,
    height: u32,
    fps: u32,
    zoom: i32,
    pan_x: i32,
    pan_y: i32,
) -> Result<FixStatus> {
    let w = width.to_string();
    let h = height.to_string();
    let f = fps.to_string();
    let z = zoom.to_string();
    let px = pan_x.to_string();
    let py = pan_y.to_string();
    run_pkexec(&["set-mode", &w, &h, &f, &z, &px, &py])
}
