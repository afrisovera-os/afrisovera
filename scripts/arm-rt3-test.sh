#!/usr/bin/env bash
# arm-rt3: AFR-0001 7.6 calls 77 (random_fill) and 78 (time_now) for EL0 processes, ARM kernel; the ARM side of pc-rt3.
#
# `rt3test` (the test rig only) runs the EL0 program `rt3` (kernel/src/process.rs) with a RANDOM handle (0), a TIME
# handle (1) and a NET handle (2, the wrong kind for both). It prints, in order: random_fill of 32 bytes and the
# buffer's first 8 bytes (filled with 0xAA first), twice; random_fill with len 0 and 257 (E_INVAL), on the NET handle
# (E_PERM), on an empty slot (E_BADHANDLE), into its own code block (E_FAULT: not writable, refused before the source
# is asked); time_now, its seconds and its flags; time_now into the code block (E_FAULT) and on the NET handle (E_PERM).
#   boot a, a virtio-rng device (a strong source): both fills 0, the two buffers random (not 0xAA.., not 0, not
#     equal), the seconds within 150 s of the host's UTC read after the boot (the PL031 starts at the host's time),
#     flags 0; frames all back;
#   boot b, no virtio-rng (no strong source): both fills E_NOSOURCE (-12) and both buffers still 0xAA..: it fails
#     closed, never a weaker fill; the code block still E_FAULT (checked first); time_now as in a;
#   boot c, the rng with the clock started at 2020-01-01: flags bit 0 set (a clock not to be trusted for dates);
#   boot d, no test rig flag: rt3test refused.
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
echo "== arm-rt3: random_fill (77) and time_now (78) for EL0 processes, ARM kernel =="
BIN="target/aarch64-unknown-none/debug/mansa-kernel"
BL="$(mktemp)"
cargo build -p mansa-kernel > "$BL" 2>&1
tail -2 "$BL"
if [ ! -r "$BIN" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    echo "ARM RT3 TEST FAILED (harness: $BIN was not built)"
    exit 1
fi
W="$(mktemp -d "$T/arm-rt3.XXXXXX")"

boot() { # boot <log> <extra qemu args...> -- <steps...>
    local log="$1"; shift
    local q=()
    while [ "$1" != "--" ]; do q+=("$1"); shift; done
    shift
    qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
        -global virtio-mmio.force-legacy=false -device ramfb -display none "${q[@]}" \
        -serial "tcp:127.0.0.1:6078,server,nowait" -qmp "tcp:127.0.0.1:6079,server,nowait" -kernel "$BIN" &
    local qpid=$!
    timeout 150 $PY -u scripts/lib/cell-keys.py 6078 6079 "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}
RIG=(-fw_cfg name=opt/afrisovera/test-grants,string=1)
boot "$W/a.log" "${RIG[@]}" -device virtio-rng-device -- "rt3test" "mem"
HOST_A="$(date -u +%s)"
boot "$W/b.log" "${RIG[@]}" -- "rt3test" "mem"
boot "$W/c.log" "${RIG[@]}" -device virtio-rng-device -rtc base=2020-01-01T00:00:00 -- "rt3test" "mem"
boot "$W/d.log" -device virtio-rng-device -- "rt3test" "mem"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }
after() { awk '/^afrisovera> rt3test/{n=1} n' <<< "$1"; }
vals() { grep -aoE '\[P3 @EL0\] 0x[0-9a-f]+$' <<< "$1" | awk '{print $NF}'; }
E_PERM=0xffffffffffffffff; E_BADHANDLE=0xfffffffffffffffe; E_FAULT=0xfffffffffffffffc; E_INVAL=0xfffffffffffffffb
E_NOSOURCE=0xfffffffffffffff4; AA=0xaaaaaaaaaaaaaaaa
NAMES=("fill 1" "buffer 1" "fill 2" "buffer 2" "len 0" "len 257" "the NET handle" "an empty slot" "the code block"
    "time_now" "seconds" "flags" "time_now into the code block" "time_now on the NET handle")
for b in a b c d; do
    S="$(clean "$W/$b.log")"
    grep -aqE 'KERNEL PANIC|panicked' <<< "$S" && _f "boot $b: the kernel panicked"
    grep -aq "heap:" <<< "$S" || _f "boot $b: the shell stopped answering"
done
check() { # check <boot> <want...> (a "*" is graded apart)
    local b="$1"; shift
    local S; S="$(after "$(clean "$W/$b.log")")"
    mapfile -t GOT < <(vals "$S")
    echo "  boot $b printed: ${GOT[*]}"
    [ "${#GOT[@]}" -eq 14 ] || _f "boot $b printed ${#GOT[@]} results, wanted 14"
    local i=0
    for w in "$@"; do
        [ "$w" = "*" ] || [ "${GOT[$i]:-none}" = "$w" ] || _f "boot $b, ${NAMES[$i]}: got ${GOT[$i]:-none}, wanted $w"
        i=$((i + 1))
    done
}
check a 0x0 "*" 0x0 "*" $E_INVAL $E_INVAL $E_PERM $E_BADHANDLE $E_FAULT 0x0 "*" 0x0 $E_FAULT $E_PERM
B1="${GOT[1]:-}"; B2="${GOT[3]:-}"; SECS_A=$(( ${GOT[10]:-0} ))
for x in "$B1" "$B2"; do
    [ -n "$x" ] && [ "$x" != "$AA" ] && [ "$x" != "0x0" ] || _f "boot a: a random buffer reads $x (untouched or zero)"
done
[ "$B1" != "$B2" ] || _f "boot a: the two random buffers are equal ($B1)"
D=$(( HOST_A - SECS_A )); D=${D#-}
echo "  boot a: time_now $SECS_A, the host $HOST_A after the run (difference $D s)"
[ "$D" -le 150 ] || _f "boot a: time_now is $D s from the host's UTC"
grep -aqE '^\[rt3\] 1 ended; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$(clean "$W/a.log")" || _f "boot a: frames not all back"
check b $E_NOSOURCE $AA $E_NOSOURCE $AA $E_INVAL $E_INVAL $E_PERM $E_BADHANDLE $E_FAULT 0x0 "*" 0x0 $E_FAULT $E_PERM
check c 0x0 "*" 0x0 "*" $E_INVAL $E_INVAL $E_PERM $E_BADHANDLE $E_FAULT 0x0 "*" 0x1 $E_FAULT $E_PERM
SECS_C=$(( ${GOT[10]:-0} ))
echo "  boot c: time_now $SECS_C with the clock started at 2020-01-01 (1577836800)"
[ "$SECS_C" -ge 1577836800 ] && [ "$SECS_C" -lt 1577840400 ] || _f "boot c: time_now $SECS_C is not the 2020 clock"
grep -aqF "[rt3] refused: only the test rig" <<< "$(clean "$W/d.log")" || _f "boot d: rt3test ran without the test rig's flag"

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "ARM RT3 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "ARM RT3 TEST FAILED"
exit 1
