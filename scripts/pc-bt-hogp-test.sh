#!/usr/bin/env bash
# Bluetooth slice 1a (UNIVERSAL_CLASS_DRIVERS_PLAN.md, ARCHITECT_REVIEWS 26 Nov 2026):
# BLE ACL bulk endpoints (0x82/0x02), dynamic controller ACL credits (5 vs 8), L2CAP framing
# (0x0004 ATT, 0x0005 LE Sig, 0x0006 SMP reject), ATT/GATT HOGP mouse discovery (0x1812),
# relative move/click/wheel parity, masked-prefix ambiguity refusal, 5 s cycle deadline + 0x200e
# cancel settlement, encrypted-mouse refusal, hot-unplug forget/gone, and zero raw BD_ADDR leak.
#   scripts/pc-bt-hogp-test.sh              # grader selftest, then QEMU boots A, B, C
#   scripts/pc-bt-hogp-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" 2> /dev/null | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

check_no_raw_addr() {
    local S="$1" tag="$2"
    grep -aqE '11:22:33:44:55:66|66:55:44:33:22:11|44:55:66|12:35:aa:22:aa|22:aa:01|22:aa:02|01:aa:22|02:aa:22|c0:b0:a0:03:02:01' <<< "$S" &&
        _f "$tag: raw BD_ADDR leaked"
}

gradeA() { # gradeA <serial> <qemu stderr>
    local fail=0 S Q ups
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"; Q="$(clean "$2")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^\[xhci\] port [0-9]+: Bluetooth controller 46f4:af02 ' || _f "A: Bluetooth controller missing"
    has '^\[xhci\] bt: ACL bulk IN 2 / OUT 2 ready$' || _f "A: ACL bulk endpoints not configured"
    has '^bt: address 11:22:33:--:--:-- .* ACL 1021 bytes x 5;' || _f "A: dynamic ACL credit count (5) not shown"
    has '^bt connect: ambiguous prefix \(2 scanned devices match\); pick the scan index:$' ||
        _f "A: ambiguous masked prefix 12:35:aa was not refused"
    has '^bt: LE connected to 12:35:aa:--:--:-- \(handle 0x0040, ACL 1021 bytes x 5 credits\)$' ||
        _f "A: LE connection to mouse index 2 did not establish"
    has '^bt: HOGP mouse ready \(report id 1, 3 buttons, x 8 bits, y 8 bits, wheel\)$' ||
        _f "A: HOGP mouse discovery failed"
    ups="$(printf '%s\n' "$S" | grep -aoE '^\[con\] scrollback: [0-9]+ lines up' | awk '{print $3}' | tr '\n' ' ')"
    [ "$ups" = "3 6 9 6 " ] || _f "A: HOGP wheel did not scroll 3 6 9 6 lines: '$ups'"
    has '^bt acl: [0-9]+ tx, [0-9]+ rx packets, [0-9]+ L2CAP SDUs \([1-9][0-9]* dropped, [0-9]+ stray ATT\), 5/5 credits; HOGP: [1-9][0-9]* reports, 4 wheel notches, pointer at 420,300, buttons 000, 1 clicks$' ||
        _f "A: bt acl/HOGP stats mismatch: $(grep -aE '^bt acl:' <<< "$S" | tail -1)"
    has '^bt: disconnected$' || _f "A: bt disconnect failed"
    has '\[xhci\] port [0-9]+: device unplugged$' || _f "A: hot-unplug of BT controller not seen"
    has '^bt: no Bluetooth controller \(USB class E0/01/01\) was found;' ||
        _f "A: bt::gone() did not clear controller state after unplug"
    grep -aqx 'usb-hci-test: le sig rsp 0x13 status 0x0000' <<< "$Q" ||
        _f "A: LE Signaling Conn Param Update was not answered cleanly"
    grep -aqx 'usb-hci-test: smp reject 0x05 0x05' <<< "$Q" ||
        _f "A: unsolicited SMP Pairing Request was not rejected with [0x05, 0x05]"
    grep -aqx 'usb-hci-test: att cfm 0x1e' <<< "$Q" ||
        _f "A: peer 0x1D Indication was not confirmed with 0x1E"
    grep -aqx 'usb-hci-test: att err 0x08 0x06' <<< "$Q" ||
        _f "A: peer 0x08 Read By Type Req was not answered with Request Not Supported (0x06)"
    check_no_raw_addr "$S" A
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "A: kernel panicked"
    return "$fail"
}

