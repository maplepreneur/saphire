# Saphire

**Fix your Opal C1 camera on Linux** — tray app with a sapphire gem icon, built to stop the flaky disconnects for good.

I kept having issues on Linux with my Opal C1 camera: it wouldn’t boot up, or if I selected it and then shared my screen it would disconnect with no recovery. That’s why Saphire exists — to help fix these issues on your computer.

Built on **Zorin OS** and tested on **Arch Linux** as well. This might be the solution you need for your camera problems.

> **Note:** The virtual-camera relay uses some processing power (especially at 4K). Saphire includes an **on/off toggle** so you can stop the relay when you don’t need the camera and preserve energy.

| State | Icon | Meaning |
|-------|------|---------|
| **On** | Bright sapphire | Relay streaming to `Saphire` |
| **Off** | Dim gem | Relay stopped — saves CPU and power |

## The problem

The Opal C1 is unreliable on Linux if apps open and close it directly. Common symptoms:

- Camera fails to start after a previous app used it  
- Selecting the camera, then sharing your screen, kills the stream with no recovery  
- USB autosuspend / reconnect flakiness until you unplug and replug  

## The solution

Saphire installs a **virtual camera** relay:

1. A persistent GStreamer pipeline keeps the physical Opal C1 open  
2. Apps use **Saphire** (`/dev/video10`) instead of the raw device  
3. You can **turn the relay on/off**, change resolution, and change frame rate from a tray app  

That way the physical camera isn’t bounced every time Meet or Zoom touches it — and you can shut the relay off when you’re done to save power.

| Device | Name | Who writes it | Who reads it |
|--------|------|---------------|--------------|
| `/dev/video10` | **Saphire** | Opal relay (this app) | Meet, Zoom, Saphire preview |

## Features

- **On / off toggle** — preserve energy when the camera isn’t needed  
- Start / stop the continuous GStreamer relay from the tray or UI  
- Change resolution: **4K · 1440p · 1080p · 720p**  
- Change frame rate: **30 · 15 · 10** fps (lower = less heat / CPU)  
- Install / uninstall the Opal C1 fix (v4l2loopback + udev + systemd)  
- Background tray + autostart + app grid / dash launcher  
- **Hide from dash** — optional; remove Saphire from the app launcher  
- **Hide tray icon** — optional; run headless with hotkeys only  
- **Global hotkeys** (GNOME, customizable):  
  - `Super+Shift+S` — toggle camera (notification: wait for the LED)  
  - `Super+Shift+Ctrl+S` — open settings  

## Requirements

- Linux (GNOME recommended; AppIndicator / KStatusNotifierItem for the tray)  
- GTK 4 + libadwaita  
- `pkexec` / polkit (for install, start/stop, mode changes)  
- Rust toolchain (to build)  
- Opal C1 USB camera (`03e7:f63d`) for install  
- Packages used by the fix: `v4l2loopback`, GStreamer, `v4l-utils` (install script / helper pull these on Debian/Ubuntu-style systems)

## Install

```bash
git clone git@github.com:maplepreneur/saphire.git
cd saphire
./scripts/install.sh
```

This builds a release binary into `~/.local/bin`, installs icons and desktop files, enables autostart, and installs the privileged helper + polkit policy (one `sudo` prompt).

```bash
saphire              # control window
saphire daemon       # tray only
saphire status
saphire set --res 1080p --fps 30
saphire set --res 1080p --fps 30 --zoom 160 --pan-x 0 --pan-y -10
saphire start | stop
saphire install-fix
saphire uninstall-fix
```

## Using the camera

1. Install the fix from Saphire (**Install fix**) or `saphire install-fix`  
2. Leave the **relay on** while you need the camera  
3. In Zoom, Meet, etc., choose **Saphire** — not the raw Opal device
4. When you’re done, **turn the relay off** to free CPU and power  

The camera LED stays on while the relay is running (by design).

For everyday calls, **1080p @ 30** is a good balance of quality and load. 4K@30 works but runs warmer.

### Framing: 4K in → 1080p out

This is the intended path for Meet/Zoom:

```text
Opal C1 sensor (always 4K)
        ↓
   zoom / center / pan   (crop inside the 4K frame)
        ↓
Virtual camera “Saphire”  (output size you pick, e.g. 1080p)
        ↓
     Meet / Zoom
```

| Control | Range | Meaning |
|---------|-------|---------|
| **Output resolution** | 4K / 1440p / **1080p** / 720p | What apps receive (pick **1080p** for calls) |
| **Zoom** | 100–400% | 100% = full 4K frame scaled down; 200% = 2× crop from 4K, then scale to output |
| **Horizontal** | −100…100 | Pan left / right |
| **Vertical** | −100…100 | Pan up / down |

Example headshot for Meet:

```bash
saphire set --res 1080p --fps 30 --zoom 160 --pan-y -15
```

Stopping the relay only stops the GStreamer producer — it does **not** kill Firefox/Chrome that had Saphire open as a camera.

## Secure Boot

If `v4l2loopback` fails to load (`Required key not available`), sign the module for Secure Boot (MOK enrollment), reboot, then run **Install fix** again. On Zorin/Ubuntu you may already have a signing helper from your distro setup; Arch users typically use their usual out-of-tree module signing flow.

## Development

```bash
cargo run -- status
cargo run -- preferences
cargo run -- daemon
```

## Layout

- `src/` — Rust tray daemon, D-Bus IPC, libadwaita UI  
- `resources/saphire-helper` — root backend (install / mode / service)  
- `assets/` — sapphire gem icons  
- `scripts/install.sh` — user install  

## License

MIT
