#!/usr/bin/env bash
# CDC-ECM frames that end on a bulk-OUT packet boundary (22 Nov 2026; the Wi-Fi engineer's find in os6 run
# 44991783485, pc-report's usb-ecm arm: the report stalled at byte 16384, a 128-byte frame).
#
# A bulk transfer ends only on a short packet (USB 2.0 specification 5.8.3). xhci.rs's net_send padded RNDIS
# messages that would end on a 64-byte boundary, but sent a plain CDC-ECM frame of 64*k bytes with no short packet
# after it, so the adapter never saw the frame end; QEMU's usb-net holds such a frame and joins it to the next one,
# and every resend of it was lost the same way. net_send now adds one pad byte after such a frame (Ethernet ignores
# a byte past the frame's own lengths), as it does for RNDIS.
#
# One boot with ONLY QEMU's usb-net (CDC-ECM, the 64-byte bulk-OUT packets of full speed) on user networking. Three
# `net tcp send` to a host peer, each payload sized so its one data frame is exactly (14 Ethernet + 20 IP + 20 TCP
# bytes of header, then the payload):
#   10 bytes  -> a  64-byte frame (one packet exactly);
#   74 bytes  -> a 128-byte frame (two packets exactly, the size the report stalled on);
#   11 bytes  -> a  65-byte frame (not on a boundary: the case that always worked, as a check of the harness).
# Larger boundary sizes (1,472 bytes) cannot be typed: the shell's line is 128 characters. Graded: the adapter is
# CDC-ECM; each payload reaches the peer exactly, in its own connection; the guest sees three round-trips; no panic.
#   scripts/pc-ecmzlp-test.sh              # grader selftest, then the QEMU boot
#   scripts/pc-ecmzlp-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
P64="ECM064-OK1"
P128="ECM128-$(printf 'B%.0s' $(seq 1 67))"
P65="ECM065-OK12"

grade() { # grade <serial> <peer log>
    local fail=0 S P n
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    P="$(cat "$2" 2> /dev/null)"
    grep -aqE '^\[xhci\] port [0-9]+: USB Ethernet adapter [0-9a-f]{4}:[0-9a-f]{4} \(CDC-ECM, [a-z]+ speed\)' <<< "$S" ||
        _f "the adapter was not set up as CDC-ECM (the path the fix is in)"
    grep -aqxF "peer received 10 bytes: $P64" <<< "$P" || _f "the 64-byte frame's payload did not reach the peer exactly"
    grep -aqxF "peer received 74 bytes: $P128" <<< "$P" || _f "the 128-byte frame's payload did not reach the peer exactly"
    grep -aqxF "peer received 11 bytes: $P65" <<< "$P" || _f "the 65-byte frame's payload did not reach the peer (harness check)"
    n="$(grep -ac '^\[net\] TCP data round-trip OK' <<< "$S")"
    [ "$n" = 3 ] || _f "the guest saw $n of 3 TCP round-trips"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S"; then _f "the kernel panicked"; fi
    return "$fail"
}

