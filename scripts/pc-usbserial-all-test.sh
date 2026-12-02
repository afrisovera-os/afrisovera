#!/usr/bin/env bash
# Wave 17 W17-C verification: Universal USB serial codecs (FTDI, CDC-ACM, CP210x, CH340, PL2303),
# RNDIS (0x02/0x02/0xFF) non-collision guard, and Intel AX211 (8087:0033) Bluetooth lookup.
#   scripts/pc-usbserial-all-test.sh              # grader selftest + QEMU boot
#   scripts/pc-usbserial-all-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY=python3; command -v python3 > /dev/null || PY=python

answer() { # answer <text> <command>
    C="afrisovera> $2" awk '$0 == ENVIRON["C"] {on = 1; next} /^afrisovera> / {on = 0} on' <<< "$1"
}

grade() { # grade <COM1 log> <cable log>
    local fail=0 C U
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing COM1 log"; return 1; }
    [ -r "$2" ] || { echo "  FAIL: missing cable log"; return 1; }
    C="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    U="$(tr -d '\r' < "$2" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    hc() { grep -aqE "$1" <<< "$C"; }
    hu() { grep -aqE "$1" <<< "$U"; }

    hc '^\[xhci\] port [0-9]+: USB serial cable 0403:6001 \(FTDI FT232R/FT232BM, full speed\)' || _f "FTDI cable not attached"
    hu '^\[usb-serial\] selftest: 7/7 PASS \(ax211_bt=true\)$' || _f "lsusb serialtest did not report 7/7 PASS with ax211_bt=true"
    grep -aqx 'hwscan: usb 10c4:ea60 is CP2102/CP210x: usb-serial drives it' <<< "$(answer "$U" 'hwscan USB\VID_10C4&PID_EA60')" ||
        _f "CP210x 10c4:ea60 not mapped to usb-serial"
    grep -aqx 'hwscan: usb 1a86:7523 is CH340: usb-serial drives it' <<< "$(answer "$U" 'hwscan USB\VID_1A86&PID_7523')" ||
        _f "CH340 1a86:7523 not mapped to usb-serial"
    grep -aqx 'hwscan: usb 067b:2303 is PL2303: usb-serial drives it' <<< "$(answer "$U" 'hwscan USB\VID_067B&PID_2303')" ||
        _f "PL2303 067b:2303 not mapped to usb-serial"
    grep -aqx 'hwscan: usb 8087:0033 is Intel AX211 Bluetooth: bt drives it' <<< "$(answer "$U" 'hwscan USB\VID_8087&PID_0033')" ||
        _f "AX211 8087:0033 not mapped to bt"
    grep -aqE '^KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$C"$'\n'"$U" && _f "kernel faulted"
    return "$fail"
}

GREEN_C='[xhci] port 5: USB serial cable 0403:6001 (FTDI FT232R/FT232BM, full speed), slot 1, 115200 baud 8N1, bulk IN 1 / OUT 2: the console is mirrored to it
[pc] MANSA-PC BOOT OK'
GREEN_U='afrisovera> lsusb serialtest
[usb-serial] selftest: 7/7 PASS (ax211_bt=true)
afrisovera> hwscan USB\VID_10C4&PID_EA60
hwscan: usb 10c4:ea60 is CP2102/CP210x: usb-serial drives it
afrisovera> hwscan USB\VID_1A86&PID_7523
hwscan: usb 1a86:7523 is CH340: usb-serial drives it
afrisovera> hwscan USB\VID_067B&PID_2303
hwscan: usb 067b:2303 is PL2303: usb-serial drives it
afrisovera> hwscan USB\VID_8087&PID_0033
hwscan: usb 8087:0033 is Intel AX211 Bluetooth: bt drives it
afrisovera> '

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-usbserial-all-selftest.XXXXXX")" || return 1
    arm() {
        local got
        printf '%s\n' "$3" > "$D/c"
        printf '%s\n' "$4" > "$D/u"
        if grade "$D/c" "$D/u" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got OK"
        else bad=$((bad+1)); echo "    arm $1: $got != $2"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GREEN_C" "$GREEN_U"
    arm no-selftest red "$GREEN_C" "$(grep -v '7/7 PASS' <<< "$GREEN_U")"
    arm no-ax211 red "$GREEN_C" "$(grep -v '8087:0033' <<< "$GREEN_U")"
    arm panic red "$GREEN_C" "$(printf '%s\nKERNEL PANIC' "$GREEN_U")"
    rm -rf "$D"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 4 ]
}

echo "== PC universal USB serial + AX211 BT (W17-C) =="
if ! selftest; then echo "PC USBSERIAL ALL TEST FAILED (grader selftest)"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC USBSERIAL ALL SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || { echo "PC USBSERIAL ALL TEST FAILED (missing qemu-system-x86_64)"; exit 1; }
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu; do
    [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && OVMF="$d/edk2-x86_64-code.fd"
done
for f in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd; do
    [ -z "$OVMF" ] && [ -r "$f" ] && OVMF="$f"
done
[ -n "$OVMF" ] || { echo "PC USBSERIAL ALL TEST FAILED (missing OVMF)"; exit 1; }

W="$(mktemp -d "$T/pc-usbserial-all.XXXXXX")"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"

"$REALQ" -M q35 -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$(winpath "$OVMF")" \
    -drive "format=raw,file=fat:rw:$(winpath "$W/stick")" \
    -device qemu-xhci,id=xhci -chardev "socket,id=cable,host=127.0.0.1,port=5636,server=on,wait=off" \
    -device usb-serial,bus=xhci.0,chardev=cable \
    -serial "tcp:127.0.0.1:5634,server,nowait" &
Q=$!
"$PY" scripts/lib/usb-serial-talk.py 5634 5636 "$W/com1.log" "$W/cable.log" \
    "lsusb serialtest" \
    'hwscan USB\VID_10C4&PID_EA60' \
    'hwscan USB\VID_1A86&PID_7523' \
    'hwscan USB\VID_067B&PID_2303' \
    'hwscan USB\VID_8087&PID_0033'
kill "$Q" 2> /dev/null || true
wait "$Q" 2> /dev/null || true

if grade "$W/com1.log" "$W/cable.log"; then
    rm -rf "$W"
    echo "PC USBSERIAL ALL TEST PASSED"
    exit 0
fi
echo "logs kept in $W"
echo "PC USBSERIAL ALL TEST FAILED"
exit 1
