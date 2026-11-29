#!/usr/bin/env bash
# pc-c2: C2 step 0, the helpers every virtual-equals-physical site will go through (C2_UPPER_HALF_PLAN section 3, the
# architect's verdict of 22 Nov 2026). Three boots, -cpu max:
#   boot 1 (test rig flag): `c2check` prints one PASS line per case and "c2check: 13 of 13 PASS":
#     the kernel image's extent from __ImageBase and SizeOfImage; a pool frame (phys_of and virt_of are identity);
#     a static in the image (taken); a local on the kernel stack ("a kernel stack"); the heap arena ("the heap
#     arena"); low memory 0x1000 and a range past the image's end (refused); the trap stack ("a kernel stack", step
#     1a); a pool frame lent to the heap (refused while lent, taken after free, step 1a); a range that wraps past u64::MAX ("the
#     range wraps": the architect's fix of 22 Nov); mmio::map of a RAM frame (refused, with
#     its "[mmio] c2check: refused ... overlaps RAM" line). The boot's "[mmio] RAM runs noted" line counts at least one.
#   boot 2 (test rig flag): `c2probe` hands phys_of a kernel-stack address, as a driver bug would: the kernel stops
#     with "[mem] phys_of refused ... a kernel stack; asked from ..." in its PANIC line, in every build. It must
#     never print "NOT STOPPED".
#   boot 3 (no flag): `c2probe` refused by name; the shell goes on.
#   boot 4 (test rig flag): `c2probedma` (shell_pc.rs) hands mem::dma_of a stack address, as a driver bug would. The
#     stop line must name shell_pc.rs as the caller, never mem.rs: dma_of's #[track_caller] carries the driver's
#     file and line to the refusal (the architect's verdict on the NIC step, 22 Nov 2026).
# The grader's selftest feeds it a good set of logs and eight bad ones first.
#   scripts/pc-c2-test.sh              # grader selftest, then the build and the four boots
#   scripts/pc-c2-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <dir with check.log, probe.log, plain.log, dma.log>
    local fail=0 S P Q M
    _f() { echo "  FAIL: $*"; fail=1; }
    for f in check probe plain dma; do [ -r "$1/$f.log" ] || { echo "  FAIL: missing $f.log"; return 1; }; done
    S="$(clean "$1/check.log")"; P="$(clean "$1/probe.log")"; Q="$(clean "$1/plain.log")"; M="$(clean "$1/dma.log")"
    grep -aqE '\[mem\] phys_of refused 0x[0-9a-f]+ \(\+32 bytes\): a kernel stack; asked from [^ ]*shell_pc\.rs:[0-9]+' <<< "$M" ||
        _f "boot 4: dma_of's stop did not name shell_pc.rs as the caller"
    grep -aqE 'asked from [^ ]*mem\.rs:' <<< "$M" && _f "boot 4: the stop named mem.rs, not the driver-side caller (#[track_caller] lost)"
    grep -aqF 'NOT STOPPED' <<< "$M" && _f "boot 4: dma_of gave a stack address to the caller"
    grep -aqE '^\[mmio\] RAM runs noted for the register-mapping check: [1-9][0-9]*$' <<< "$S" || _f "boot 1: no RAM runs noted"
    grep -aqE '^\[mmio\] [0-9]+ more RAM runs than the list holds' <<< "$S" && _f "boot 1: the RAM list overflowed"
    local c
    for c in 'image 0x[0-9a-f]+\.\.0x[0-9a-f]+ \([0-9]+ KiB\)' \
             'a pool frame 0x[0-9a-f]+: phys_of and virt_of are identity' \
             'a static in the image 0x[0-9a-f]+: taken' \
             'a local on the kernel stack 0x[0-9a-f]+: Err\("a kernel stack"\)' \
             'the heap arena 0x[0-9a-f]+: Err\("the heap arena"\)' \
             'low memory 0x1000: Err\("outside the kernel image and the frame pool"\)' \
             'a range running past the image.s end: Err\(' \
             'the trap stack 0x[0-9a-f]+: Err\("a kernel stack"\)' \
             'the desk stack 0x[0-9a-f]+: Err\("a kernel stack"\)' \
             'the net stack 0x[0-9a-f]+: Err\("a kernel stack"\)' \
             'a frame lent to the heap 0x[0-9a-f]+: Err\("a frame lent to the heap"\), after free Ok\(' \
             'a range that wraps past the top 0xfffffffffffffff7: Err\("the range wraps"\)' \
             'mmio::map of RAM at 0x[0-9a-f]+: refused'; do
        grep -aqE "^PASS $c" <<< "$S" || _f "boot 1: no PASS line for: $c"
    done
    grep -aqE '^FAIL ' <<< "$S" && _f "boot 1: $(grep -m1 -aE '^FAIL ' <<< "$S")"
    grep -aqE '^c2check: 13 of 13 PASS$' <<< "$S" || _f "boot 1: no 'c2check: 13 of 13 PASS'"
    grep -aqE '^\[mmio\] c2check: refused 0x[0-9a-f]+ \(\+0x1000\): it overlaps RAM 0x[0-9a-f]+\.\.0x[0-9a-f]+$' <<< "$S" ||
        _f "boot 1: no named refusal line from mmio::map"
    grep -aqE 'PANIC|panicked' <<< "$S" && _f "boot 1: the kernel stopped"
    grep -aqE '\[mem\] phys_of refused 0x[0-9a-f]+ \(\+32 bytes\): a kernel stack; asked from [^ ]*mem\.rs:[0-9]+' <<< "$P" ||
        _f "boot 2: phys_of did not stop the kernel by name"
    grep -aqE '^\[pc\] PANIC' <<< "$P" || _f "boot 2: no PANIC line"
    grep -aqF 'NOT STOPPED' <<< "$P" && _f "boot 2: phys_of gave a stack address to the caller"
    grep -aqF '[mem] c2probe refused: only the test rig' <<< "$Q" || _f "boot 3: c2probe ran without the test rig's flag"
    grep -aq 'heap:' <<< "$Q" || _f "boot 3: the shell stopped answering"
    return $fail
}

