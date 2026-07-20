# Saphire relay rewrite — implementation plan & handoff notes

Status date: 2026-07-20 ~12:55 EDT — **verified working end-to-end** after
the user replugged the camera (see §5; all checks passed: first frame
delivered, capture-ready loopback, Saphire named correctly in PipeWire,
live framing Apply, ~11% relay CPU). Kept as a handoff/reference document
for the diagnosis, edge cases, and fallback options.

---

## 1. Problem statement

The Opal C1 (USB `03e7:f63d`) is a fragile UVC camera:

- It only delivers 4K reliably when the client requests **exactly one** V4L2
  mmap buffer (generic frameworks request more and stall in PLAYING with no
  frames).
- After any STREAMOFF/close, a re-open frequently stalls (stale bulk endpoint
  state). Recovery requires a USB re-authorization (`echo 0/1 >
  .../authorized`) before reopening.
- Measured on this machine (2026-07-20): fresh open at 1080p streams fine;
  immediate re-opens stall; 1440p/4K stall with multi-buffer capture.

Saphire's architecture (correct, keep it): a root systemd service
(`opal-c1-relay.service`) owns the physical sensor permanently and feeds a
v4l2loopback device `/dev/video10` ("Saphire", `exclusive_caps=0`). Apps
(Meet/OBS/preview) only ever touch the loopback, never the flaky sensor.
udev + wireplumber rules hide the physical Opal nodes from user apps.

## 2. Root causes found (three independent bugs)

### Bug A — `max_openers` starvation → "not selectable as camera"
v4l2loopback (0.12.7, DKMS, kernel 6.17.0-40) defaults to `max_openers=10`.
Observed: Firefox alone held **9 fds** on `/dev/video10`, the relay writer
held 1 → every new `open()` returned `EBUSY`. WirePlumber could not open the
device (`Cannot open '/dev/video10': 16` in `journalctl --user -u
wireplumber`), so the Saphire node vanished from PipeWire and Meet. The GUI
preview (`gst-launch v4l2src device=/dev/video10`) failed the same way.

Fix (done, deployed): pass `max_openers=32` in every modprobe path and in
`/etc/modprobe.d/opal-c1-v4l2loopback.conf`; also write the runtime-writable
sysfs attr `/sys/devices/virtual/video4linux/video10/max_openers` so an
already-loaded module is fixed **without rmmod** (rmmod requires closing all
camera apps). Note: the sysfs write fails with EINVAL if the new value is
below the current open count — we only ever raise it.

### Bug B — GStreamer writer never wrote a single frame → preview black,
### device dead even when visible
The update's relay pipeline was:

    saphire-capture /dev/videoN | gst-launch-1.0 fdsrc ! rawvideoparse !
      videocrop ! videoscale ! videoconvert ! videorate ! YUY2 caps !
      queue leaky=downstream ! v4l2sink device=/dev/video10 io-mode=rw

Observed: pipeline reported PREROLLED/PLAYING, gst burned ~47% CPU for many
minutes, but `/proc/<gst pid>/io` showed `syscw` frozen (~365) — **zero
frame writes ever reached the loopback**. Consequence: v4l2loopback never
set `ready_for_capture` (that only happens on the writer's first `write()`
or REQBUFS(OUTPUT)), so the capture side returned EINVAL for G_FMT/ENUM_FMT
and every reader (WirePlumber, preview, `v4l2-ctl --get-fmt-video`) saw a
dead device. WirePlumber then described the node as "Unknown device".
The failure was silent: leaky queue discarded frames, gst stayed "PLAYING",
service looked healthy.

(Exact gst-internal reason wasn't pinned down — v4l2sink negotiation with
the pre-set YUYV format + io-mode=rw is suspected. Don't debug it; the
pipeline is gone.)

Fix (done in repo, **not yet verified live** — see §5): rewrote
`src/capture.rs` (`saphire-capture`) to own the whole path in one Rust
process: one-mmap-buffer NV12 capture → zoom/pan crop + bilinear scale →
YUYV `write()` straight to `/dev/video10`. Any stall (5 s poll timeout on
the camera fd), short frame streak, or loopback write error exits non-zero
so the service wrapper restarts + USB-resets. First delivered frame is
logged (`first frame delivered to virtual camera`) — grep for that in
`journalctl -u opal-c1-relay` as the primary health signal.

### Bug C — virtual camera label
PipeWire showed the node as "Unknown device (V4L2)" (`node.nick` was
"Saphire" but `node.description`/`device.description` came from udev, which
has no product info for loopback nodes). Fix (done in repo): udev rule now
sets `ENV{ID_V4L_PRODUCT}="Saphire"` on `KERNEL=="video10"`. Needs
`udevadm trigger -c change` + wireplumber restart to take effect (helper's
`refresh_user_pipewire` does the wireplumber part on start).

