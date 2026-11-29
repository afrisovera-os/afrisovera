#!/usr/bin/env bash
# nia-openwith (claude/nia-a8, A8, OPEN_WITH_PLAN.md sections 2, 3 and 7, the architect's verdict of 22 Nov): "open
# with" hands an app ONE file for one start. The test images' `openwith NAME APP` stores the record the way Files'
# Open will (nia::open_with); the apps are unverified disk apps (scripts/lib/openwith-wasm.py) that list print and putc
# only, so `file` is never theirs. One boot:
#   1  openwith b.csv ow1.wasm; nia ow1.wasm: opened gives 5; b.csv written (3) and read (3); b.csv.fmt written (3);
#      other.txt refused (DENIED file_read, TRAP); the run is marked private;
#   2  nia ow1.wasm again with no record: opened gives 0, the first file_write is refused (a second app after the
#      first gets nothing);
#   3  openwith b.csv ow2.wasm; nia ow2.wasm: the same, then b.csv.long refused (no prefix matching);
#   4  openwith b.csv ow3.wasm; nia ow3.wasm: the same, then c.csv.fmt refused (another file's sidecar);
#   5  openwith b.csv ow2.wasm, then nia ow1.wasm (0: the record is for ow2 and ow1's start drops it), then
#      nia ow2.wasm (0: dropped, never handed on);
#   6  the grant through A6's calls (claude/nia-grant6, the architect's request of 22 Nov; scripts/lib/
#      openwith6-wasm.py): ow4 (file_size), ow5 (file_read_at) and ow6 (the write stream: file_open_write,
#      file_append, file_commit), each run three times: openwith b.csv owN; nia owN; a key picks the refused name
#      (1 other.txt, 2 b.csv.long, 3 c.csv.fmt). opened gives 5, the call on b.csv gives 3 and on b.csv.fmt 3, then
#      the third name is refused (DENIED that call, TRAP; for the stream, the open to the other name); the run is
#      private. Then each once more with no record: 0, and the first call is refused (a second app gets nothing).
#      Three apps, not nine: the VFS holds 24 files and the kernel writes 12 at boot;
#   7  ls: b.csv and b.csv.fmt are there, written through the grant; no other.txt, b.csv.long or c.csv.fmt.
# No panic. Runs on the PC kernel through the pc-arch shim as it is. The runs are private (security-model.md
# section 12), so on the PC their prints reach COM1 only under the test rig, fw_cfg opt/afrisovera/test-grants
# (the ARM debug image ignores it; pc-private-console and arm-private-console grade the rule itself).
set -uo pipefail

export CARGO_TARGET_DIR="$PWD/target/test-apps"
BIN="$CARGO_TARGET_DIR/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel --features test-apps 2>&1 | tail -1
if [ -n "${PC_EFI:-}" ]; then # on the PC through the shim: the test-apps PC kernel
    cargo build -p mansa-kernel --bin mansa-pc --features pc,test-apps --target x86_64-unknown-uefi 2>&1 | tail -1
    export PC_EFI="$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi"
fi
T="${TMPDIR:-/tmp}/nia-openwith"
rm -rf "$T"; mkdir -p "$T/shots"
python3 scripts/lib/openwith-wasm.py "$T/m" > /dev/null || { echo "NIA-OPENWITH TEST FAILED (generator)"; exit 1; }
python3 scripts/lib/openwith6-wasm.py "$T/m" > "$T/spec6.txt" || { echo "NIA-OPENWITH TEST FAILED (generator 6)"; exit 1; }
OW6=(); CMD6=(); CMD6E=()
while read -r n _; do
    OW6+=("$n.wasm=$T/m/$n.wasm")
    for k in 31 32 33; do CMD6+=("openwith b.csv $n.wasm" "&nia $n.wasm" "@opened with a file" "~0.5" ":$k" "="); done
    CMD6E+=("&nia $n.wasm" "~1.5" ":31" "=")
done < "$T/spec6.txt"
IMG="$T/disk.img"
python3 scripts/lib/mkvfs-big.py image "$IMG" --sectors 32768 ow1.wasm="$T/m/ow1.wasm" ow2.wasm="$T/m/ow2.wasm" \
    ow3.wasm="$T/m/ow3.wasm" "${OW6[@]}" > /dev/null || { echo "NIA-OPENWITH TEST FAILED (disk image)"; exit 1; }
FAILS=0
fail() { echo "  FAIL: $1"; FAILS=$((FAILS + 1)); }

qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -serial tcp:127.0.0.1:5238,server,nowait \
    -qmp tcp:127.0.0.1:5239,server,nowait -kernel "$BIN" &