GOOD_CHECK='[mmio] RAM runs noted for the register-mapping check: 6
[pc] MANSA-PC BOOT OK
afrisovera> c2check
c2check: the C2 step 0 helpers (identity, with phys_of'"'"'s check and mmio::map'"'"'s RAM refusal)
  PASS image 0x6a3e000..0x9c8f000 (51524 KiB)
  PASS a pool frame 0x6b5e000: phys_of and virt_of are identity
  PASS a static in the image 0x6c01a40: taken
  PASS a local on the kernel stack 0x9a1fe88: Err("a kernel stack")
  PASS the heap arena 0x6e00040: Err("the heap arena")
  PASS low memory 0x1000: Err("outside the kernel image and the frame pool")
  PASS a range running past the image'"'"'s end: Err("outside the kernel image and the frame pool")
  PASS the trap stack 0x9b40100: Err("a kernel stack")
  PASS the desk stack 0x9b60100: Err("a kernel stack")
  PASS the net stack 0x9b80100: Err("a kernel stack")
  PASS a frame lent to the heap 0x6b5f000: Err("a frame lent to the heap"), after free Ok(112586816)
  PASS a range that wraps past the top 0xfffffffffffffff7: Err("the range wraps")
[mmio] c2check: refused 0x6b5e000 (+0x1000): it overlaps RAM 0x100000..0x7f00000
  PASS mmio::map of RAM at 0x6b5e000: refused
c2check: 13 of 13 PASS
afrisovera> mem
heap: 1048576 bytes'
GOOD_PROBE='[pc] MANSA-PC BOOT OK
afrisovera> c2probe
[pc] PANIC: panicked at kernel/src/pc/mem.rs:150:13:
[mem] phys_of refused 0x9a1fd60 (+32 bytes): a kernel stack; asked from kernel/src/pc/mem.rs:150'
GOOD_PLAIN='afrisovera> c2probe
[mem] c2probe refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may stop the kernel
afrisovera> mem
heap: 1048576 bytes'
GOOD_DMA='[pc] MANSA-PC BOOT OK
afrisovera> c2probedma
[pc] PANIC: panicked at kernel/src/pc/compat/shell_pc.rs:266:25:
[mem] phys_of refused 0x9a1fd40 (+32 bytes): a kernel stack; asked from kernel/src/pc/compat/shell_pc.rs:266'

