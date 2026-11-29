#!/usr/bin/env bash
# pc-rt3: AFR-0001 7.6 calls 77 (random_fill) and 78 (time_now) for ring-3 processes, PC kernel.
#
# `rt3test` (the test rig only) runs the ring-3 program `rt3` (pc/proc.rs) with a RANDOM handle (0), a TIME handle
# (1) and a NET handle (2, the wrong kind for both). It prints, in order: random_fill of 32 bytes and the buffer's
# first 8 bytes (filled with 0xAA first), twice; random_fill with len 0 and 257 (E_INVAL), on the NET handle (E_PERM),
# on an empty slot (E_BADHANDLE), into its own read-only code page; time_now, its seconds and its flags; time_now
# into the code page (E_FAULT) and on the NET handle (E_PERM).
#   boot A, -cpu max (RDRAND: a strong source): both fills 0, the two buffers random (not 0xAA.., not 0, not equal),
#     the code page E_FAULT, the seconds at most 150 s before the host's UTC read after the boot (QEMU's clock
#     starts at the host's time; the boot and the run take under that), flags 0; frames all back;
#   boot B, -cpu qemu64 and no TPM (no strong source): every random_fill that reaches the source E_NOSOURCE (-12)
#     and both buffers still 0xAA..: it fails closed, never a weaker fill; time_now as in A;
#   boot C, -cpu max with the clock started at 2020-01-01: flags bit 0 set (a clock not to be trusted for dates);
#   boot D, no test rig flag: rt3test refused.
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
echo "== pc-rt3: random_fill (77) and time_now (78) for ring-3 processes, PC kernel =="
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    echo "PC RT3 TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-rt3.XXXXXX")"

boot() { # boot <log> <cpu> <extra qemu args...> -- <steps...>
    local log="$1" cpu="$2"; shift 2
    local q=()
    while [ "$1" != "--" ]; do q+=("$1"); shift; done
    shift
    PC_CPU="$cpu" qemu-system-aarch64 -M virt -m 256M -display none "${q[@]}" \
        -serial "tcp:127.0.0.1:6050,server,nowait" -qmp "tcp:127.0.0.1:6051,server,nowait" &
    local qpid=$!
    timeout 150 $PY -u scripts/lib/cell-keys.py 6050 6051 "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}
RIG=(-fw_cfg name=opt/afrisovera/test-grants,string=1)
boot "$W/a.log" max "${RIG[@]}" -- "rt3test" "mem"
HOST_A="$(date -u +%s)"
boot "$W/b.log" qemu64 "${RIG[@]}" -- "rt3test" "mem"
HOST_B="$(date -u +%s)"
boot "$W/c.log" max "${RIG[@]}" -rtc base=2020-01-01T00:00:00 -- "rt3test" "mem"
boot "$W/d.log" max -- "rt3test" "mem"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }
after() { awk '/^afrisovera> rt3test/{n=1} n' <<< "$1"; }
vals() { grep -aoE '^\[P[0-9]\] 0x[0-9a-f]+$' <<< "$1" | cut -d' ' -f2; }
E_PERM=0xffffffffffffffff; E_BADHANDLE=0xfffffffffffffffe; E_FAULT=0xfffffffffffffffc; E_INVAL=0xfffffffffffffffb
E_NOSOURCE=0xfffffffffffffff4; AA=0xaaaaaaaaaaaaaaaa
NAMES=("fill 1" "buffer 1" "fill 2" "buffer 2" "len 0" "len 257" "the NET handle" "an empty slot" "the code page"
    "time_now" "seconds" "flags" "time_now into the code page" "time_now on the NET handle")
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
check b $E_NOSOURCE $AA $E_NOSOURCE $AA $E_INVAL $E_INVAL $E_PERM $E_BADHANDLE $E_NOSOURCE 0x0 "*" 0x0 $E_FAULT $E_PERM
check c 0x0 "*" 0x0 "*" $E_INVAL $E_INVAL $E_PERM $E_BADHANDLE $E_FAULT 0x0 "*" 0x1 $E_FAULT $E_PERM
SECS_C=$(( ${GOT[10]:-0} ))
echo "  boot c: time_now $SECS_C with the clock started at 2020-01-01 (1577836800)"
[ "$SECS_C" -ge 1577836800 ] && [ "$SECS_C" -lt 1577840400 ] || _f "boot c: time_now $SECS_C is not the 2020 clock"
grep -aqF "[rt3] refused: only the test rig" <<< "$(clean "$W/d.log")" || _f "boot d: rt3test ran without the test rig's flag"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC RT3 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC RT3 TEST FAILED"
exit 1
