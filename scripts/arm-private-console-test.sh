#!/usr/bin/env bash
# arm-private-console (security-model.md section 12; the architect's verdict of 22 Nov 2026 on ARM): a RELEASE phone
# image never sends a private run's own text to any serial line. fw_cfg is not trusted for this on ARM (it is MMIO,
# which a real board can fake with RAM), so the switch is the build: private text reaches the PL011 only in a debug
# build that is not a release (uart::private_serial). nia-openwith shows the debug side (it reads a private run's
# prints from the PL011); this suite boots the release side.
#
# One boot of a release-profile ARM kernel with the `release` feature (and test-apps, for the `openwith` hook), the
# VFS disk holding scripts/lib/openwith-wasm.py's ow1.wasm: `openwith b.csv ow1.wasm`, `nia ow1.wasm`. The PL011
# carries the kernel's own line "[nia] ow1.wasm was opened with a file; its run is private" and the run's DENIED
# line (the run did happen), and NONE of its prints or file-call lines.
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

echo "== ARM private console (a release image keeps a private run's text off the PL011) =="
export CARGO_TARGET_DIR="$PWD/target/private-release"
cargo build --release -p mansa-kernel --features test-apps,release 2>&1 | tail -1
BIN="$CARGO_TARGET_DIR/aarch64-unknown-none/release/mansa-kernel"
[ -r "$BIN" ] || { echo "ARM PRIVATE CONSOLE TEST FAILED (harness: $BIN was not built)"; exit 1; }

W="$(mktemp -d "$T/arm-private-console.XXXXXX")"
python3 scripts/lib/openwith-wasm.py "$W/m" > /dev/null || { echo "ARM PRIVATE CONSOLE TEST FAILED (generator)"; exit 1; }
python3 scripts/lib/mkvfs-big.py image "$W/disk.img" --sectors 32768 ow1.wasm="$W/m/ow1.wasm" > /dev/null ||
    { echo "ARM PRIVATE CONSOLE TEST FAILED (disk image)"; exit 1; }
mkdir -p "$W/shots"

qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -drive "file=$W/disk.img,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -serial tcp:127.0.0.1:5264,server,nowait \
    -qmp tcp:127.0.0.1:5265,server,nowait -kernel "$BIN" &
Q=$!
python3 scripts/lib/cell-keys.py 5264 5265 "$W/shots" "openwith b.csv ow1.wasm" "nia ow1.wasm" "mem" > "$W/out.txt" 2>&1
pkill -f "tcp:127.0.0.1:5264," 2> /dev/null; kill "$Q" 2> /dev/null; wait "$Q" 2> /dev/null
tr -d '\r' < "$W/out.txt" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//' > "$W/clean.txt"
grep -aE "\[wasm app\]|^\[nia\] (TRAP|ow1|DENIED)|DENIED" "$W/clean.txt" | sed 's/^/  | /' | head -20

fail=0
_f() { echo "  FAIL: $*"; fail=1; }
grep -aqF "[nia] ow1.wasm was opened with a file; its run is private" "$W/clean.txt" ||
    _f "the run was not marked private (did it run?)"
grep -aqF "[nia] DENIED: app called host 'file_read' without the capability" "$W/clean.txt" ||
    _f "the run's DENIED line is missing (did it run to its third name?)"
grep -aqF "[wasm app]" "$W/clean.txt" && _f "the release image sent the private run's lines to the PL011"
grep -aq "KERNEL PANIC\|panicked" "$W/clean.txt" && _f "kernel panic"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "ARM PRIVATE CONSOLE TEST PASSED"
    exit 0
fi
echo "  (logs kept in $W)"
echo "ARM PRIVATE CONSOLE TEST FAILED"
exit 1
