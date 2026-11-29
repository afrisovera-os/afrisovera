#!/usr/bin/env bash
# arm-dial20: back-to-back dials from the ARM kernel's own TCP to one host (the architect, 22 Nov 2026, after one
# "no answer" on dira's redirect in a the cloud runner run that two reruns did not repeat). One boot of the ARM kernel with
# scripts/lib/dira-server.py on the host (10.0.2.2 through QEMU's user network):
#   20 x `dira text plain.txt` in a row: 20 dials, each closed before the next;
#   10 x `dira text redirect`: two dials each, the second right after the first closes (the hop that failed once).
# Graded: every one of the 30 answers is there (20 plain.txt and 10 about.html "200 OK" lines) and no "no answer".
# Even one failure is a TCP bug to fix (a port reused too soon, or a FIN still in flight); 30 of 30 says the one red
# was the network's. The counts and every failing line are printed either way.
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
PORT="${DIRA_PORT:-18741}"
PG=scripts/lib/dira-pages
G="http://10.0.2.2:$PORT"
echo "== arm-dial20: 30 back-to-back dials from the ARM kernel's TCP to one host =="
BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
[ -r "$BIN" ] || { echo "ARM DIAL20 TEST FAILED (harness: $BIN was not built)"; exit 1; }
W="$(mktemp -d "$T/arm-dial20.XXXXXX")"
$PY scripts/lib/dira-server.py "$PORT" "$PG" 2> "$W/server.log" &
SPID=$!
trap 'kill $SPID 2> /dev/null' EXIT
for _ in $(seq 50); do grep -q "on port" "$W/server.log" 2> /dev/null && break; sleep 0.1; done
grep -q "on port $PORT" "$W/server.log" || { echo "ARM DIAL20 TEST FAILED (harness: the page server did not start on $PORT)"; exit 1; }

STEPS=()
for _ in $(seq 20); do STEPS+=("dira text $G/plain.txt"); done
for _ in $(seq 10); do STEPS+=("dira text $G/redirect"); done
STEPS+=("mem")
qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
    -serial tcp:127.0.0.1:6080,server,nowait -qmp tcp:127.0.0.1:6081,server,nowait -kernel "$BIN" &
QPID=$!
timeout 600 $PY -u scripts/lib/cell-keys.py 6080 6081 "$W" "${STEPS[@]}" > "$W/arm.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null

S="$(tr -d '\r' < "$W/arm.log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//')"
fail=0
_f() { echo "  FAIL: $1"; fail=1; }
grep -aqE 'KERNEL PANIC|panicked' <<< "$S" && _f "the kernel panicked"
NP="$(grep -acE "^dira: $G/plain\.txt: 200 OK" <<< "$S")"
NR="$(grep -acE "^dira: $G/about\.html: 200 OK" <<< "$S")"
NA="$(grep -acE ': no answer$' <<< "$S")"
echo "  plain.txt answered $NP of 20; redirect -> about.html answered $NR of 10; \"no answer\" $NA"
grep -aE '^dira: .*: (no answer|bad answer)$' <<< "$S" | sed 's/^/  | /' | head -20
[ "$NP" -eq 20 ] || _f "plain.txt answered $NP of 20 back-to-back dials"
[ "$NR" -eq 10 ] || _f "the redirect's second dial answered $NR of 10"
[ "$NA" -eq 0 ] || _f "$NA dial(s) got no answer"
grep -aq "heap:" <<< "$S" || _f "the shell stopped answering"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "ARM DIAL20 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "ARM DIAL20 TEST FAILED"
exit 1