## 3. Changes made (all committed? NO — working tree only, nothing committed)

| File | Change |
|---|---|
| `src/capture.rs` | Full rewrite: relay binary with clap args (`src`, `--dst`, `--src-width/height`, `--out-width/height`, `--fps`, `--zoom`, `--pan-x/y`), crop/scale math ported from the old awk `compute_crop_margins` (same semantics so saved zoom/pan values keep meaning), NV12→YUYV bilinear-luma/nearest-chroma converter, 5 s frame watchdog, unit tests. |
| `resources/saphire-helper` | `VDEV_MAX_OPENERS=32` + `max_openers` in `modprobe_loopback`, modprobe.conf, relay-script fallback modprobe; `ensure_loopback_openers` (runtime sysfs fix, called from `ensure_loopback`); relay script (`write_relay_script` heredoc) now invokes `saphire-capture` directly with all framing args — gst pipeline, awk crop math, and the syscw bash watchdog removed; `keep_format=1,sustain_framerate=1` still set via `v4l2-ctl` before the writer starts; `relay_process_running()` greps for `saphire-capture` (was `gst-launch-1.0`); `stop_relay_producer` no longer pkills gst patterns; udev rule adds `ID_V4L_PRODUCT="Saphire"`; gstreamer packages dropped from apt install list. |
| `scripts/test-helper.sh` | Contract tests rewritten: forbids `gst-launch`/`rawvideoparse`/`v4l2sink`/`compute_crop_margins` in the helper, requires `--dst`, `max_openers` (≥4 occurrences), `ensure_loopback_openers`, `ID_V4L_PRODUCT="Saphire"`, `keep_format=1,sustain_framerate=1`, and keeps the pre-existing USB-reset invariants. |

Tests: `bash scripts/test-helper.sh` passes; `cargo test --release` passes
(6 tests); `cargo build --release` clean (one pre-existing dead-code warning
in `src/ipc.rs` — unrelated).

**Not changed**: GUI (`src/window.rs`, `src/preview.rs`), IPC, daemon. The
GUI preview reads `/dev/video10` via one-shot `gst-launch v4l2src` per frame
— fine once Bugs A/B are fixed (it needs the loopback to be capture-ready
and an opener slot). `src/main.rs` `Set` subcommand and helper `set-mode`
validation unchanged.

## 4. Live system state at handoff (host `gearbox`)

> Update 12:55 EDT: resolved — a physical replug recovered the camera and
> everything below about the wedge is historical. The new relay is live and
> verified. Edge case #8 (guard against reset loops on a wedged camera)
> remains open as future work.

- Deployed via pkexec: new `saphire-helper` and new `saphire-capture` are
  installed at `/usr/local/lib/saphire/`. `helper restart` was invoked; it
  rewrote `/usr/local/bin/opal-c1-relay.sh` (new design) and the modprobe
  conf, then USB-reset the camera…
- **…and the camera is now hard-wedged at the USB level.** After the reset
  it fails enumeration entirely: `can't set config #1, error -110/-71`,
  `Device not responding to setup address`. Tried: authorized 0/1 cycle,
  sysfs `bConfigurationValue`, usb unbind/rebind, per-port `disable` VBUS
  cycles (up to 60 s off, both usb5-port2 and usb6-port2 — the device is a
  USB3 device that falls back to high-speed 5-2 when wedged), xhci PCI
  driver unbind/rebind (`0000:05:00.0`). Nothing brought it back.
  **A physical replug (or if bus-powered dock, dock power cycle) is
  required.** The relay service was left `systemctl stop`ped to avoid it
  fighting during recovery — run `pkexec /usr/local/lib/saphire/saphire-helper start`
  after the camera re-enumerates (`lsusb -d 03e7:f63d`).
- `/dev/video10` exists, module loaded with old params but sysfs
  `max_openers` already raised to 32 at runtime; modprobe.conf updated so a
  reboot/reload gets 32 too.
- Loopback currently NOT capture-ready (no writer since the gst pipeline
  died) — expected until the new relay runs with a working camera.
- Duplicate user processes observed earlier: two `saphire daemon` (PIDs from
  09:00 and 09:11) plus the GUI. Harmless but consider `pkill -x saphire`
  and relaunch once.
- `~/.local/bin/saphire` (GUI/CLI binary) was NOT reinstalled — not needed,
  no GUI code changed. If in doubt run `./scripts/install.sh` (it builds and
  installs everything including helper + capture via sudo).

## 5. Remaining work / verification checklist (in order)

1. **User replugs the camera.** Confirm `lsusb -d 03e7:f63d` and that UVC
   nodes appear (`v4l2-ctl --list-devices` → "Opal C1", typically
   `/dev/video2`/`3` + `/dev/media1`).
