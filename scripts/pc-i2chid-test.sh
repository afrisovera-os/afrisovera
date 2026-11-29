#!/usr/bin/env bash
# Universal Class Drivers Slice 2 (UNIVERSAL_CLASS_DRIVERS_PLAN.md, ARCHITECT_REVIEWS 26 Nov 2026):
# PNP0C50 HID-over-I2C v1.0 Precision Touchpad (`lpss_i2c` + `i2c_hid` + `hidparse` PTP + read-only
# `aml` `_CRS`/`_DSM` + i8042 hardware drain during PS/2 suppression).
#
# Three QEMU q35 boots with `lpss-i2c-test` (8086:9d60) and custom ACPI SSDT (`-acpitable`):
#   Boot A: `hid_reg=0x0020,script=on` + valid `PNP0C50` SSDT (`_DSM` returns 0x0020, non-0x0001).
#           Verifies LPSS D0/reset/MMIO, `_DSM` evaluation, PTP palm rejection, 1-finger move (+100,+60
#           -> 420,300), clickpad click, 2-finger scrollback, `ps2_suppressed true` blocking duplicate
#           QMP PS/2 mouse deltas while still draining AUX bytes so PS/2 keyboard types `lsi2c`,
#           `lsps2`, `hwscan`, `devices` without wedging.
#   Boot B: `bad_desc=on` + hostile `_DSM` (attempting OperationRegion write) -> clean PS/2 fallback,
#           no kernel crash, QMP PS/2 mouse still moves cursor to 360,260.
#   Boot C: `nack_after=30` + valid `PNP0C50` SSDT -> runtime NACK backoff disables `i2c-hid`,
#           restores PS/2 mouse (`ps2_suppressed false`), and PS/2 mouse moves cursor to 360,260.
#
#   scripts/pc-i2chid-test.sh              # grader selftest, then QEMU boots A, B, C
#   scripts/pc-i2chid-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" 2> /dev/null | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

gradeA() { # gradeA <serial> <qemu stderr>
    local fail=0 S Q ups
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"; Q="$(clean "$2")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^\[lpss-i2c\] [1-9][0-9]* Serial IO DesignWare I2C controller\(s\) ready$' ||
        _f "A: LPSS I2C controller not initialized"
    has '^\[i2c-hid\] PNP0C50 on [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] addr 0x2c \(reg 0x0020, 46f4:af03, max_in 32\); PTP [1-9][0-9]* slots \(100x60 mm\)$' ||
        _f "A: PNP0C50 I2C-HID did not bind via _DSM reg 0x0020"
    has '^lsi2c selftest: 5 of 5 passed$' || _f "A: lsi2c selftest did not pass 5 of 5"
    ups="$(grep -aoE '^\[con\] scrollback: [0-9]+ lines up' <<< "$S" | awk '{print $3}' | tr '\n' ' ')"
    [ "$ups" = "3 6 9 12 " ] || _f "A: 2-finger scroll did not scroll 3 6 9 12 lines up: '$ups'"
    has '^i2c-hid: active \(46f4:af03 at 0x2c, reg 0x0020\); reads [0-9]+, reports [1-9][0-9]*, clicks [1-9][0-9]*, wheel 4, bad 0, errs 0/0, ps2_suppressed true$' ||
        _f "A: lsi2c status mismatch: $(grep -aE '^i2c-hid:' <<< "$S" | tail -1)"
    has '^i2c-hid: pointer at 420,300$' ||
        _f "A: pointer is not at 420,300 (duplicate PS/2 delta or palm leak): $(grep -aE '^i2c-hid: pointer' <<< "$S" | tail -1)"
    has '^ps2: aux suppressed by i2c-hid \([1-9][0-9]* byte\(s\) drained from i8042\)$' ||
        _f "A: PS/2 aux hardware drain counter missing during suppression"
    has '^ps2: i8042 keyboard, polled; [1-9][0-9]* scancodes read, [1-9][0-9]* keys typed$' ||
        _f "A: PS/2 keyboard wedged or failed to type under suppression"
    has '  pci [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] 8086:9d60 signal processing \(thermal\): driven by lpss-i2c' ||
        _f "A: hwscan did not report 8086:9d60 driven by lpss-i2c"
    has '  acpi PNP0C50 \(TPL1\): HID over I2C \(touchpad, touchscreen or keyboard\): driven by: i2c-hid$' ||
        _f "A: hwscan did not report PNP0C50 driven by i2c-hid"
    has '^hwscan: [1-9][0-9]* registered driver\(s\), 0 without a match table$' ||
        _f "A: hwscan found registered driver without a match table"
    has '^lpss-i2c +firmware' || _f "A: devices list missing lpss-i2c"
    has '^i2c-hid +input' || _f "A: devices list missing i2c-hid"
    grep -aqx 'lpss-i2c-test: input_mode 3' <<< "$Q" || _f "A: SET_REPORT PTP Input Mode 3 not sent"
    grep -aqx 'lpss-i2c-test: script done' <<< "$Q" || _f "A: test touchpad script did not finish"
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "A: kernel panicked"
    return "$fail"
}

