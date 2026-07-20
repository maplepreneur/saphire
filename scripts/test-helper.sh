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
assert_contains '"$CAPTURE_BIN" "$src_dev"' "relay must use the one-buffer capture executable"
assert_contains 'rawvideoparse format=nv12' "GStreamer must parse the one-buffer 4K capture"
assert_not_contains 'v4l2src device="$src_dev"' "GStreamer must not allocate an oversized Opal buffer pool"
assert_not_contains '--stream-to=-' "relay must not use partial-write-unsafe v4l2-ctl output"
assert_contains '--set-fmt-video-out=' "loopback output must be fixed without a temporary writer"
assert_not_contains 'v4l2loopback-ctl set-caps' "caps setup must not leave a temporary writer stuck"
assert_contains 'v4l2sink device="$dst_dev" io-mode=rw' "loopback sink must avoid the broken mmap buffer pool"
assert_contains '! videoscale \' "pipeline must scale after cropping"
assert_contains '! videoconvert \' "pipeline must convert after scaling"
assert_not_contains 'virtual_has_frames' "relay must not open the loopback repeatedly for health probes"
assert_not_contains 'cpu_ticks' "relay must not infer camera health from process CPU usage"
assert_not_contains '/dev/video9' "legacy loopback device must not be managed"
assert_not_contains '/dev/video11' "legacy loopback device must not be managed"
assert_not_contains 'fuser -TERM "$node"' "module migration must not terminate virtual-camera consumers"
assert_not_contains '/parameters/devices' "module reload must not rely on an unreliable device-count parameter"

reset_calls=$(grep -c 'usb_reset_opal ||' "$HELPER")
[ "$reset_calls" -ge 3 ] || fail "install, start, and live Apply must reset the Opal before reopening it"
assert_contains 'if [ "$attempt" -gt 1 ]; then' "each failed stream reopen must reset stale USB state"

grep -Fq 'saphire-capture' "$INSTALLER" \
    || fail "installer must deploy the one-buffer capture executable"

echo "helper contract tests passed"
