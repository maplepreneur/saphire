#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
HELPER="${ROOT}/resources/saphire-helper"
INSTALLER="${ROOT}/scripts/install.sh"

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

assert_contains() {
    local pattern="$1" message="$2"
    grep -Fq -- "$pattern" "$HELPER" || fail "$message"
}

assert_not_contains() {
    local pattern="$1" message="$2"
    if grep -Fiq -- "$pattern" "$HELPER"; then
        fail "$message"
    fi
}

bash -n "$HELPER"

assert_contains 'SRC_CAP_W=3840' "relay input must remain 4K"
assert_contains 'SRC_CAP_H=2160' "relay input must remain 4K"
assert_contains 'RELAY_WIDTH=3840' "output must be raw 4K (no downscale)"
assert_contains 'RELAY_HEIGHT=2160' "output must be raw 4K (no downscale)"

# Triple loopback: Saphire + OBS VCam + Saphire Call (NV12 for browsers)
assert_contains 'LOOPBACK_DEVICES=3' "need three loopback nodes"
assert_contains 'OBS Virtual Camera' "OBS virtual camera node label required"
assert_contains 'Saphire Call' "browser-facing Call node required"
assert_contains 'VDEV_OBS_NUM=11' "OBS virtual camera on video11"
assert_contains 'VDEV_CALL_NUM=12' "Saphire Call on video12"
assert_contains 'exclusive_caps=1,1,1' "exclusive_caps must be per-device array"
assert_contains 'saphire-call-bridge' "YUYV→NV12 bridge required for Firefox"

# Raw passthrough capture binary (no framing args)
assert_contains '"$CAPTURE_BIN" "$src_dev"' "relay must use saphire-capture"
assert_contains '--dst "$dst_dev"' "saphire-capture must write the loopback itself"
assert_not_contains 'gst-launch' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'rawvideoparse' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'v4l2sink' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'compute_crop_margins' "framing math must not live in the helper"
assert_not_contains '--zoom' "capture must not take zoom (OBS handles framing)"
assert_not_contains '--pan-x' "capture must not take pan (OBS handles framing)"
assert_not_contains '--stream-to=-' "relay must not use partial-write-unsafe v4l2-ctl output"
assert_not_contains 'v4l2loopback-ctl set-caps' "caps setup must not leave a temporary writer stuck"

assert_contains 'keep_format=0' "stale loopback format must be unlockable before producer start"
assert_contains 'keep_format=1,sustain_framerate=1' "loopback must keep its format across reader churn"
assert_contains 'pixelformat=NV12' "loopback must advertise NV12"
assert_contains 'set-fmt-video-out=' "producer start must reassert NV12 OUTPUT size"

assert_contains 'exclusive_caps=1' "Signal/Chrome need exclusive_caps so cameras appear as CAPTURE-only"
if grep -E 'systemctl --user restart wireplumber' "$HELPER" | grep -vE '^[[:space:]]*#' | grep -q .; then
    fail "refresh_user_pipewire must not hard-restart wireplumber (kills BT headphones)"
fi

assert_not_contains 'virtual_has_frames' "relay must not open the loopback repeatedly for health probes"
assert_not_contains 'cpu_ticks' "relay must not infer camera health from process CPU usage"
assert_not_contains '/dev/video9' "legacy loopback device must not be managed"
assert_not_contains 'fuser -TERM "$node"' "module migration must not terminate virtual-camera consumers"
assert_not_contains '/parameters/devices' "module reload must not rely on an unreliable device-count parameter"

assert_contains 'VDEV_MAX_OPENERS=32' "loopback opener cap must be raised above the module default"
openers_args=$(grep -c 'max_openers=' "$HELPER")
[ "$openers_args" -ge 4 ] || fail "every modprobe/options path must set max_openers (found $openers_args)"
assert_contains 'ensure_loopback_openers' "already-loaded loopback must get max_openers raised without rmmod"

assert_contains 'ENV{ID_V4L_PRODUCT}="Saphire"' "Saphire must be named in device pickers"
assert_contains 'ENV{ID_V4L_PRODUCT}="OBS Virtual Camera"' "OBS Virtual Camera must be named in pickers"

reset_calls=$(grep -c 'usb_reset_opal ||' "$HELPER")
[ "$reset_calls" -ge 3 ] || fail "install, start, and restarts must reset the Opal before reopening it"
assert_contains 'if [ "$attempt" -gt 1 ]; then' "each failed stream reopen must reset stale USB state"

grep -Fq 'saphire-capture' "$INSTALLER" \
    || fail "installer must deploy the relay executable"

echo "helper contract tests passed"
