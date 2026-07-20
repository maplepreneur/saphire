//! Probe Opal C1 fix / relay state (no root required for status).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::resolution_label;
use crate::helper;

pub const SERVICE: &str = "opal-c1-relay.service";
pub const RELAY_SCRIPT: &str = "/usr/local/bin/opal-c1-relay.sh";
pub const RELAY_CONF: &str = "/etc/saphire/relay.conf";
pub const VIRTUAL_DEV: &str = "/dev/video10";
pub const OPAL_USB: &str = "03e7:f63d";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixStatus {
    pub installed: bool,
    pub active: bool,
    pub camera_present: bool,
    pub virtual_present: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub virtual_device: String,
    /// Digital zoom percent (100 = full frame, 200 = 2×).
    #[serde(default = "default_zoom")]
    pub zoom: i32,
    /// Horizontal pan −100…100 (left → right).
    #[serde(default)]
    pub pan_x: i32,
    /// Vertical pan −100…100 (up → down).
    #[serde(default)]
    pub pan_y: i32,
}

fn default_zoom() -> i32 {
    100
}

impl Default for FixStatus {
    fn default() -> Self {
        Self {
            installed: false,
            active: false,
            camera_present: false,
            virtual_present: false,
            width: 1920,
            height: 1080,
            fps: 30,
            virtual_device: VIRTUAL_DEV.into(),
            zoom: 100,
            pan_x: 0,
            pan_y: 0,
        }
    }
}

impl FixStatus {
    pub fn mode_summary(&self) -> String {
        if !self.installed {
            return "Not installed".into();
        }
        let res = resolution_label(self.width, self.height);
        let state = if self.active { "on" } else { "off" };
        if self.zoom != 100 || self.pan_x != 0 || self.pan_y != 0 {
            format!(
                "4K→{res} · {} fps · zoom {}% · {state}",
                self.fps, self.zoom
            )
        } else {
            format!("4K→{res} · {} fps · {state}", self.fps)
        }
    }

    pub fn detail_lines(&self) -> Vec<String> {
        vec![
            format!(
                "Fix: {}",
                if self.installed {
                    "installed"
                } else {
                    "not installed"
                }
            ),
            format!("Relay: {}", if self.active { "running" } else { "stopped" }),
            format!(
                "Opal C1 USB: {}",
                if self.camera_present {
                    "connected"
                } else {
                    "not found"
                }
            ),
            format!(
                "Saphire cam: {} ({})",
                self.virtual_device,
                if self.virtual_present {
                    "present"
                } else {
                    "missing"
                }
            ),
            format!(
                "Output: {} @ {} fps (apps see this)",
                resolution_label(self.width, self.height),
                self.fps
            ),
            format!(
                "Sensor: 4K → zoom {}% · pan {},{}",
                self.zoom, self.pan_x, self.pan_y
            ),
        ]
    }
}

/// Prefer helper `status` (works without root); fall back to local probes.
pub fn probe() -> FixStatus {
    match helper::run_status_local() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("saphire: helper status failed ({e:#}); using local probe");
            probe_local()
        }
    }
}

pub fn probe_local() -> FixStatus {
    let mut s = FixStatus::default();
    s.installed = Path::new(RELAY_SCRIPT).exists()
        && Path::new("/etc/systemd/system/opal-c1-relay.service").exists();
    s.active = systemctl_active(SERVICE);
    s.camera_present = lsusb_has(OPAL_USB);
    s.virtual_present = Path::new(VIRTUAL_DEV).exists();
    s.virtual_device = VIRTUAL_DEV.into();
    if let Some(conf) = read_relay_conf() {
        s.width = conf.width;
        s.height = conf.height;
        s.fps = conf.fps;
        s.zoom = conf.zoom;
        s.pan_x = conf.pan_x;
        s.pan_y = conf.pan_y;
    }
    s
}

struct RelayConf {
    width: u32,
    height: u32,
    fps: u32,
    zoom: i32,
    pan_x: i32,
    pan_y: i32,
}

fn systemctl_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false)
}

fn lsusb_has(id: &str) -> bool {
    // Silence device listing on stdout (only exit status matters).
    Command::new("lsusb")
        .arg("-d")
        .arg(id)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false)
}

fn read_relay_conf() -> Option<RelayConf> {
    let text = std::fs::read_to_string(RELAY_CONF).ok()?;
    let mut conf = RelayConf {
        width: 1920,
        height: 1080,
        fps: 30,
        zoom: 100,
        pan_x: 0,
        pan_y: 0,
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("RELAY_WIDTH=") {
            conf.width = rest.trim().parse().unwrap_or(conf.width);
        } else if let Some(rest) = line.strip_prefix("RELAY_HEIGHT=") {
            conf.height = rest.trim().parse().unwrap_or(conf.height);
        } else if let Some(rest) = line.strip_prefix("RELAY_FPS=") {
            conf.fps = rest.trim().parse().unwrap_or(conf.fps);
        } else if let Some(rest) = line.strip_prefix("RELAY_ZOOM=") {
            conf.zoom = rest.trim().parse().unwrap_or(conf.zoom);
        } else if let Some(rest) = line.strip_prefix("RELAY_PAN_X=") {
            conf.pan_x = rest.trim().parse().unwrap_or(conf.pan_x);
        } else if let Some(rest) = line.strip_prefix("RELAY_PAN_Y=") {
            conf.pan_y = rest.trim().parse().unwrap_or(conf.pan_y);
        }
    }
    Some(conf)
}

/// Parse JSON status from helper stdout.
pub fn parse_helper_json(stdout: &str) -> Result<FixStatus> {
    // Last JSON-looking line (helper may print messages before status)
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .context("no JSON status in helper output")?;
    let s: FixStatus = serde_json::from_str(line).context("parse helper status JSON")?;
    Ok(s)
}
