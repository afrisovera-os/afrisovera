#!/usr/bin/env bash
# pc-sleep-masked: a ring-3 SYS_SLEEP does not hold interrupts masked (the architect's finding of 22 Nov 2026,
# SLEEP_IRQ_PLAN.md). Before the fix, SYS_SLEEP spun on the TSC with interrupts off for up to 5 s, holding off the
# timer tick, the USB, network and keyboard polls and the serial line.
#
# `sleepgap` runs a ring-3 program that asks SYS_SLEEP for 1000 ms and prints the run's length and the longest gap
# between two boot-core timer ticks meanwhile (kernel/src/pc/cpu.rs tick_gap_*: a long gap is a masked stretch).
# Graded: the program slept 1000 ms (the kernel's own "slept" line, within 20 ms), the run ended cleanly, and the
# longest gap between ticks is at most 20 ms (the masked-time rule; ticks are about 10 ms apart). The control is the
# old code (the fix undone): the gap is then about 1000 ms and this suite must fail.
#   scripts/pc-sleep-masked-test.sh
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
echo "== pc-sleep-masked: a ring-3 sleep keeps interrupts open, PC kernel =="
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC SLEEP MASKED TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-sleep-masked.XXXXXX")"
qemu-system-aarch64 -M virt -m 256M -display none \
    -serial "tcp:127.0.0.1:5998,server,nowait" -qmp "tcp:127.0.0.1:5999,server,nowait" &
QPID=$!
$PY scripts/lib/cell-keys.py 5998 5999 "$W" "sleepgap" "mem" > "$W/serial.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
S="$(tr -d '\r' < "$W/serial.log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//')"
V="$(awk '/^afrisovera> sleepgap/{k=1; next} k' <<< "$S")"
grep -aE '^\[P[0-9]+ @EL0\] slept|^\[sleep\]' <<< "$V" | sed 's/^/  | /'

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
grep -aqE 'KERNEL PANIC|panicked' <<< "$S" && _f "the kernel panicked"
SLEPT="$(grep -aoE '^\[P[0-9]+ @EL0\] slept [0-9]+ms \(asked 1000ms\)$' <<< "$V" | grep -oE 'slept [0-9]+' | grep -oE '[0-9]+' | head -1)"
if [ -z "$SLEPT" ]; then
    _f "no '[P<n> @EL0] slept <ms>ms (asked 1000ms)' line"
elif [ "$SLEPT" -lt 1000 ] || [ "$SLEPT" -gt 1020 ]; then
    _f "the program slept $SLEPT ms, not 1000 to 1020"
fi
LINE="$(grep -aE '^\[sleep\] P[0-9]+ slept by SYS_SLEEP\(1000\); the run took [0-9]+ ms; the longest gap between ticks [0-9]+ us' <<< "$V" | head -1)"
if [ -z "$LINE" ]; then
    _f "no '[sleep] ...' line"
else
    grep -q 'did not exit cleanly' <<< "$LINE" && _f "the program did not exit cleanly"
    GAP="$(grep -oE 'between ticks [0-9]+' <<< "$LINE" | grep -oE '[0-9]+')"
    [ "$GAP" -le 20000 ] || _f "the longest gap between ticks was $GAP us (over 20 ms: interrupts were masked that long)"
    echo "  graded: slept ${SLEPT:-?} ms; the longest gap between ticks ${GAP} us"
fi
grep -aq "heap:" <<< "$S" || _f "the shell stopped answering"

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC SLEEP MASKED TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC SLEEP MASKED TEST FAILED"
exit 1
