#!/usr/bin/env bash
# pc-diag: `diag send` and `diag on` push this PC's field report to tools/report-receiver.py, on screen, and never
# listen (DIAG_REMOTE_PLAN.md, the architect's verdict of 21 Nov 2026: keep push, no listener).
#
# One boot of the PC kernel with an Intel e1000e on QEMU's user network; the real receiver listens on the host (no
# --once: it keeps every report). The guest types:
#   diag                                   -> the plain-words usage
#   echo wifi connect: joining 'SECRETNET' -> a network name in the console
#   echo passphrase for 'SECRETNET' (...)  -> a passphrase prompt in the console
#   diag send 10.0.2.2:<port>              -> one report WITHOUT the latest console
#   diag send 10.0.2.2:<port> full         -> one report WITH it
#   diag on 10.0.2.2:<port> every 5        -> a report every 5 s, then Ctrl+C after about 16 s
# Graded: at least 4 reports received; exactly one holds the latest console (the `full` one), every other says it was
# left out; SECRETNET is in none of them (the quoted name is stars, the prompt's line is replaced); the `full` one shows
# the starred name and the left-out prompt line; every report ends with its end line; the guest said ON, then OFF
# by Ctrl+C after at least 2 sends; the shell answers after.
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
echo "== pc-diag: diag send / diag on push the report (no listener), PC kernel =="
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    echo "PC DIAG TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-diag.XXXXXX")"
mkdir -p "$W/reports"
$PY tools/report-receiver.py --bind 127.0.0.1 --port 0 --timeout 60 --out "$W/reports" > "$W/receiver.log" 2>&1 &
RPID=$!
trap 'kill $RPID 2> /dev/null' EXIT
PORT=""
for _ in $(seq 1 40); do
    PORT="$(sed -n 's/.*listening on port \([0-9][0-9]*\)$/\1/p' "$W/receiver.log" 2> /dev/null | head -1)"
    [ -n "$PORT" ] && break
    sleep 0.25
done
[ -n "$PORT" ] || { echo "PC DIAG TEST FAILED (harness: the receiver never listened)"; exit 1; }
echo "  receiver on 127.0.0.1:$PORT (10.0.2.2:$PORT from the guest)"

qemu-system-aarch64 -M virt -m 256M -display none \
    -netdev user,id=n0 -device e1000e,netdev=n0 \
    -serial "tcp:127.0.0.1:6048,server,nowait" -qmp "tcp:127.0.0.1:6049,server,nowait" &
QPID=$!
timeout 280 $PY -u scripts/lib/cell-keys.py 6048 6049 "$W" \
    "diag" \
    "echo wifi connect: joining 'SECRETNET'" \
    "echo passphrase for 'SECRETNET' (it is not shown; Enter ends, Esc cancels):" \
    "diag send 8.8.8.8:$PORT" "diag on 1.2.3.4" "report 172.32.0.1" "diag send 192.169.1.1:$PORT" \
    "diag send 10.0.2.2:$PORT" \
    "diag send 10.0.2.2:$PORT full" \
    "&diag on 10.0.2.2:$PORT every 5" "@[diag] ON:" "~16" ":03" "=" \
    "mem" > "$W/serial.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
sleep 2
kill "$RPID" 2> /dev/null
wait "$RPID" 2> /dev/null

S="$(tr -d '\r' < "$W/serial.log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//')"
grep -aE '^\[diag\]|^\[report\]|^diag:|^report: NOT|PANIC' <<< "$S" | sed 's/^/  | /' | head -30
fail=0
_f() { echo "  FAIL: $1"; fail=1; }
grep -aqE 'KERNEL PANIC|panicked' <<< "$S" && _f "the kernel panicked"
grep -aqF "diag: send this PC's details to the team's main PC" <<< "$S" || _f "no usage for a bare diag"
grep -aqE '^\[diag\] ON: this PC.s details go to 10\.0\.2\.2:[0-9]+ every 5 s' <<< "$S" || _f "diag on did not say it was on"
N="$(sed -n 's/^\[diag\] OFF: stopped by Ctrl+C after \([0-9]*\) send(s), \([0-9]*\) received$/\1 \2/p' <<< "$S" | head -1)"
echo "  diag on: ${N:-never stopped} (sends, received)"
set -- $N
[ "${1:-0}" -ge 2 ] && [ "${2:-0}" -ge 2 ] || _f "diag on was not stopped by Ctrl+C after at least 2 received sends ($N)"
grep -aq "heap:" <<< "$S" || _f "the shell did not answer after"
# the architect's rule (22 Nov): private and link-local addresses only; 8.8.8.8, 1.2.3.4, 172.32.0.1 and 192.169.1.1 refused
NL="$(grep -acF "NOT SENT: reports go only to a PC on this local network" <<< "$S")"
[ "$NL" -eq 4 ] || _f "$NL of the 4 addresses off the local network were refused, not all 4"
grep -aqE '^\[report\] [0-9]+ bytes ready, sending to (8\.8\.8\.8|1\.2\.3\.4|172\.32\.0\.1|192\.169\.1\.1)' <<< "$S" && _f "a report went off the local network"
G="$($PY - "$W/reports" << 'EOF'
import os, sys
d = sys.argv[1]
files = sorted(f for f in os.listdir(d) if f.endswith(".txt"))
full = left = ended = leak = starred = prompt = 0
for f in files:
    b = open(os.path.join(d, f), "rb").read()
    if b"== latest console (" in b:
        full += 1
        starred += b"'*********'" in b
        prompt += b"[a passphrase prompt, left out]" in b
    if b"== latest console: left out" in b:
        left += 1
    ended += b"\n== end of report (" in b
    leak += b"SECRETNET" in b
print("reports %d full %d left %d ended %d leak %d starred %d prompt %d" % (len(files), full, left, ended, leak, starred, prompt))
EOF
)"
echo "  $G"
read -r _ R _ FULL _ LEFT _ END _ LEAK _ STAR _ PROMPT <<< "$G"
[ "${R:-0}" -ge 4 ] || _f "only ${R:-0} reports reached the receiver (want at least 4)"
[ "${FULL:-0}" -eq 1 ] || _f "${FULL:-0} reports held the latest console (only the full one may)"
[ "${LEFT:-0}" -eq $(( ${R:-0} - 1 )) ] || _f "not every other report said the latest console was left out"
[ "${END:-0}" -eq "${R:-0}" ] || _f "a report has no end line"
[ "${LEAK:-1}" -eq 0 ] || _f "a network name (SECRETNET) reached the receiver"
[ "${STAR:-0}" -eq 1 ] || _f "the full report does not show the starred name"
[ "${PROMPT:-0}" -eq 1 ] || _f "the full report does not show the passphrase prompt as left out"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC DIAG TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC DIAG TEST FAILED"
exit 1