selftest() {
    local D pass=0 bad=0 f
    D="$(mktemp -d "$T/pc-c2-selftest.XXXXXX")" || return 1
    mk() { mkdir -p "$D/$1"; printf '%s' "$GOOD_CHECK" > "$D/$1/check.log"; printf '%s' "$GOOD_PROBE" > "$D/$1/probe.log"; printf '%s' "$GOOD_PLAIN" > "$D/$1/plain.log"; printf '%s' "$GOOD_DMA" > "$D/$1/dma.log"; }
    mk good
    mk stackok; sed -i 's/  PASS a local on the kernel stack 0x9a1fe88: Err("a kernel stack")/  FAIL a local on the kernel stack 0x9a1fe88: Ok(161611400)/; s/13 of 13 PASS/12 of 13 PASS/' "$D/stackok/check.log"
    mk ramok; sed -i '/^\[mmio\] c2check: refused/d; s/  PASS mmio::map of RAM/  FAIL mmio::map of RAM/; s/13 of 13 PASS/12 of 13 PASS/' "$D/ramok/check.log"
    mk heapok; sed -i 's/  PASS a frame lent to the heap 0x6b5f000: Err("a frame lent to the heap")/  FAIL a frame lent to the heap 0x6b5f000: Ok(112586816)/; s/13 of 13 PASS/12 of 13 PASS/' "$D/heapok/check.log"
    mk wrapok; sed -i 's/  PASS a range that wraps past the top 0xfffffffffffffff7: Err("the range wraps")/  FAIL a range that wraps past the top 0xfffffffffffffff7: Ok(18446744073709551607)/; s/13 of 13 PASS/12 of 13 PASS/' "$D/wrapok/check.log"
    mk notstopped; printf '%s' 'afrisovera> c2probe
[mem] c2probe: phys_of gave 0x9a1fd60 for a stack address: NOT STOPPED' > "$D/notstopped/probe.log"
    mk norig; printf '%s' 'afrisovera> c2probe
[pc] PANIC: panicked at kernel/src/pc/mem.rs:150:13:' > "$D/norig/plain.log"
    mk noram; sed -i 's/check: 6$/check: 0/' "$D/noram/check.log"
    # the stop names mem.rs: dma_of lost its #[track_caller]
    mk dmamemrs; sed -i 's#asked from kernel/src/pc/compat/shell_pc.rs:266#asked from kernel/src/pc/mem.rs:89#' "$D/dmamemrs/dma.log"
    echo "  --- grader selftest (no QEMU) ---"
    if grade "$D/good" > /dev/null; then pass=$((pass + 1)); else echo "  FAIL selftest: the good logs were refused"; grade "$D/good"; bad=$((bad + 1)); fi
    for f in stackok ramok heapok wrapok notstopped norig noram dmamemrs; do
        if grade "$D/$f" > /dev/null; then echo "  FAIL selftest: the '$f' logs were accepted"; bad=$((bad + 1)); else pass=$((pass + 1)); fi
    done
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ $bad -eq 0 ]
}

echo "== pc-c2: C2 step 0, phys_of, virt_of and mmio::map, PC kernel =="
selftest || { echo "PC C2 TEST FAILED (the grader's selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC C2 SELFTEST ONLY; no QEMU run spent"
    exit 0
fi
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    echo "PC C2 TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-c2.XXXXXX")"
RIG=(-fw_cfg name=opt/afrisovera/test-grants,string=1)
boot() { # boot <log> <qemu args...> -- <steps...>; ports 6214/6215, no other suite's
    local log="$1"; shift
    local q=()
    while [ "$1" != "--" ]; do q+=("$1"); shift; done
    shift
    PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none "${q[@]}" \
        -serial "tcp:127.0.0.1:6214,server,nowait" -qmp "tcp:127.0.0.1:6215,server,nowait" &
    local qpid=$!
    timeout 150 $PY -u scripts/lib/cell-keys.py 6214 6215 "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}
boot "$W/check.log" "${RIG[@]}" -- "c2check" "mem"
boot "$W/probe.log" "${RIG[@]}" -- "&c2probe" "@phys_of refused" "~1"
boot "$W/plain.log" -- "c2probe" "mem"
boot "$W/dma.log" "${RIG[@]}" -- "&c2probedma" "@phys_of refused" "~1"
for f in check probe plain dma; do clean "$W/$f.log" | grep -aE '^\[mmio\]|^c2check|^(PASS|FAIL)|^\[mem\]|PANIC' | sed "s/^/  $f | /"; done
if grade "$W"; then
    rm -rf "$W"
    echo "PC C2 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC C2 TEST FAILED"
exit 1
