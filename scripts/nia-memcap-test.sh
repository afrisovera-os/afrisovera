#!/usr/bin/env bash
# nia-memcap (claude/nia-memcap, NIA_MEMORY_CAP_PLAN.md, OS_REQUESTS item 12): the per-app memory cap, a custom
# section `afri.memory`. scripts/lib/memcap-wasm.py writes 11 small disk apps and what each must do; the suite boots
# them from a disk image and runs each with `nia NAME.wasm`. Graded per module:
#   cap    print(1), the TRAP "out of bounds memory access (past the app's afri.memory cap)" and the line "past the
#          app's memory cap of 8 KiB", and print(2) never runs (m1: a store at the cap; m9: a host call's buffer)
#   runs   print(1) and print(2), no TRAP (m1nocap, the control: the same code with no section; m10, the edges)
#   parse  the parse error, so the app never starts (two sections, off the 4 KiB grid, a long LEB, a data segment or
#          the stack pointer past the cap)
# The SDK engineer's app (scripts/lib/sdk-memstore.wasm, afrisovera-sdk strict-step2 94c96a7; the architect's Q2): a
# Nia Strict app whose only static is a zeroed Store<6000>, with the cap the kit computed from __heap_base (12 KiB).
#   store  memstore: "memory cap: 12 KiB", print(1), print(42) (the Store's last byte written and read back), print(2)
#   cap4   memstore4k, the same bytes with the cap rewritten to 4 KiB: the TRAP on the 4 KiB cap (its stack and Store
#          lie past 4 KiB), never print(42) or print(2)
# Then `mem`: the shell still answers. Needs python3. On a kernel without the cap (the BEFORE run) m1 and m9 print
# 2 and m2 to m8 load, so the suite is RED there.
set -uo pipefail

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel

T="${TMPDIR:-/tmp}/nia-memcap"
rm -rf "$T"; mkdir -p "$T"
python3 scripts/lib/memcap-wasm.py "$T/m" > "$T/spec.txt" || { echo "NIA-MEMCAP TEST FAILED (generator)"; exit 1; }
python3 - "$T/m" << 'PY' >> "$T/spec.txt" || { echo "NIA-MEMCAP TEST FAILED (the SDK app)"; exit 1; }
import hashlib, sys
b = open('scripts/lib/sdk-memstore.wasm', 'rb').read()
assert hashlib.sha256(b).hexdigest() == 'e13d97b483ea0749aa334763a2267d42e300601c75d22b57d43fa9d7ef8172e8'
tail = b'\x0bafri.memory\x80\x60'
assert b.endswith(tail)
open(sys.argv[1] + '/memstore.wasm', 'wb').write(b)
open(sys.argv[1] + '/memstore4k.wasm', 'wb').write(b[:-2] + b'\x80\x20')
print('memstore store')
print('memstore4k cap4')
PY
ARGS=(); CMDS=()
while read -r n _; do ARGS+=("$n.wasm=$T/m/$n.wasm"); CMDS+=("nia $n.wasm"); done < "$T/spec.txt"
IMG="$T/disk.img"
python3 scripts/lib/mkvfs-big.py image "$IMG" "${ARGS[@]}" > /dev/null || { echo "NIA-MEMCAP TEST FAILED (disk image)"; exit 1; }

qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -serial tcp:127.0.0.1:4806,server,nowait \
    -qmp tcp:127.0.0.1:4807,server,nowait -kernel "$BIN" &
QPID=$!
. "$(dirname "$0")/lib/afrish-boot.sh"
afrish_wait_boot
OUT="$T/out.txt"
AFRISH_CMD_QUIET="${AFRISH_CMD_QUIET:-4}" \
python3 scripts/shell-demo.py 4806 4807 "$T/shot.png" "${CMDS[@]}" "mem" > "$OUT" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

tr -d '\r' < "$OUT" > "$T/clean.txt"
grep -aE "afrisovera> nia m|\[wasm app\]|TRAP|parse error|memory cap" "$T/clean.txt" | sed 's/^/  /' | sed -n '1,80p'
grep -aq "KERNEL PANIC\|panicked" "$T/clean.txt" && { echo "NIA-MEMCAP TEST FAILED (kernel panic)"; exit 1; }

bad=0
while read -r n kind expect; do
    # this module's part of the log: from its command line to the next shell command
    seg="$(awk -v n="$n" 'index($0, "afrisovera>") && $0 ~ ("nia " n "[.]wasm[ 	]*$") {on=1; next}
        on && index($0, "afrisovera>") {exit} on' "$T/clean.txt")"
    case "$kind" in
        cap)
            grep -aqF "print(1)" <<< "$seg" \
                && grep -aqF "[nia] TRAP: out of bounds memory access (past the app's afri.memory cap)" <<< "$seg" \
                && grep -aqF "[nia] past the app's memory cap of 8 KiB (afri.memory)" <<< "$seg" \
                && ! grep -aqF "print(2)" <<< "$seg" \
                || { echo "  $n: expected print(1), then the TRAP on the 8 KiB cap, and no print(2)"; bad=1; } ;;
        runs)
            grep -aqF "print(1)" <<< "$seg" && grep -aqF "print(2)" <<< "$seg" && ! grep -aqF "TRAP" <<< "$seg" \
                || { echo "  $n: expected print(1) and print(2) with no TRAP"; bad=1; } ;;
        parse)
            grep -aqF "[nia] parse error: $expect" <<< "$seg" && ! grep -aqF "print(1)" <<< "$seg" \
                || { echo "  $n: expected the parse error '$expect'"; bad=1; } ;;
        store)
            grep -aqF "[nia] memory cap: 12 KiB (afri.memory)" <<< "$seg" && grep -aqF "print(1)" <<< "$seg" \
                && grep -aqF "print(42)" <<< "$seg" && grep -aqF "print(2)" <<< "$seg" && ! grep -aqF "TRAP" <<< "$seg" \
                && grep -aqF "[nia] 'run' returned cleanly" <<< "$seg" \
                || { echo "  $n: expected the 12 KiB cap line, print(1), print(42), print(2) and a clean return"; bad=1; } ;;
        cap4)
            grep -aqF "[nia] TRAP: out of bounds memory access (past the app's afri.memory cap)" <<< "$seg" \
                && grep -aqF "[nia] past the app's memory cap of 4 KiB (afri.memory)" <<< "$seg" \
                && ! grep -aqF "print(42)" <<< "$seg" && ! grep -aqF "print(2)" <<< "$seg" \
                || { echo "  $n: expected the TRAP on the 4 KiB cap, and no print(42) or print(2)"; bad=1; } ;;
    esac
done < "$T/spec.txt"
# the capped run's own line, once per capped app that loads (m1, m9, m10)
caps=$(grep -acF "[nia] memory cap: 8 KiB (afri.memory)" "$T/clean.txt")
[ "$caps" -eq 3 ] || { echo "  expected 3 'memory cap: 8 KiB' lines (m1, m9, m10), got $caps"; bad=1; }
[ "$bad" -eq 0 ] || { echo "NIA-MEMCAP TEST FAILED (see the modules above)"; exit 1; }
grep -aq "heap:" "$T/clean.txt" || { echo "NIA-MEMCAP TEST FAILED (the shell stopped answering)"; exit 1; }
echo "NIA-MEMCAP TEST PASSED  ($(wc -l < "$T/spec.txt") modules: a store and a host buffer TRAP at an 8 KiB cap and not before, the same code with no section runs, data and the stack pointer at the cap load, seven bad sections are refused at load; the SDK's zeroed-Store app runs under its 12 KiB cap and its 4 KiB copy TRAPs)"