Q=$!
python3 scripts/lib/cell-keys.py 5238 5239 "$T/shots" \
    "openwith b.csv ow1.wasm" "nia ow1.wasm" "nia ow1.wasm" \
    "openwith b.csv ow2.wasm" "nia ow2.wasm" "openwith b.csv ow3.wasm" "nia ow3.wasm" \
    "openwith b.csv ow2.wasm" "nia ow1.wasm" "nia ow2.wasm" "${CMD6[@]}" "${CMD6E[@]}" \
    "ls" "mem" > "$T/out.txt" 2>&1
pkill -f "tcp:127.0.0.1:5238," 2> /dev/null; kill "$Q" 2> /dev/null; wait "$Q" 2> /dev/null
tr -d '\r' < "$T/out.txt" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//' > "$T/clean.txt"
grep -aE "^afrisovera> |\[wasm app\]|^\[nia\] (TRAP|ow)|DENIED|^openwith" "$T/clean.txt" | sed 's/^/  /' | head -70
grep -aq "KERNEL PANIC\|panicked" "$T/clean.txt" && fail "kernel panic"
seg() { awk -v c="afrisovera> $1" -v n="${2:-1}" 'index($0, c) == 1 && length($0) == length(c) {k++; if (k == n) {on=1; next}}
        on && index($0, "afrisovera>") {exit} on' "$T/clean.txt"; }
prints() { grep -aoE '\[wasm app\] print\(-?[0-9]+\)' | grep -oE '[-]?[0-9]+' | tr '\n' ' ' | sed 's/ $//'; }
granted_run() { # granted_run <app> <occurrence> <third name>
    local S
    S="$(seg "nia $1" "$2")"
    [ "$(prints <<< "$S")" = "5 3 3 3" ] || fail "$1 ($3): printed [$(prints <<< "$S")], not [5 3 3 3]"
    grep -aqF "[nia] DENIED: app called host 'file_read' without the capability" <<< "$S" || fail "$1: $3 was not refused"
    grep -aqF "[nia] $1 was opened with a file; its run is private" <<< "$S" || fail "$1: the run was not marked private"
}
empty_run() { # empty_run <app> <occurrence> <why>
    local S
    S="$(seg "nia $1" "$2")"
    [ "$(prints <<< "$S")" = "0" ] || fail "$1 ($3): printed [$(prints <<< "$S")], not [0]"
    grep -aqF "[nia] DENIED: app called host 'file_write' without the capability" <<< "$S" || fail "$1 ($3): its file_write was not refused"
    grep -aqF "its run is private" <<< "$S" && fail "$1 ($3): marked private with no record"
}
granted_run ow1.wasm 1 "other.txt"
empty_run ow1.wasm 2 "a second app after the first"
granted_run ow2.wasm 1 "b.csv.long, a prefix"
granted_run ow3.wasm 1 "c.csv.fmt, another file's sidecar"
empty_run ow1.wasm 3 "a record for ow2"
empty_run ow2.wasm 2 "dropped by ow1's start"
granted6() { # granted6 <app> <occurrence> <call> <third name>
    local S
    S="$(seg "nia $1" "$2")"
    [ "$(prints <<< "$S")" = "5 3 3" ] || fail "$1 ($3, $4): printed [$(prints <<< "$S")], not [5 3 3]"
    grep -aqF "[nia] DENIED: app called host '$3' without the capability" <<< "$S" || fail "$1: $4 was not refused ($3)"
    grep -aqF "[nia] $1 was opened with a file; its run is private" <<< "$S" || fail "$1 ($4): the run was not marked private"
}
empty6() { # empty6 <app> <call>
    local S
    S="$(seg "nia $1" 4)"
    [ "$(prints <<< "$S")" = "0" ] || fail "$1 (a second app, $2): printed [$(prints <<< "$S")], not [0]"
    grep -aqF "[nia] DENIED: app called host '$2' without the capability" <<< "$S" || fail "$1 (a second app): its $2 was not refused"
    grep -aqF "its run is private" <<< "$S" && fail "$1 (a second app): marked private with no record"
}
while read -r n call; do
    granted6 "$n.wasm" 1 "$call" other.txt
    granted6 "$n.wasm" 2 "$call" "b.csv.long, a prefix"
    granted6 "$n.wasm" 3 "$call" "c.csv.fmt, another file's sidecar"
    empty6 "$n.wasm" "$call"
done < "$T/spec6.txt"
L="$(seg "ls")"
grep -aqE "(^|[[:space:]])b\.csv$" <<< "$L" || fail "ls: no b.csv"
grep -aqE "(^|[[:space:]])b\.csv\.fmt$" <<< "$L" || fail "ls: no b.csv.fmt"
grep -aqE "(^|[[:space:]])(other\.txt|b\.csv\.long|c\.csv\.fmt)$" <<< "$L" && fail "ls: a refused name exists"
[ "$FAILS" -eq 0 ] || { echo "NIA-OPENWITH TEST FAILED ($FAILS check(s))"; exit 1; }
echo "NIA-OPENWITH TEST PASSED"