gradeB() { # gradeB <serial> <qemu stderr>
    local fail=0 S Q
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"; Q="$(clean "$2")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^bt connect: timed out in 5 s \(cancelling 0x200e\)$' || _f "B: LE Connect did not time out in 5 s"
    grep -aqx 'usb-hci-test: LE create connection cancelled (0x200e)' <<< "$Q" ||
        _f "B: 0x200e HCI_LE_Create_Connection_Cancel was not sent"
    has '^bt: address 11:22:33:--:--:-- .* ACL 1021 bytes x 8;' || _f "B: bt unusable after 0x200e cancel"
    check_no_raw_addr "$S" B
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "B: kernel panicked"
    return "$fail"
}

gradeC() { # gradeC <serial> <qemu stderr>
    local fail=0 S
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^bt: this BLE mouse requires encrypted pairing, awaiting BT Slice 1b$' ||
        _f "C: Insufficient Encryption (0x0F) diagnostic missing"
    has '^bt acl: [0-9]+ tx, [0-9]+ rx packets, ' || _f "C: bt stats unusable after encrypted refusal"
    check_no_raw_addr "$S" C
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "C: kernel panicked"
    return "$fail"
}

gradeD() { # gradeD <serial> <qemu stderr>: handle 0x0000 + composite report IDs + interleaved peer ATT
    local fail=0 S Q
    _f() { echo "  FAIL: $*"; fail=1; }
    S="$(clean "$1")"; Q="$(clean "$2")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^bt: LE connected to 12:35:aa:--:--:-- \(handle 0x0000, ACL 1021 bytes x 8 credits\)$' ||
        _f "D: valid BLE connection handle 0x0000 did not connect"
    has '^bt: HOGP mouse ready \(report id 1, 3 buttons, x 8 bits, y 8 bits, wheel\)$' ||
        _f "D: composite HOGP mouse discovery failed"
    has '^bt: link handle 0x0000 to 12:35:aa:--:--:--, HOGP ready$' ||
        _f "D: bt status did not report active link handle 0x0000"
    has '^bt acl: [0-9]+ tx, [0-9]+ rx packets, [0-9]+ L2CAP SDUs \([1-9][0-9]* dropped, [0-9]+ stray ATT\), 8/8 credits; HOGP: [1-9][0-9]* reports, 4 wheel notches, pointer at 420,300, buttons 000, 1 clicks$' ||
        _f "D: composite bt acl/HOGP stats mismatch: $(grep -aE '^bt acl:' <<< "$S" | tail -1)"
    has '^bt: disconnected$' || _f "D: disconnect of handle 0x0000 failed"
    grep -aqx 'usb-hci-test: le disc 0x0000' <<< "$Q" ||
        _f "D: 0x0406 Disconnect was not issued for handle 0x0000"
    grep -aqx 'usb-hci-test: cccd write 0x0017' <<< "$Q" ||
        _f "D: mouse Input Report ID 1 CCCD (0x0017) was not enabled"
    grep -aqx 'usb-hci-test: cccd write 0x001b' <<< "$Q" &&
        _f "D: non-mouse Report ID 2 CCCD (0x001b) must not be enabled"
    grep -aqx 'usb-hci-test: att cfm 0x1e' <<< "$Q" ||
        _f "D: peer 0x1D Indication was not confirmed with 0x1E"
    grep -aqx 'usb-hci-test: att err 0x08 0x06' <<< "$Q" ||
        _f "D: peer 0x08 Read By Type Req was not answered with 0x06"
    check_no_raw_addr "$S" D
    has 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' && _f "D: kernel panicked"
    return "$fail"
}

GA="[xhci] port 5: Bluetooth controller 46f4:af02 (full speed), slot 1, events on endpoint 1; nothing is sent until \`bt\`
[xhci] bt: ACL bulk IN 2 / OUT 2 ready
afrisovera> bt
bt: controller 46f4:af02 (Intel 2), HCI 6 rev 0x1000, LMP 6 subversion 0x2209
bt: address 11:22:33:--:--:-- (the maker half; the rest is never shown), ACL 1021 bytes x 5; never discoverable or connectable
afrisovera> accel off
afrisovera> bt scan 2
bt scan: 4 device(s) seen; everything switched off again
afrisovera> bt connect 12:35:aa
bt connect: ambiguous prefix (2 scanned devices match); pick the scan index:
  [2] 12:35:aa:--:--:--  LE random  appearance 0x0003c2
  [3] 12:35:aa:--:--:--  LE random  appearance 0x0003c2