2. Start the relay: `pkexec /usr/local/lib/saphire/saphire-helper start`.
3. Verify frames flow:
   - `journalctl -u opal-c1-relay -f` → expect
     `relaying /dev/videoX 3840x2160 NV12 → /dev/video10 1920x1080 YUYV`
     then `first frame delivered to virtual camera`.
   - `v4l2-ctl -d /dev/video10 --get-fmt-video` → must show 1920x1080 YUYV
     (no more EINVAL).
   - One-shot frame grab as the user:
     `gst-launch-1.0 -q v4l2src device=/dev/video10 num-buffers=1 ! videoconvert ! videoscale ! video/x-raw,format=RGB,width=640,height=360 ! fdsink fd=1 | wc -c`
     → expect `691200`.
4. Measure relay CPU (`ps -o pcpu -C saphire-capture`). The 4K NV12→1080p
   YUYV bilinear scaler is single-threaded Rust. If it can't hold 30 fps
   (watch for `short frame` / stutter), options: nearest-neighbor luma,
   row-parallelism with std threads, or capture at 1080p when zoom==100
   (see edge case #12).
5. Verify PipeWire: `systemctl --user restart wireplumber`, then
   `wpctl status` → Saphire should be a Video Source; with the new udev rule
   it should be *named* "Saphire" (check `udevadm info /dev/video10 | grep
   ID_V4L_PRODUCT`; if missing run `sudo udevadm control --reload-rules &&
   sudo udevadm trigger -c change /sys/class/video4linux/video10`).
6. Verify GUI preview: open Saphire settings; preview should go live within
   ~1 s. Framing sliders → Apply → `set-mode` path restarts relay with new
   zoom/pan; verify via journal + preview.
7. Verify Meet/OBS can select "Saphire" and see frames. Verify reader churn:
   open/close Meet twice, preview stays alive (keep_format=1 covers this).
8. Stress: `systemctl restart opal-c1-relay` 3×; unplug/replug camera while
   relay runs (service loop should find it again); `pkexec … set-mode 1280
   720 30 200 50 -50` live.
9. Run `bash scripts/test-helper.sh` and `cargo test --release` once more,
   then commit. Suggested message: "Rewrite relay data path in Rust; fix
   loopback opener starvation and silent writer stall".

## 6. Edge cases & gotchas (READ BEFORE TOUCHING)

1. **Never `fuser -k /dev/video10`.** It kills Firefox/Chrome holding the
   virtual cam (historical user-visible bug). Producer-only kills:
   `pkill -x saphire-capture`.
2. **`pkill -f` self-kill:** a root shell whose command line contains the
   pattern (e.g. `v4l2sink device=/dev/video10`) kills itself. Use `pkill -x`
   with exact process names only.
3. **max_openers sysfs write fails (EINVAL)** if new value < current open
   count. Only raise. Module param write
   (`/sys/module/v4l2loopback/parameters/max_openers`) does NOT affect
   existing devices — must use the per-device attr or reload.
4. **rmmod v4l2loopback requires zero openers.** Browsers holding
   `/dev/video10` block it; `ensure_loopback` intentionally refuses to kill
   them and dies with a "close apps" message. That's why the runtime sysfs
   fix exists.
5. **`ready_for_capture` semantics (v4l2loopback 0.12.7):** capture side
   (G_FMT/ENUM_FMT/REQBUFS) returns EINVAL/EIO until the writer's first
   `write()` or REQBUFS(OUTPUT). `--set-fmt-video-out` alone is NOT enough.
   With `keep_format=0` it resets when the last fd closes → we set
   `keep_format=1,sustain_framerate=1` before starting the writer.
   Diagnostic: `v4l2-ctl -d /dev/video10 --get-fmt-video` EINVAL ⇒ no writer
   has ever written.
6. **One-buffer rule for the Opal:** REQBUFS count must be 1 on the sensor
   (`request.count != 1` is a hard error in capture.rs). Do not "improve"
   this to a ring of buffers.
7. **USB reset before every sensor reopen.** Both `cmd_start`, `set-mode`
   (live apply) and the relay retry loop (`attempt > 1`) do
   authorized-0/1 cycles. Removing these regresses the original "camera
   won't come back" bug. BUT see #8.
8. **USB resets can hard-wedge the camera** (today: `error -110/-71`,
   enumeration failure that survives VBUS off for 60 s and xhci
   unbind/rebind — only physical replug helps). Consider adding a guard:
   if enumeration fails after a reset (no `lsusb` within ~20 s), STOP
   resetting and surface "replug the camera" to the user (notify via the
   GUI daemon / `cmd_status` field) instead of looping resets every retry
   cycle. This is the biggest remaining robustness gap.
9. **The camera device node number moves** (video2/video3/video4…) after
   resets; `find_opal_video` matches by `v4l2-ctl --list-devices` "Opal C1"
   block (excluding Saphire/loopback) with a sysfs fallback, and skips UVC
   *metadata* nodes (they expose no pixel formats). Keep both filters.
10. **exclusive_caps must stay 0.** With 1, CAPTURE caps disappear on this
    kernel and Meet/preview break. `ensure_loopback` force-reloads if it
    detects `exclusive_caps=Y`.
11. **The relay script heredoc (`RELAY_EOF`) is single-quoted** — variables
    are NOT expanded at write time. Any constant used inside
    `/usr/local/bin/opal-c1-relay.sh` must be defined inside the heredoc
    (e.g. `VDEV_MAX_OPENERS=32` appears twice in the helper: once for the
    helper itself, once inside the relay script).
12. **fps handling:** sensor always runs 30 fps; `--fps 15/10` drops frames
    (`frame_step`). Output size must be even-width (YUYV pairs pixels).
    Supported outputs (validated in helper `set-mode` and relay conf
    parsing): 3840x2160, 2560x1440, 1920x1080, 1280x720 @ 30/15/10.
13. **Framing math parity:** `crop_window()` in capture.rs mirrors the old
    awk + `src/preview.rs::sensor_window()` math. If you change one, change
    the GUI preview math too, or saved zoom/pan and the preview overlay
    drift apart.
14. **GUI preview opens the loopback ~12×/s** (one-shot gst per frame).
    Each open consumes an opener slot briefly; that's why headroom matters
    (32). If you ever see EBUSY flapping in the preview with many readers,
    raise `VDEV_MAX_OPENERS`.
15. **WirePlumber caches state:** after fixing device visibility/labels,
    `systemctl --user restart wireplumber` (helper's
    `refresh_user_pipewire` does this for all logged-in users).
16. **Helper `status` must stay unprivileged** (GUI polls it without
    pkexec). Don't add root-only reads to `cmd_status`.
17. **polkit prompts:** `pkexec` from a terminal without a GUI agent fails;
    from this environment it triggered the desktop polkit dialog and the
    user approved. Batch privileged work into few pkexec calls.
18. **Kernel/DKMS:** v4l2loopback 0.12.7-2ubuntu5.1 on kernel 6.17.0-40.
    dkms status shows a stale 6.17.0-35 build with a diff warning — ignore,
    the running kernel's module is fine.
19. **Do not reintroduce loopback health probes** that open `/dev/video10`
    as a capture client from the service (`virtual_has_frames` of old) —
    it caused false stalls and 16 s camera flaps. Health = the relay
    process's own exit codes now. Contract tests enforce this.
20. **`set -euo pipefail` in the helper:** `grep -c` returns exit 1 on zero
    matches — always `|| true` inside command substitutions there.

## 7. If the Rust relay still can't get frames after replug

Fallback ladder (try in order, keep the single-process architecture):

1. Capture at 1080p (`--src-width 1920 --src-height 1080`) when zoom==100
   and output==1080p — pure copy path (still NV12→YUYV convert), far less
   USB bandwidth. Measured: 1080p first-open streams reliably.
2. If NV12 4K capture itself EINVALs on dequeue after minutes (seen twice
   pre-rewrite): treat as stall, exit, let the wrapper USB-reset — already
   the design; just confirm the wrapper's backoff doesn't spiral (MAX_RETRIES
   10 → outer loop sleeps → USB reset).
3. If YUYV on the loopback misbehaves with some apps, switch output to NV12
   (PipeWire handles NV12); capture.rs conversion becomes plane crop/scale
   only. Update helper `--set-fmt`… nothing — only capture.rs `open_output`
   and the GUI preview caps would change (preview lets videoconvert handle
   it automatically).

## 8. Quick reference — key commands

```bash
# status (unprivileged)
/usr/local/lib/saphire/saphire-helper status
# start/stop/restart/set-mode (privileged)
pkexec /usr/local/lib/saphire/saphire-helper start
pkexec /usr/local/lib/saphire/saphire-helper set-mode 1920 1080 30 125 -50 -40
# logs
journalctl -u opal-c1-relay -f
journalctl --user -u wireplumber | grep video10
# who holds the loopback
for p in /proc/[0-9]*; do c=$(ls -l $p/fd 2>/dev/null | grep -c video10); \
  [ "$c" -gt 0 ] && echo "${p#/proc/} $(cat $p/comm): $c"; done
# loopback state
v4l2-ctl -d /dev/video10 --get-fmt-video        # EINVAL = writer never wrote
cat /sys/devices/virtual/video4linux/video10/max_openers
# relay binary manually (as root, camera at /dev/video2)
/usr/local/lib/saphire/saphire-capture /dev/video2 --dst /dev/video10 \
  --out-width 1920 --out-height 1080 --fps 30 --zoom 100
```
