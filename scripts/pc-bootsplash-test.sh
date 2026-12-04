#!/usr/bin/env bash
# Wave 19 Slice 1 (Merge #62): Flagship graphical boot splash and any-PC auto-GUI check.
#
# Verifies that when `boot-splash` is active (mirroring bare-metal hardware even when COM1 exists):
#   1. Early boot does not bleed raw `EARLY_BG` text or the 640x480 CMD box onto the framebuffer;
#   2. After boot, `desk::show()` launches automatically into the Retina Tonga desktop even without
#      typing `gui`;
#   3. No kernel PANIC or EXCEPTION occurs.
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

pixels() {
    python3 - "$1" << 'PY'
import struct, sys, zlib
d = open(sys.argv[1], "rb").read()
if d[:8] != b"\x89PNG\r\n\x1a\n":
    print("early_bg=100 desk_bar=0 non_dark=0 (not a PNG)"); sys.exit(0)
i, idat, w, h, depth, ctype = 8, b"", 0, 0, 0, 0
while i < len(d):
    n, t = struct.unpack(">I4s", d[i:i + 8]); body = d[i + 8:i + 8 + n]; i += 12 + n
    if t == b"IHDR":
        w, h, depth, ctype = struct.unpack(">IIBB", body[:10])
    elif t == b"IDAT":
        idat += body
bpp = {2: 3, 6: 4}.get(ctype)
if depth != 8 or bpp is None or w == 0 or h == 0:
    print("early_bg=100 desk_bar=0 non_dark=0 (bad PNG)"); sys.exit(0)
raw, stride, prev, rows, o = zlib.decompress(idat), w * bpp, bytearray(w * bpp), [], 0
for y in range(h):
    f = raw[o]; line = bytearray(raw[o + 1:o + 1 + stride]); o += 1 + stride
    for x in range(stride):
        a = line[x - bpp] if x >= bpp else 0
        b = prev[x]; c = prev[x - bpp] if x >= bpp else 0
        if f == 1: line[x] = (line[x] + a) & 255
        elif f == 2: line[x] = (line[x] + b) & 255
        elif f == 3: line[x] = (line[x] + (a + b) // 2) & 255
        elif f == 4:
            p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
            line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
    rows.append(line); prev = line

early_bg = cmd_bg = non_dark = total = 0
for y in range(0, h, 4):
    r = rows[y]
    for x in range(0, w, 4):
        px = tuple(r[x * bpp:x * bpp + 3]); total += 1
        if px == (0x10, 0x20, 0x18): early_bg += 1
        if px == (0x08, 0x0B, 0x12): cmd_bg += 1
        if px != (0x0A, 0x0E, 0x14) and px != (0x00, 0x00, 0x00): non_dark += 1
print("early_bg=%d cmd_bg=%d non_dark=%d" % (
    early_bg * 100 // max(total, 1),
    cmd_bg * 100 // max(total, 1),
    non_dark * 100 // max(total, 1),
))
PY
}

grade() {
    local fail=0 S P eb cb nd
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    P="$2"
    grep -aqE '^\[pc\] starting the AfriSh shell on COM1' <<< "$S" || _f "shell did not reach COM1 ready"
    eb="$(printf '%s' "$P" | sed -nE 's/^early_bg=([0-9]+) .*/\1/p')"
    cb="$(printf '%s' "$P" | sed -nE 's/.*cmd_bg=([0-9]+) .*/\1/p')"
    nd="$(printf '%s' "$P" | sed -nE 's/.*non_dark=([0-9]+).*/\1/p')"
    [ -n "$eb" ] && [ "$eb" -le 2 ] || _f "legacy green boot-trail pixels present (${eb:-100}%)"
    [ -n "$cb" ] && [ "$cb" -le 5 ] || _f "raw 640x480 CMD console pixels present (${cb:-100}%)"
    [ -n "$nd" ] && [ "$nd" -ge 30 ] || _f "flagship desktop did not auto-render (${nd:-0}% non-dark)"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S"; then _f "kernel panicked"; fi
    return "$fail"
}

GREEN="[pc] Mansa x86-64 (PC), started by UEFI firmware
[pc] starting the AfriSh shell on COM1 (TSC 2400 MHz, clock CMOS RTC)
afrisovera> "

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-bootsplash-st.XXXXXX")" || return 1
    arm() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade "$D/s" "$4" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2 <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GREEN" "early_bg=0 cmd_bg=0 non_dark=95"
    arm legacy-boot-trail red "$GREEN" "early_bg=60 cmd_bg=0 non_dark=95"
    arm raw-cmd-screen red "$GREEN" "early_bg=0 cmd_bg=45 non_dark=60"
    arm blank-dark red "$GREEN" "early_bg=0 cmd_bg=0 non_dark=2"
    arm panic red "$GREEN"$'\n''KERNEL PANIC: splash fault' "early_bg=0 cmd_bg=0 non_dark=95"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 5 ]
}

echo "== PC flagship boot splash + any-PC auto-GUI check =="
selftest || { echo "PC BOOTSPLASH TEST FAILED (grader selftest)"; exit 1; }
[ "${1:-}" = "--selftest" ] && { echo "PC BOOTSPLASH SELFTEST ONLY"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC BOOTSPLASH TEST FAILED (qemu-system-x86_64 not on PATH)"; exit 1; }

cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC BOOTSPLASH TEST FAILED ($PC_EFI missing)"; exit 1; }

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-bootsplash.XXXXXX")"
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

QPID=
cleanup() { [ -n "${QPID:-}" ] && kill "$QPID" 2> /dev/null && wait "$QPID" 2> /dev/null || true; }
trap cleanup EXIT

qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/boot-splash,string=1 \
    -serial "tcp:127.0.0.1:4948,server,nowait" -qmp "tcp:127.0.0.1:4949,server,nowait" &
QPID=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py 4948 4949 "$(winpath "$W/splash_desk.png")" \
    "echo BOOTSPLASH-OK" > "$W/serial.log" 2>&1
cleanup
QPID=

PX="$(pixels "$W/splash_desk.png" 2> /dev/null || echo 'early_bg=100 cmd_bg=100 non_dark=0')"
echo "  | pixels: $PX"
if grade "$W/serial.log" "$PX"; then
    rm -rf "$W"
    echo "PC BOOTSPLASH TEST PASSED"
    exit 0
fi
echo "  logs and screenshot kept in $W"
echo "PC BOOTSPLASH TEST FAILED"
exit 1
