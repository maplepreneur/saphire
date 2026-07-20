//! Session integration: dash visibility + GNOME global hotkeys.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::config::Config;

const TOGGLE_KB_ID: &str = "saphire-toggle";
const SETTINGS_KB_ID: &str = "saphire-settings";

fn applications_desktop_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from(".").join(".local").join("share"))
        .join("applications")
        .join("saphire.desktop")
}

fn saphire_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local/bin/saphire")
    })
}

/// Apply dash visibility + hotkeys from config (best-effort; GNOME-oriented).
pub fn apply(cfg: &Config) -> Result<()> {
    apply_dash_visibility(cfg.hide_dash_icon)?;
    if cfg.hotkeys_enabled {
        apply_gnome_hotkeys(cfg)?;
    } else {
        remove_gnome_hotkeys()?;
    }
    Ok(())
}

/// Hide or show Saphire in the app grid / dash via `NoDisplay` on the .desktop file.
pub fn apply_dash_visibility(hide: bool) -> Result<()> {
    let path = applications_desktop_path();
    if !path.exists() {
        // Create a minimal launcher so NoDisplay can be set after install.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let exe = saphire_exe();
        let content = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Saphire\n\
             Comment=Manage the Opal C1 virtual camera relay\n\
             Exec={}\n\
             Icon=saphire\n\
             Terminal=false\n\
             Categories=Utility;System;AudioVideo;\n\
             StartupNotify=true\n\
             StartupWMClass=saphire\n\
             X-GNOME-UsesNotifications=true\n\
             NoDisplay={}\n",
            exe.display(),
            if hide { "true" } else { "false" }
        );
        fs::write(&path, content).with_context(|| format!("write {}", path.display()))?;
    } else {
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        let mut found = false;
        for line in &mut lines {
            if line.starts_with("NoDisplay=") {
                *line = format!("NoDisplay={}", if hide { "true" } else { "false" });
                found = true;
            }
        }
        if !found {
            lines.push(format!("NoDisplay={}", if hide { "true" } else { "false" }));
        }
        // Ensure notifications are allowed for hotkey feedback
        if !lines
            .iter()
            .any(|l| l.starts_with("X-GNOME-UsesNotifications="))
        {
            lines.push("X-GNOME-UsesNotifications=true".into());
        } else {
            for line in &mut lines {
                if line.starts_with("X-GNOME-UsesNotifications=") {
                    *line = "X-GNOME-UsesNotifications=true".into();
                }
            }
        }
        let out = lines.join("\n") + "\n";
        fs::write(&path, out).with_context(|| format!("write {}", path.display()))?;
    }

    if let Some(app_dir) = path.parent() {
        let _ = Command::new("update-desktop-database")
            .arg(app_dir)
            .status();
    }
    Ok(())
}

