#!/usr/bin/env bash
# Universal Class Drivers Slice 5 Stage G1 (UNIVERSAL_CLASS_DRIVERS_PLAN.md, ARCHITECT_REVIEWS 26 Nov 2026):
# `8086:1916` Intel HD Graphics 520 Skylake GT2 read-only display engine probe (`gfx`, `gfx selftest`),
# bounded `backlight set <10..100>` with bit-29 inverted PWM polarity and `< 10%` floor, and `hwdb` /
# `hwscan` / `asili` integration while keeping `screen.rs` and `gop-display` untouched.
#
#   scripts/pc-intelgfx-test.sh              # grader selftest, then QEMU q35 boot
#   scripts/pc-intelgfx-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" 2> /dev/null | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

answer() { # answer <text> <command>
    C="afrisovera> $2" awk '$0 == ENVIRON["C"] {on = 1; next} /^afrisovera> / {on = 0} on' <<< "$1"
}

grade() { # grade <serial log>
    local fail=0 S G D
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(clean "$1")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^gfx: no supported Skylake Gen9 Intel graphics \(display is 1234:1111 at 00:01\.0\); gop-display active$' ||
        _f "gfx did not report quiet 1234:1111 absence with gop-display active"
    grep -aqE '^\[intel-gfx\]' <<< "$S" && _f "intel-gfx claimed on a PC with QEMU VGA 1234:1111"
    has '^gfx selftest: 9 of 9 passed$' || _f "gfx selftest did not pass 9 of 9"
    grep -aqE '^gfx selftest: .* FAILED' <<< "$S" && _f "a gfx selftest arm failed"
    has '^backlight set: refused \(< 10% is blocked so the screen cannot go black; use 10\.\.100\)$' ||
        _f "backlight set < 10% was not refused by name"
    has '^backlight set: refused \(no Intel graphics at 00:02\.0; nothing written\)$' ||
        _f "backlight set 50 did not refuse cleanly on non-Intel QEMU VGA"
    G="$(answer "$S" 'hwscan PCI\VEN_8086&DEV_1916')"
    grep -aqxE 'hwscan: pci 8086:1916 is Intel HD Graphics 520 \(Skylake GT2\): intel-gfx drives it' <<< "$G" ||
        _f "hwscan PCI\\VEN_8086&DEV_1916 did not resolve intel-gfx"
    G="$(answer "$S" 'hwscan drivers')"
    grep -aqxE '  driver gop-display: fixed place \(CPU, firmware or legacy port\): no bus id' <<< "$G" ||
        _f "hwscan drivers missing gop-display"
    grep -aqE '  driver intel-gfx:' <<< "$G" &&
        _f "hwscan drivers unexpectedly listed intel-gfx on 1234:1111"
    grep -aqxE 'hwscan: [1-9][0-9]* registered driver\(s\), 0 without a match table' <<< "$G" ||
        _f "hwscan drivers reported unbound registered driver"
    D="$(answer "$S" 'devices')"
    grep -aqE '^gop-display +display +0x[0-9a-f]+ +OK$' <<< "$D" ||
        _f "gop-display not OK in devices"
    grep -aqE '^intel-gfx ' <<< "$D" && _f "intel-gfx unexpectedly registered in devices on 1234:1111"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S"; then _f "the kernel panicked"; fi
    return "$fail"
}

GREEN="[pc] MANSA-PC BOOT OK
afrisovera> gfx
gfx: no supported Skylake Gen9 Intel graphics (display is 1234:1111 at 00:01.0); gop-display active
afrisovera> gfx selftest
gfx selftest: skylake BINDS: ok
gfx selftest: bar0 size >= 16 MiB: ok
gfx selftest: mock Gen9 gfx info: ok
gfx selftest: pwm active-high set: ok
gfx selftest: pwm inverted bit-29 set: ok
gfx selftest: pwm safety refusals: ok
gfx selftest: gmbus edid -> edid::parse: ok
gfx selftest: gmbus nak & timeout: ok
gfx selftest: hwdb intel-gfx row: ok
gfx selftest: 9 of 9 passed
afrisovera> backlight set 0
backlight set: refused (< 10% is blocked so the screen cannot go black; use 10..100)
afrisovera> backlight set 5
backlight set: refused (< 10% is blocked so the screen cannot go black; use 10..100)
afrisovera> backlight set 50
backlight set: refused (no Intel graphics at 00:02.0; nothing written)
afrisovera> hwscan PCI\\VEN_8086&DEV_1916
hwscan: pci 8086:1916 is Intel HD Graphics 520 (Skylake GT2): intel-gfx drives it
afrisovera> hwscan drivers
hwscan: registered drivers and how each finds its device
  driver gop-display: fixed place (CPU, firmware or legacy port): no bus id