afrisovera> bt connect 2
bt: LE connected to 12:35:aa:--:--:-- (handle 0x0040, ACL 1021 bytes x 5 credits)
bt: HOGP mouse ready (report id 1, 3 buttons, x 8 bits, y 8 bits, wheel)
[con] scrollback: 3 lines up of 160 kept; top line: a
[con] scrollback: 6 lines up of 160 kept; top line: b
[con] scrollback: 9 lines up of 160 kept; top line: c
[con] scrollback: 6 lines up of 160 kept; top line: b
afrisovera> bt stats
bt stats: 30 events, 0 dropped (bad length 0), 0 unasked answers; last scan: 4 devices kept, 0 not kept (table full), 0 reports that did not fit
bt acl: 12 tx, 20 rx packets, 19 L2CAP SDUs (1 dropped, 0 stray ATT), 5/5 credits; HOGP: 9 reports, 4 wheel notches, pointer at 420,300, buttons 000, 1 clicks
afrisovera> bt disconnect
bt: disconnected
[xhci] port 5: device unplugged
afrisovera> bt
bt: no Bluetooth controller (USB class E0/01/01) was found; lsusb shows what is there"
QA="usb-hci-test: le sig rsp 0x13 status 0x0000
usb-hci-test: smp reject 0x05 0x05
usb-hci-test: att cfm 0x1e
usb-hci-test: att err 0x08 0x06"

GB="bt connect: timed out in 5 s (cancelling 0x200e)
bt: address 11:22:33:--:--:-- (the maker half; the rest is never shown), ACL 1021 bytes x 8; never discoverable or connectable"
QB="usb-hci-test: LE create connection cancelled (0x200e)"

GC="bt: this BLE mouse requires encrypted pairing, awaiting BT Slice 1b
bt acl: 4 tx, 4 rx packets, 4 L2CAP SDUs (0 dropped, 0 stray ATT), 8/8 credits; HOGP: 0 reports, 0 wheel notches, pointer at 320,240, buttons 000, 0 clicks"

GD="bt: LE connected to 12:35:aa:--:--:-- (handle 0x0000, ACL 1021 bytes x 8 credits)
bt: HOGP mouse ready (report id 1, 3 buttons, x 8 bits, y 8 bits, wheel)
bt: link handle 0x0000 to 12:35:aa:--:--:--, HOGP ready
bt acl: 15 tx, 24 rx packets, 23 L2CAP SDUs (1 dropped, 0 stray ATT), 8/8 credits; HOGP: 9 reports, 4 wheel notches, pointer at 420,300, buttons 000, 1 clicks
bt: disconnected"
QD="usb-hci-test: le disc 0x0000
usb-hci-test: cccd write 0x0017
usb-hci-test: att cfm 0x1e
usb-hci-test: att err 0x08 0x06"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-bt-hogp-selftest.XXXXXX")" || return 1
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
    arm A-hardcoded-8 red gradeA "$(printf '%s\n' "$GA" | sed 's/ACL 1021 bytes x 5;/ACL 1021 bytes x 8;/')" "$QA"
    arm A-ambiguous-allowed red gradeA "$(printf '%s\n' "$GA" | sed 's/ambiguous prefix.*/connecting anyway/')" "$QA"
    arm A-bad-pointer red gradeA "$(printf '%s\n' "$GA" | sed 's/pointer at 420,300/pointer at 320,240/')" "$QA"
    arm A-bad-wheel red gradeA "$(printf '%s\n' "$GA" | sed 's/scrollback: 9 lines/scrollback: 3 lines/')" "$QA"
    arm A-no-drop red gradeA "$(printf '%s\n' "$GA" | sed 's/1 dropped/0 dropped/')" "$QA"
    arm A-raw-addr-leak red gradeA "$(printf '%s\n12:35:aa:22:aa:01' "$GA")" "$QA"
    arm A-no-smp-reject red gradeA "$GA" "usb-hci-test: le sig rsp 0x13 status 0x0000"
    arm A-no-att-cfm red gradeA "$GA" "$(printf '%s\n' "$QA" | grep -v 'att cfm')"
    arm A-no-unplug red gradeA "$(printf '%s\n' "$GA" | grep -v 'device unplugged')" "$QA"
    arm B-green green gradeB "$GB" "$QB"
    arm B-no-0x200e red gradeB "$GB" ""
    arm C-green green gradeC "$GC" ""
    arm C-no-enc-msg red gradeC "$(printf '%s\n' "$GC" | grep -v 'Slice 1b')" ""
    arm D-green green gradeD "$GD" "$QD"
    arm D-no-handle0 red gradeD "$(printf '%s\n' "$GD" | sed 's/handle 0x0000/handle 0x0040/')" "$QD"
    arm D-wrong-cccd red gradeD "$GD" "$(printf '%s\nusb-hci-test: cccd write 0x001b' "$QD")"
    arm D-no-att-err red gradeD "$GD" "$(printf '%s\n' "$QD" | grep -v 'att err')"
    arm panic red gradeC "$(printf '%s\nKERNEL PANIC' "$GC")" ""
    arm empty red gradeA "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 21 ]
}

