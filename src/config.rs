//! User-facing Saphire config (~/.config/saphire/config.toml).

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Preferred resolution label in the UI (e.g. "1080p"). Not authoritative —
    /// live mode comes from /etc/saphire/relay.conf via the helper.
    pub last_resolution: String,
    pub last_fps: u32,

    /// When true, hide Saphire from the GNOME app grid / dash (`NoDisplay=true`).
    pub hide_dash_icon: bool,

    /// When true, hide the system tray (StatusNotifier) gem icon.
    pub hide_tray_icon: bool,

    /// Install Super+Shift+S style global hotkeys via GNOME gsettings.
    pub hotkeys_enabled: bool,

    /// Toggle camera on/off. GNOME form (`<Super><Shift>s`) or `Super+Shift+S`.
    pub hotkey_toggle: String,

    /// Open settings. Default Super+Shift+Ctrl+S.
    pub hotkey_settings: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // 1080p is the reliable default for Meet/Zoom; 4K is optional.
            last_resolution: "1080p".into(),
            last_fps: 30,
            hide_dash_icon: false,
            hide_tray_icon: false,
            hotkeys_enabled: true,
            hotkey_toggle: "<Super><Shift>s".into(),
            hotkey_settings: "<Super><Shift><Control>s".into(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("saphire")
            .join("config.toml")
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let cfg: Self = toml::from_str(&text).context("parse saphire config")?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).context("serialize config")?;
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }
}

/// Map UI resolution label ↔ width/height.
pub fn resolution_dims(label: &str) -> Option<(u32, u32)> {
    match label {
        "4K" | "2160p" | "3840x2160" => Some((3840, 2160)),
        "1440p" | "2560x1440" => Some((2560, 1440)),
        "1080p" | "1920x1080" => Some((1920, 1080)),
        "720p" | "1280x720" => Some((1280, 720)),
        _ => None,
    }
}

pub fn resolution_label(width: u32, height: u32) -> String {
    match (width, height) {
        (3840, 2160) => "4K".into(),
        (2560, 1440) => "1440p".into(),
        (1920, 1080) => "1080p".into(),
        (1280, 720) => "720p".into(),
        (w, h) => format!("{w}x{h}"),
    }
}

pub const RESOLUTIONS: &[&str] = &["4K", "1440p", "1080p", "720p"];
pub const FPS_OPTIONS: &[u32] = &[30, 15, 10];