hwscan: 10 registered driver(s), 0 without a match table
afrisovera> devices
gop-display        display    0x0000000000  OK"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-intelgfx-selftest.XXXXXX")" || return 1
    arm() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade "$D/s" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    g() { printf '%s\n' "$GREEN" | sed "$1"; }
    echo "  --- grader selftest (no QEMU) ---"
    arm model-green green "$GREEN"
    arm crlf green "$(printf '%s\n' "$GREEN" | sed 's/$/\r/')"
    arm intel-claimed-on-vga red "$(printf '[intel-gfx] 8086:1916 at 00:02.0\n%s\n' "$GREEN")"
    arm gfx-wrong-display red "$(g 's/1234:1111 at 00:01\.0/8086:1916 at 00:02.0/')"
    arm selftest-short red "$(g 's/9 of 9 passed/8 of 9 passed/')"
    arm selftest-failed red "$(g 's/pwm inverted bit-29 set: ok/pwm inverted bit-29 set: FAILED/')"
    arm low-duty-allowed red "$(g 's/backlight set: refused (< 10%.*)/backlight set: 0%/')"
    arm non-intel-write red "$(g 's/no Intel graphics at 00:02\.0; nothing written/50% written/')"
    arm hwscan-1916-missing red "$(g 's/intel-gfx drives it/missing, no driver in AfriSovera yet/')"
    arm unbound-driver red "$(g 's/0 without a match table/1 without a match table/')"
    arm gop-not-ok red "$(g '/^gop-display/d')"
    arm panic red "$(printf '%s\nKERNEL PANIC\n' "$GREEN")"
    arm empty red ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 13 ]
}

echo "== PC Universal Class Drivers Slice 5 Stage G1 (8086:1916 Intel HD Graphics 520) =="
if ! selftest; then echo "PC INTELGFX TEST FAILED (grader selftest); no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC INTELGFX SELFTEST ONLY; no measurement taken"; exit 0; }
awk '/asili::register\("intel-gfx"/{reg=NR} /cpu::sti\(\)/{sti=NR} END{exit !(reg && sti && reg < sti)}' kernel/src/pc/main.rs || {
    echo "PC INTELGFX TEST FAILED (intel-gfx must be registered before cpu::sti() in kernel/src/pc/main.rs)"
    exit 1
}

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC INTELGFX TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC INTELGFX TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"

REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""; VARS=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu; do
    if [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && [ -r "$d/edk2-i386-vars.fd" ]; then
        OVMF="$d/edk2-x86_64-code.fd"; VARS="$d/edk2-i386-vars.fd"; fi
done
for f in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd; do
    if [ -z "$OVMF" ] && [ -r "$f" ] && [ -r "${f/CODE/VARS}" ]; then OVMF="$f"; VARS="${f/CODE/VARS}"; fi
done
[ -n "$OVMF" ] || { echo "PC INTELGFX TEST FAILED (harness: no x86-64 UEFI firmware with VARS)"; exit 1; }

W="$(mktemp -d "$T/pc-intelgfx.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"

echo "  --- boot: q35 with standard VGA (1234:1111); gfx, gfx selftest, backlight set refusals, hwscan, devices ---"
"$REALQ" -M q35 -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$(winpath "$OVMF")" \
    -drive "if=pflash,format=raw,unit=1,file=$(winpath "$W/vars.fd")" \
    -drive "format=raw,file=fat:rw:$(winpath "$W/stick")" \
    -serial "tcp:127.0.0.1:5650,server,nowait" -qmp "tcp:127.0.0.1:5651,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 5650 5651 "$W/shot.png" \
    gfx "gfx selftest" "backlight set 0" "backlight set 5" "backlight set 50" \
    'hwscan PCI\VEN_8086&DEV_1916' "hwscan drivers" devices > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^gfx|^backlight set|^hwscan|^  driver|^gop-display|^intel-gfx|^afrisovera>' | sed 's/^/  | /'

echo "  --- grading ---"
if grade "$W/boot.log"; then
    rm -rf "$W"
    echo "PC INTELGFX TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC INTELGFX TEST FAILED"
exit 1