gradeB() { # gradeB <serial> <qemu stderr>: hostile _DSM + bad descriptor -> clean PS/2 fallback
    local fail=0 S
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^\[i2c-hid\] PNP0C50 inactive \(.*\); keeping PS/2 fallback$' ||
        _f "B: hostile _DSM / bad descriptor did not fall back cleanly to PS/2"
    has '^i2c-hid: active ' && _f "B: i2c-hid must not become active on hostile _DSM or oversized descriptor"
    has '^ps2: pointer at 360,260$' ||
        _f "B: PS/2 mouse fallback did not move pointer to 360,260: $(grep -aE '^ps2: pointer' <<< "$S" | tail -1)"
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "B: kernel panicked"
    return "$fail"
}

gradeC() { # gradeC <serial> <qemu stderr>: runtime NACK backoff restores PS/2 fallback
    local fail=0 S Q
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"; Q="$(clean "$2")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^\[i2c-hid\] PNP0C50 on ' || _f "C: I2C-HID did not attach initially"
    has '^i2c-hid: disabled \(bus NACK fallback to PS/2\).*ps2_suppressed false$' ||
        _f "C: runtime NACK backoff did not disable i2c-hid and restore PS/2: $(grep -aE '^i2c-hid:' <<< "$S" | tail -1)"
    has '^ps2: pointer at 360,260$' ||
        _f "C: restored PS/2 mouse did not move pointer to 360,260: $(grep -aE '^ps2: pointer' <<< "$S" | tail -1)"
    grep -aqx 'lpss-i2c-test: nack abrt' <<< "$Q" || _f "C: NACK abort did not fire in QEMU rig"
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "C: kernel panicked"
    return "$fail"
}

GA="[lpss-i2c] 1 Serial IO DesignWare I2C controller(s) ready
[i2c-hid] PNP0C50 on 00:04.0 addr 0x2c (reg 0x0020, 46f4:af03, max_in 32); PTP 2 slots (100x60 mm)
[con] scrollback: 3 lines up of 160 kept; top line: a
[con] scrollback: 6 lines up of 160 kept; top line: b
[con] scrollback: 9 lines up of 160 kept; top line: c
[con] scrollback: 12 lines up of 160 kept; top line: d
afrisovera> lsi2c selftest
lsi2c selftest: 5 of 5 passed
afrisovera> lsi2c
i2c-hid: active (46f4:af03 at 0x2c, reg 0x0020); reads 120, reports 21, clicks 1, wheel 4, bad 0, errs 0/0, ps2_suppressed true
i2c-hid: pointer at 420,300
afrisovera> lsps2
ps2: i8042 keyboard, polled; 40 scancodes read, 18 keys typed
ps2: aux suppressed by i2c-hid (6 byte(s) drained from i8042)
afrisovera> hwscan
  pci 00:04.0 8086:9d60 signal processing (thermal): driven by lpss-i2c (Intel Sunrise Point-LP Serial IO I2C 0)
  acpi PNP0C50 (TPL1): HID over I2C (touchpad, touchscreen or keyboard): driven by: i2c-hid
hwscan: 14 registered driver(s), 0 without a match table
afrisovera> devices
lpss-i2c          firmware   0xfe000000    OK
i2c-hid           input      0x00000000    OK"
QA="lpss-i2c-test: input_mode 3
lpss-i2c-test: script done"

GB="[i2c-hid] PNP0C50 inactive (ACPI _DSM HIDDescAddress missing or requires unsafe AML); keeping PS/2 fallback
i2c-hid: inactive (ACPI _DSM HIDDescAddress missing or requires unsafe AML); ps2 fallback active
ps2: pointer at 360,260"

