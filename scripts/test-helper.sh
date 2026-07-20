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

# The whole frame path (one-buffer capture, framing, loopback write) lives in
# saphire-capture. A shell/GStreamer pipe wedged silently: PLAYING pipeline,
# zero frames written, virtual camera never capture-ready.
assert_contains '"$CAPTURE_BIN" "$src_dev"' "relay must use the saphire-capture relay executable"
assert_contains '--dst "$dst_dev"' "saphire-capture must write the loopback itself"
assert_not_contains 'gst-launch' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'rawvideoparse' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'v4l2sink' "no GStreamer stage may sit between capture and loopback"
assert_not_contains 'compute_crop_margins' "framing math must live in saphire-capture, not awk"
assert_not_contains '--stream-to=-' "relay must not use partial-write-unsafe v4l2-ctl output"
assert_not_contains 'v4l2loopback-ctl set-caps' "caps setup must not leave a temporary writer stuck"

# Readers (Meet/preview) come and go; the negotiated format must survive that.
assert_contains 'keep_format=1,sustain_framerate=1' "loopback must keep its format across reader churn"

assert_not_contains 'virtual_has_frames' "relay must not open the loopback repeatedly for health probes"
assert_not_contains 'cpu_ticks' "relay must not infer camera health from process CPU usage"
assert_not_contains '/dev/video9' "legacy loopback device must not be managed"
assert_not_contains '/dev/video11' "legacy loopback device must not be managed"
assert_not_contains 'fuser -TERM "$node"' "module migration must not terminate virtual-camera consumers"
assert_not_contains '/parameters/devices' "module reload must not rely on an unreliable device-count parameter"

# Default max_openers=10 lets one browser starve WirePlumber/preview (EBUSY)
assert_contains 'VDEV_MAX_OPENERS=32' "loopback opener cap must be raised above the module default"
openers_args=$(grep -c 'max_openers=' "$HELPER")
[ "$openers_args" -ge 4 ] || fail "every modprobe/options path must set max_openers (found $openers_args)"
assert_contains 'ensure_loopback_openers' "already-loaded loopback must get max_openers raised without rmmod"

# Loopback nodes carry no product info; without this PipeWire shows the
# virtual camera as "Unknown device" in Meet/OBS pickers.
assert_contains 'ENV{ID_V4L_PRODUCT}="Saphire"' "virtual camera must be named Saphire in device pickers"

reset_calls=$(grep -c 'usb_reset_opal ||' "$HELPER")
[ "$reset_calls" -ge 3 ] || fail "install, start, and live Apply must reset the Opal before reopening it"
assert_contains 'if [ "$attempt" -gt 1 ]; then' "each failed stream reopen must reset stale USB state"

grep -Fq 'saphire-capture' "$INSTALLER" \
    || fail "installer must deploy the relay executable"

echo "helper contract tests passed"