echo "== PC Bluetooth slice 1a (BLE ACL, L2CAP, ATT/GATT, HOGP mouse) =="
if ! selftest; then echo "PC BT HOGP TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC BT HOGP SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC BT HOGP TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
qemu-system-x86_64 -device help 2> /dev/null | grep -q usb-hci-test ||
    { echo "PC BT HOGP TEST FAILED (harness: this QEMU has no usb-hci-test)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC BT HOGP TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-bt-hogp.XXXXXX")"
fail=0

# Drive Boot A or Boot D with serial + QMP (Boot A also issues QMP device_del hot-unplug).
run_hogp_boot() {
    local name="$1" dev="$2" fn="$3" unplug="$4"
    qemu-system-aarch64 -M virt -m 256M -display none \
        -device qemu-xhci,id=xhci -device "usb-hci-test,id=bt0,bus=xhci.0,$dev" \
        -serial "tcp:127.0.0.1:5356,server,nowait" -qmp "tcp:127.0.0.1:5357,server,nowait" 2> "$W/$name.qemu" &
    local q=$!
    python3 - "$W/$name.log" "$unplug" << 'PY'
import json, socket, sys, time

def conn(port):
    dl = time.time() + 90
    while time.time() < dl:
        try: return socket.create_connection(("127.0.0.1", port), timeout=2)
        except OSError: time.sleep(0.1)
    raise SystemExit(f"port {port} did not open")

ser = conn(5356); ser.settimeout(0.4)
qmp = conn(5357); qf = qmp.makefile("rwb"); qf.readline()
qf.write(b'{"execute":"qmp_capabilities"}\n'); qf.flush(); qf.readline()
cap = bytearray()
do_unplug = sys.argv[2] == "1"

def read_until(pat, sec=45):
    dl = time.time() + sec
    start = len(cap)
    while time.time() < dl:
        try:
            b = ser.recv(4096)
            if b:
                cap.extend(b)
                if pat in cap[start:]: return True
        except socket.timeout:
            pass
    return False

def send(cmd, wait_sec=25):
    ser.sendall((cmd + "\n").encode())
    if not read_until(b"afrisovera> ", wait_sec):
        raise SystemExit(f"timeout on {cmd}")

try:
    if not read_until(b"afrisovera> ", 180):
        raise SystemExit("prompt never appeared")
    send("bt")
    send("accel off")
    send("bt scan 2", 30)
    if do_unplug:
        send("bt connect 12:35:aa")
    send("bt connect 2", 30)
    time.sleep(0.8)
    if not do_unplug:
        send("bt")
    send("bt stats")
    send("bt disconnect")
    if do_unplug:
        qf.write(b'{"execute":"device_del","arguments":{"id":"bt0"}}\n'); qf.flush(); qf.readline()
        read_until(b"device unplugged", 15)
        time.sleep(0.3)
        send("bt")
finally:
    open(sys.argv[1], "wb").write(bytes(cap))
PY
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    clean "$W/$name.log" | grep -aE '^\[xhci\]|^bt|^\[con\]|^  \[|PANIC' | sed "s/^/  $name| /"
    grep -a 'usb-hci-test' "$W/$name.qemu" | sed "s/^/  $name qemu| /"
    echo "  --- grading ($name) ---"
    "$fn" "$W/$name.log" "$W/$name.qemu" || fail=1
}

boot_demo() {
    local name="$1" dev="$2" fn="$3"
    shift 3
    qemu-system-aarch64 -M virt -m 256M -display none \
        -device qemu-xhci,id=xhci -device "usb-hci-test,bus=xhci.0,$dev" \
        -serial "tcp:127.0.0.1:5358,server,nowait" -qmp "tcp:127.0.0.1:5359,server,nowait" 2> "$W/$name.qemu" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py 5358 5359 "$W/$name.png" "$@" > "$W/$name.log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    clean "$W/$name.log" | grep -aE '^\[xhci\]|^bt|PANIC' | sed "s/^/  $name| /"
    grep -a 'usb-hci-test' "$W/$name.qemu" | sed "s/^/  $name qemu| /"
    echo "  --- grading ($name) ---"
    "$fn" "$W/$name.log" "$W/$name.qemu" || fail=1
}

run_hogp_boot A "fw=3,hogp=on,bad=on,acl_credits=5" gradeA 1
boot_demo B "fw=3,hogp=on,le_mute=on" gradeB "bt" "bt scan 2" "bt connect 2" "bt"
boot_demo C "fw=3,hogp=on,hogp_enc=on" gradeC "bt" "bt scan 2" "bt connect 2" "bt stats"
run_hogp_boot D "fw=3,hogp=on,bad=on,composite=on,le_handle=0" gradeD 0

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC BT HOGP TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC BT HOGP TEST FAILED"
exit 1