GC="[i2c-hid] PNP0C50 on 00:04.0 addr 0x2c (reg 0x0020, 46f4:af03, max_in 32); PTP 2 slots (100x60 mm)
i2c-hid: disabled (bus NACK fallback to PS/2) (46f4:af03 at 0x2c, reg 0x0020); reads 30, reports 0, clicks 0, wheel 0, bad 0, errs 20/20, ps2_suppressed false
ps2: pointer at 360,260"
QC="lpss-i2c-test: nack abrt"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-i2chid-selftest.XXXXXX")" || return 1
    arm() {
        local got
        printf '%s\n' "$4" > "$D/s"
        printf '%s\n' "${5:-}" > "$D/q"
        if "$3" "$D/s" "$D/q" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm A-green green gradeA "$GA" "$QA"
    arm A-crlf green gradeA "$(printf '%s\n' "$GA" | sed 's/$/\r/')" "$QA"
    arm A-hardcoded-reg1 red gradeA "$(sed 's/reg 0x0020/reg 0x0001/g' <<< "$GA")" "$QA"
    arm A-dup-ps2-move red gradeA "$(sed 's/pointer at 420,300/pointer at 470,350/' <<< "$GA")" "$QA"
    arm A-no-drain red gradeA "$(grep -v 'drained from i8042' <<< "$GA")" "$QA"
    arm A-no-scroll red gradeA "$(sed 's/12 lines/6 lines/' <<< "$GA")" "$QA"
    arm A-unbound-driver red gradeA "$(sed 's/0 without a match/1 without a match/' <<< "$GA")" "$QA"
    arm A-no-input-mode red gradeA "$GA" "lpss-i2c-test: script done"
    arm B-green green gradeB "$GB" ""
    arm B-active-on-bad red gradeB "$(printf '%s\ni2c-hid: active (46f4:af03 at 0x2c, reg 0x0020)\n' "$GB")" ""
    arm B-ps2-broken red gradeB "$(sed 's/360,260/320,240/' <<< "$GB")" ""
    arm C-green green gradeC "$GC" "$QC"
    arm C-still-suppressed red gradeC "$(sed 's/ps2_suppressed false/ps2_suppressed true/' <<< "$GC")" "$QC"
    arm C-no-nack red gradeC "$GC" ""
    arm panic red gradeB "$(printf '%s\nKERNEL PANIC' "$GB")" ""
    arm empty red gradeA "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 16 ]
}

echo "== PC Universal Class Drivers Slice 2 (PNP0C50 I2C-HID Precision Touchpad) =="
if ! selftest; then echo "PC I2CHID TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC I2CHID SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC I2CHID TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
qemu-system-x86_64 -device help 2> /dev/null | grep -q lpss-i2c-test ||
    { echo "PC I2CHID TEST FAILED (harness: this QEMU has no lpss-i2c-test)"; exit 1; }

PY=python3; command -v python3 > /dev/null || PY=python
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC I2CHID TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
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
[ -n "$OVMF" ] || { echo "PC I2CHID TEST FAILED (harness: no x86-64 UEFI firmware with VARS)"; exit 1; }

W="$(mktemp -d "$T/pc-i2chid.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"

# Build valid and hostile PNP0C50 ACPI SSDTs cleanly
"$PY" - "$W/ssdt-good.aml" "$W/ssdt-bad.aml" << 'PY'
import struct, sys

def pkg(op, body):
    c = len(body)
    if c + 1 < 64:
        return op + bytes([c + 1]) + body
    l = c + 2
    return op + bytes([0x40 | (l & 0x0F), l >> 4]) + body

def acpi_table(aml_body):
    tot = 36 + len(aml_body)
    hdr = bytearray(b"SSDT" + struct.pack("<IBB", tot, 2, 0) + b"AFRISO" + b"I2CHID01" + struct.pack("<I", 1) + b"AFRI" + struct.pack("<I", 1))
    tbl = hdr + aml_body
    tbl[9] = (-sum(tbl)) & 0xFF
    return bytes(tbl)