fn gsettings_get(schema: &str, key: &str) -> Result<String> {
    let out = Command::new("gsettings")
        .args(["get", schema, key])
        .output()
        .context("gsettings get (is GNOME/gsettings available?)")?;
    if !out.status.success() {
        bail!(
            "gsettings get failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn gsettings_set(schema: &str, key: &str, value: &str) -> Result<()> {
    let status = Command::new("gsettings")
        .args(["set", schema, key, value])
        .status()
        .context("gsettings set")?;
    if !status.success() {
        bail!("gsettings set {schema} {key} failed");
    }
    Ok(())
}

fn gsettings_set_reloc(schema: &str, path: &str, key: &str, value: &str) -> Result<()> {
    // gsettings set SCHEMA:PATH key value
    let schema_path = format!("{schema}:{path}");
    let status = Command::new("gsettings")
        .args(["set", &schema_path, key, value])
        .status()
        .context("gsettings set relocatable")?;
    if !status.success() {
        bail!("gsettings set {schema_path} {key} failed");
    }
    Ok(())
}

fn kb_path(id: &str) -> String {
    format!("/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/{id}/")
}

/// Parse a list like: `['/path/a/', '/path/b/']` or `@as []`
fn parse_gsettings_string_list(raw: &str) -> Vec<String> {
    let s = raw.trim();
    if s == "@as []" || s == "[]" {
        return Vec::new();
    }
    s.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .filter_map(|part| {
            let p = part.trim().trim_matches('\'').trim_matches('"');
            if p.is_empty() {
                None
            } else {
                Some(p.to_string())
            }
        })
        .collect()
}

fn format_gsettings_string_list(items: &[String]) -> String {
    if items.is_empty() {
        return "@as []".into();
    }
    let inner = items
        .iter()
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

/// Convert user-facing `Super+Shift+S` (or GNOME form) → `<Super><Shift>s`.
pub fn to_gnome_accelerator(input: &str) -> Result<String> {
    let t = input.trim();
    if t.is_empty() {
        bail!("hotkey is empty");
    }
    // Already GNOME-style
    if t.contains('<') {
        return Ok(t.to_string());
    }
    let mut mods: Vec<&str> = Vec::new();
    let mut key: Option<String> = None;
    for part in t.split(['+', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "super" | "meta" | "win" | "mod4" => mods.push("Super"),
            "shift" => mods.push("Shift"),
            "ctrl" | "control" | "primary" => mods.push("Control"),
            "alt" | "mod1" => mods.push("Alt"),
            other => {
                // Single character or named key
                if other.len() == 1 {
                    key = Some(other.to_string());
                } else {
                    // e.g. F5, Escape
                    let mut c: Vec<char> = other.chars().collect();
                    if let Some(first) = c.first_mut() {
                        *first = first.to_ascii_uppercase();
                    }
                    key = Some(c.into_iter().collect());
                }
            }
        }
    }
    let key = key.ok_or_else(|| anyhow::anyhow!("no key in hotkey {input:?}"))?;
    let mut out = String::new();
    for m in mods {
        out.push_str(&format!("<{m}>"));
    }
    out.push_str(&key);
    Ok(out)
}

/// Pretty-print GNOME accel for the UI (`<Super><Shift>s` → `Super+Shift+S`).
pub fn from_gnome_accelerator(accel: &str) -> String {
    let mut s = accel.to_string();
    for (a, b) in [
        ("<Super>", "Super+"),
        ("<Shift>", "Shift+"),
        ("<Control>", "Ctrl+"),
        ("<Primary>", "Ctrl+"),
        ("<Alt>", "Alt+"),
    ] {
        s = s.replace(a, b);
    }
    if let Some(last) = s.chars().last() {
        if last.is_ascii_alphabetic() {
            s.pop();
            s.push(last.to_ascii_uppercase());
        }
    }
    s.trim_end_matches('+').to_string()
}

fn apply_gnome_hotkeys(cfg: &Config) -> Result<()> {
    // Skip quietly if not on GNOME
    if Command::new("gsettings")
        .args([
            "get",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
        ])
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true)
    {
        eprintln!("saphire: gsettings/GNOME media-keys unavailable; hotkeys not installed");
        return Ok(());
    }

    let exe = saphire_exe();
    let toggle_cmd = format!("{} toggle --notify", exe.display());
    let settings_cmd = format!("{} preferences", exe.display());

    let toggle_bind = to_gnome_accelerator(&cfg.hotkey_toggle)?;
    let settings_bind = to_gnome_accelerator(&cfg.hotkey_settings)?;

    let schema_custom = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
    let toggle_path = kb_path(TOGGLE_KB_ID);
    let settings_path = kb_path(SETTINGS_KB_ID);

    gsettings_set_reloc(
        schema_custom,
        &toggle_path,
        "name",
        "'Saphire: toggle camera'",
    )?;
    gsettings_set_reloc(
        schema_custom,
        &toggle_path,
        "command",
        &format!("'{toggle_cmd}'"),
    )?;
    gsettings_set_reloc(
        schema_custom,
        &toggle_path,
        "binding",
        &format!("'{toggle_bind}'"),
    )?;

    gsettings_set_reloc(
        schema_custom,
        &settings_path,
        "name",
        "'Saphire: open settings'",
    )?;
    gsettings_set_reloc(
        schema_custom,
        &settings_path,
        "command",
        &format!("'{settings_cmd}'"),
    )?;
    gsettings_set_reloc(
        schema_custom,
        &settings_path,
        "binding",
        &format!("'{settings_bind}'"),
    )?;

    // Merge into custom-keybindings array
    let raw = gsettings_get(
        "org.gnome.settings-daemon.plugins.media-keys",
        "custom-keybindings",
    )?;
    let mut list = parse_gsettings_string_list(&raw);
    for p in [&toggle_path, &settings_path] {
        if !list.iter().any(|x| x == p) {
            list.push(p.clone());
        }
    }
    gsettings_set(
        "org.gnome.settings-daemon.plugins.media-keys",
        "custom-keybindings",
        &format_gsettings_string_list(&list),
    )?;

    eprintln!(
        "saphire: hotkeys set — toggle {} · settings {}",
        from_gnome_accelerator(&toggle_bind),
        from_gnome_accelerator(&settings_bind)
    );
    Ok(())
}

fn remove_gnome_hotkeys() -> Result<()> {
    if Command::new("gsettings")
        .args([
            "get",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
        ])
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true)
    {
        return Ok(());
    }

    let raw = gsettings_get(
        "org.gnome.settings-daemon.plugins.media-keys",
        "custom-keybindings",
    )?;
    let toggle_path = kb_path(TOGGLE_KB_ID);
    let settings_path = kb_path(SETTINGS_KB_ID);
    let list: Vec<String> = parse_gsettings_string_list(&raw)
        .into_iter()
        .filter(|p| p != &toggle_path && p != &settings_path)
        .collect();
    gsettings_set(
        "org.gnome.settings-daemon.plugins.media-keys",
        "custom-keybindings",
        &format_gsettings_string_list(&list),
    )?;

    // Clear bindings so they don't linger if re-added later with disabled state
    let schema_custom = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
    let _ = gsettings_set_reloc(schema_custom, &toggle_path, "binding", "''");
    let _ = gsettings_set_reloc(schema_custom, &settings_path, "binding", "''");
    Ok(())
}