GREEN="[xhci] port 5: USB Ethernet adapter 0525:a4a2 (CDC-ECM, full speed), slot 1, MAC 52:54:00:12:34:56
[virtio] slot 0: virtio-net (id=1), emulated over the USB Ethernet adapter (CDC-ECM)
afrisovera> net tcp send 40000 $P64
[net] TCP data round-trip OK
afrisovera> net tcp send 40000 $P128
[net] TCP data round-trip OK
afrisovera> net tcp send 40000 $P65
[net] TCP data round-trip OK"
PEER_OK="peer received 10 bytes: $P64
peer received 74 bytes: $P128
peer received 11 bytes: $P65"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-ecmzlp-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expect> <serial text> <peer text>
        local got
        printf '%s\n' "$3" > "$D/s"; printf '%s\n' "$4" > "$D/p"
        if grade "$D/s" "$D/p" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm model green "$GREEN" "$PEER_OK"
    arm crlf green "$(printf '%s\n' "$GREEN" | sed 's/$/\r/')" "$PEER_OK"
    arm rndis-instead red "$(printf '%s\n' "$GREEN" | sed 's/(CDC-ECM, full speed)/(RNDIS, full speed)/')" "$PEER_OK"
    arm stall-128 red "$(printf '%s\n' "$GREEN" | sed '5,6d')" "$(printf '%s\n' "$PEER_OK" | grep -v '^peer received 74 ')"
    arm stall-64 red "$GREEN" "$(printf '%s\n' "$PEER_OK" | grep -v '^peer received 10 ')"
    arm joined-frames red "$GREEN" "$(printf '%s\n' "$PEER_OK" | sed 's/^peer received 74 bytes: .*/peer received 85 bytes: '"$P128$P65"'/')"
    arm two-round-trips red "$(printf '%s\n' "$GREEN" | sed '$d')" "$PEER_OK"
    arm harness-65-lost red "$GREEN" "$(printf '%s\n' "$PEER_OK" | grep -v '^peer received 11 ')"
    arm panic red "$(printf '%s\nKERNEL PANIC\n' "$GREEN")" "$PEER_OK"
    arm empty red "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 10 ]
}

echo "== PC USB Ethernet (CDC-ECM): frames that end on a packet boundary =="
if ! selftest; then echo "PC ECMZLP TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC ECMZLP SELFTEST ONLY: no measurement taken"; exit 0; }
[ "${#P64}" = 10 ] && [ "${#P128}" = 74 ] && [ "${#P65}" = 11 ] || { echo "PC ECMZLP TEST FAILED (harness: payload sizes)"; exit 1; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC ECMZLP TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC ECMZLP TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-ecmzlp.XXXXXX")"
PORTFILE="$W/port"
python3 - "$PORTFILE" > "$W/peer.log" 2>&1 <<'PY' &
import socket, sys, time
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0))
s.listen(3)
open(sys.argv[1], "w").write(str(s.getsockname()[1]))
for k in range(3):
    s.settimeout(240 if k == 0 else 60)
    try:
        c, a = s.accept()
    except socket.timeout:
        print("peer: NO CONNECTION %d" % (k + 1), flush=True)
        sys.exit(1)
    c.settimeout(30)
    data = b""
    try:
        data = c.recv(1024)
    except socket.timeout:
        pass
    print("peer received %d bytes: %s" % (len(data), data.decode("ascii", "replace")), flush=True)
    if data:
        c.sendall(b"AFRISOVERA-REPLY-OK " + str(len(data)).encode() + b"\n")
    time.sleep(1)
    c.close()
PY
PEER=$!
for _ in $(seq 1 40); do [ -s "$PORTFILE" ] && break; sleep 0.25; done
PORT="$(cat "$PORTFILE" 2> /dev/null)"
[ -n "$PORT" ] || { kill "$PEER" 2> /dev/null; echo "PC ECMZLP TEST FAILED (harness: the host peer never bound a port)"; exit 1; }
echo "  host peer on 127.0.0.1:$PORT (10.0.2.2:$PORT from the guest)"

qemu-system-aarch64 -M virt -m 256M -display none \
    -netdev user,id=n0 -device qemu-xhci,id=xhci -device usb-net,netdev=n0,bus=xhci.0 \
    -serial "tcp:127.0.0.1:4886,server,nowait" -qmp "tcp:127.0.0.1:4887,server,nowait" &
QPID=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py 4886 4887 "$W/shot.png" \
    "net tcp send $PORT $P64" "net tcp send $PORT $P128" "net tcp send $PORT $P65" > "$W/serial.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
kill "$PEER" 2> /dev/null
wait "$PEER" 2> /dev/null
tr -d '\r' < "$W/serial.log" | grep -aE 'USB Ethernet|^\[virtio\] slot|TCP data|^afrisovera> net' | sed 's/^/  | /'
sed 's/^/  peer| /' "$W/peer.log"

echo "  --- grading ---"
if grade "$W/serial.log" "$W/peer.log"; then
    rm -rf "$W"
    echo "PC ECMZLP TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC ECMZLP TEST FAILED"
exit 1