# I2cSerialBusV2 (addr=0x2c, 400kHz, "\\_SB_.I2C0") + GpioInt(21)
src = b"\\_SB_.I2C0\x00"
i2c_pay = struct.pack("<BBBBHBHIH", 1, 0, 1, 0, 0, 1, 6, 400000, 0x002C) + src
i2c_desc = b"\x8E" + struct.pack("<H", len(i2c_pay)) + i2c_pay
gpio_pay = struct.pack("<BBHHBHHHBHHHH", 1, 0, 0, 3, 0, 0, 0, 23, 0, 25, 0, 0, 0x15)[:20] + b"\x15\x00\x00"
gpio_desc = b"\x8C" + struct.pack("<H", len(gpio_pay)) + gpio_pay
res = i2c_desc + gpio_desc + b"\x79\x00"
crs_buf = pkg(b"\x11", bytes([0x0A, len(res)]) + res)

uuid = bytes([0xF7, 0xF6, 0xDF, 0x3C, 0x67, 0x42, 0x55, 0x45, 0xAD, 0x05, 0xB3, 0x0A, 0x3D, 0x89, 0x38, 0xDE])
uuid_buf = pkg(b"\x11", bytes([0x0A, 16]) + uuid)
if_blk = pkg(b"\xA0", b"\x93\x68" + uuid_buf + b"\xA4\x0B\x20\x00")
dsm_good = pkg(b"\x14", b"_DSM\x04" + if_blk + b"\xA4\x00")

tpl_good = pkg(b"\x5B\x82",
    b"TPL1" +
    b"\x08_HID\x0DPNP0C50\x00" +
    b"\x08_STA\x0A\x0F" +
    b"\x08_CRS" + crs_buf +
    dsm_good
)
i2c0_good = pkg(b"\x5B\x82", b"I2C0\x08_HID\x0DINT3442\x00" + tpl_good)
scope_good = pkg(b"\x10", b"\\_SB_" + i2c0_good)
open(sys.argv[1], "wb").write(acpi_table(scope_good))

# Hostile _DSM attempting Store(1, \_SB_.ECST)
dsm_bad = pkg(b"\x14", b"_DSM\x04\x70\x01\\\x2E_SB_ECST\xA4\x0B\x20\x00")
tpl_bad = pkg(b"\x5B\x82",
    b"TPL1" +
    b"\x08_HID\x0DPNP0C50\x00" +
    b"\x08_STA\x0A\x0F" +
    b"\x08_CRS" + crs_buf +
    dsm_bad
)
i2c0_bad = pkg(b"\x5B\x82", b"I2C0\x08_HID\x0DINT3442\x00" + tpl_bad)
scope_bad = pkg(b"\x10", b"\\_SB_" + i2c0_bad)
open(sys.argv[2], "wb").write(acpi_table(scope_bad))
PY

stop_qemu() {
    local pid="$1"
    kill "$pid" 2> /dev/null || true
    for _ in 1 2 3 4 5; do
        kill -0 "$pid" 2> /dev/null || break
        sleep 0.2
    done
    if kill -0 "$pid" 2> /dev/null; then
        kill -KILL "$pid" 2> /dev/null || true
    fi
    wait "$pid" 2> /dev/null || true
}

run_boot() {
    local name="$1" dev="$2" ssdt="$3" mode="$4"
    cp "$VARS" "$W/$name-vars.fd"
    "$REALQ" -M q35 -m 256M -display none -nic none \
        -drive "if=pflash,format=raw,unit=0,readonly=on,file=$(winpath "$OVMF")" \
        -drive "if=pflash,format=raw,unit=1,file=$(winpath "$W/$name-vars.fd")" \
        -drive "format=raw,file=fat:rw:$(winpath "$W/stick")" \
        -acpitable "file=$(winpath "$ssdt")" \
        -device "$dev" \
        -serial "tcp:127.0.0.1:5570,server,nowait" -qmp "tcp:127.0.0.1:5571,server,nowait" 2> "$W/$name.qemu" &
    local q=$!
    "$PY" - "$W/$name.log" "$W/$name.qemu" "$mode" << 'PY'
import json, socket, sys, time

def conn(port):
    dl = time.time() + 120
    while time.time() < dl:
        try: return socket.create_connection(("127.0.0.1", port), timeout=2)
        except OSError: time.sleep(0.1)
    raise SystemExit(f"port {port} did not open")

ser = conn(5570); ser.settimeout(0.4)
qmp = conn(5571); qf = qmp.makefile("rwb"); qf.readline()
qf.write(b'{"execute":"qmp_capabilities"}\n'); qf.flush(); qf.readline()
cap = bytearray()

def read_until(pat, sec=60):
    dl = time.time() + sec
    start = len(cap)
    while time.time() < dl:
        try:
            b = ser.recv(4096)
            if b:
                cap.extend(b)
                if pat in cap[start:]:
                    return True
        except socket.timeout:
            pass
    return False

KEY = {
    ' ': 'spc', '-': 'minus', '=': 'equal', '.': 'dot', '/': 'slash', '\n': 'ret',
}
def qmp_type(cmd):
    for ch in cmd + '\n':
        k = KEY.get(ch, ch)
        qf.write((json.dumps({"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": k}]}}) + "\n").encode())
        qf.flush()
        qf.readline()
        time.sleep(0.02)
    if not read_until(b"afrisovera> ", 30):
        raise SystemExit(f"timeout waiting prompt after {cmd}")

def qmp_mouse(dx, dy, clicks=0):
    # Slow steps so accel keeps 1:1
    for _ in range(5):
        qf.write((json.dumps({"execute": "input-send-event", "arguments": {"events": [
            {"type": "rel", "data": {"axis": "x", "value": dx // 5}},
            {"type": "rel", "data": {"axis": "y", "value": dy // 5}},
        ]}}) + "\n").encode())
        qf.flush(); qf.readline()
        time.sleep(0.12)
    for _ in range(clicks):
        for down in (True, False):
            qf.write((json.dumps({"execute": "input-send-event", "arguments": {"events": [
                {"type": "btn", "data": {"down": down, "button": "left"}}
            ]}}) + "\n").encode())
            qf.flush(); qf.readline()
            time.sleep(0.05)

mode = sys.argv[3]
try:
    if not read_until(b"afrisovera> ", 180):
        raise SystemExit("prompt never appeared")
    if mode == "A":
        # Wait for scripted I2C-HID touch sequence to finish (checking QEMU stderr)
        dl = time.time() + 30
        while time.time() < dl:
            if b"lpss-i2c-test: script done" in open(sys.argv[2], "rb").read():
                break
            time.sleep(0.2)
        # Send PS/2 mouse events WHILE i2c-hid is suppressing PS/2: must be drained, NOT move cursor!
        qmp_mouse(50, 50, clicks=1)
        time.sleep(0.3)
        qmp_type("lsi2c selftest")
        qmp_type("lsi2c")
        qmp_type("lsps2")
        qmp_type("hwscan")
        qmp_type("devices")
    elif mode == "B":
        qmp_mouse(40, 20, clicks=0)
        time.sleep(0.2)
        qmp_type("lsi2c")
        qmp_type("lsps2")
    elif mode == "C":
        dl = time.time() + 30
        while time.time() < dl:
            if b"lpss-i2c-test: nack abrt" in open(sys.argv[2], "rb").read():
                break
            time.sleep(0.2)
        time.sleep(0.6) # allow 20 NACK ticks (~200 ms) to trigger fallback
        qmp_mouse(40, 20, clicks=0)
        time.sleep(0.2)
        qmp_type("lsi2c")
        qmp_type("lsps2")
finally:
    open(sys.argv[1], "wb").write(bytes(cap))
PY
    stop_qemu "$q"
    clean "$W/$name.log" | grep -aE '^\[lpss-i2c\]|^\[i2c-hid\]|^\[con\]|^lsi2c|^i2c-hid:|^ps2:|  pci .*8086:9d60|  acpi PNP0C50|PANIC' | sed "s/^/  $name| /"
    grep -a 'lpss-i2c-test' "$W/$name.qemu" | sed "s/^/  $name qemu| /"
}

fail=0
run_boot A "lpss-i2c-test,hid_reg=0x0020,script=on" "$W/ssdt-good.aml" A
echo "  --- grading (A) ---"
gradeA "$W/A.log" "$W/A.qemu" || fail=1

run_boot B "lpss-i2c-test,hid_reg=0x0020,bad_desc=on" "$W/ssdt-bad.aml" B
echo "  --- grading (B) ---"
gradeB "$W/B.log" "$W/B.qemu" || fail=1

run_boot C "lpss-i2c-test,hid_reg=0x0020,nack_after=30" "$W/ssdt-good.aml" C
echo "  --- grading (C) ---"
gradeC "$W/C.log" "$W/C.qemu" || fail=1

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC I2CHID TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC I2CHID TEST FAILED"
exit 1
