#!/usr/bin/env bash
# Nia speed step 1 (claude/nia-fast): `wasmbench` times two bench apps the old way (a scan to each block's end
# on every entry) and the new way (the block-end memo), in the same kernel. The suite checks that both ways
# print the right value (scripts/lib/bench-wasm.py --expect) and that the new way is not slower. The times
# themselves are evidence for the plan, not a pass mark: QEMU timing moves with the cloud machine's load.
set -uo pipefail

# The Ngoma and Hesabu apps are in bench images only (cargo feature bench-apps), built into target/bench-apps so no
# other suite's build changes; on the PC through the shim, the bench-apps PC kernel.
export CARGO_TARGET_DIR="$PWD/target/bench-apps"
BIN="$CARGO_TARGET_DIR/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel --features bench-apps 2>&1 | tail -1
if [ -n "${PC_EFI:-}" ]; then
    cargo build -p mansa-kernel --bin mansa-pc --features pc,bench-apps --target x86_64-unknown-uefi 2>&1 | tail -1
    export PC_EFI="$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi"
fi

qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -serial tcp:127.0.0.1:4624,server,nowait \
    -qmp tcp:127.0.0.1:4625,server,nowait -kernel "$BIN" &
QPID=$!
. "$(dirname "$0")/lib/afrish-boot.sh"
afrish_wait_boot
OUT="${TMPDIR:-/tmp}/wasm-bench.out"
AFRISH_CMD_CEILING=900 python3 scripts/lib/nia-keys.py 4624 "wasmbench" "mem" > "$OUT" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

grep -aE "\[bench\]|print\(|TRAP" "$OUT" | sed 's/^/  /'

fail() { echo "WASM-BENCH TEST FAILED ($1)"; exit 1; }
grep -aq "KERNEL PANIC" "$OUT" && fail "kernel panic"
grep -aq "\[bench\] done" "$OUT" || fail "wasmbench did not finish"
grep -aq "TRAP" "$OUT" && fail "a bench app trapped"
# Three runs the old way and three the new way, each printing the right value.
B1=$(grep -ac "print(200017500)" "$OUT")
B2=$(grep -ac "print(12502500)" "$OUT")
[ "$B1" -eq 6 ] || fail "b1 printed 200017500 $B1 times, wanted 6"
[ "$B2" -eq 6 ] || fail "b2 printed 12502500 $B2 times, wanted 6"
# Ngoma (the media player's bench apps): one run each, the new way, each printing its checksum once.
Q=$(grep -ac "print(-1598551745)" "$OUT")
D=$(grep -ac "print(1189282394)" "$OUT")
[ "$Q" -eq 1 ] || fail "ngoma qoa printed -1598551745 $Q times, wanted 1"
[ "$D" -eq 1 ] || fail "ngoma drums printed 1189282394 $D times, wanted 1"
# Hesabu (the spreadsheet's split bench): eight apps, one run each. part1 and part2 of a sheet print the same value,
# so those values come twice, the rest once. The bars are evidence, not a pass mark.
for want in "-1947082752 1 chain-loadonly" "-1947071729 2 chain-part1-and-part2" "-1947072752 1 chain" \
            "-1826739384 1 fanout-loadonly" "1567011484 2 fanout-part1-and-part2" "-710521864 1 fanout"; do
    set -- $want
    n=$(grep -ac "print($1)" "$OUT")
    [ "$n" -eq "$2" ] || fail "hesabu $3 printed $1 $n times, wanted $2"
done
grep -aq "heap:" "$OUT" || fail "shell unresponsive after wasmbench"
# The new way must not be slower than the old way (each app's best of three).
while read -r old new; do
    [ "$new" -le "$old" ] || fail "new way slower: old $old us, new $new us"
done < <(grep -a "\[bench\] b" "$OUT" | sed -E 's/.*old ([0-9]+) us, new ([0-9]+) us.*/\1 \2/')
echo "WASM-BENCH TEST PASSED (both bench apps right both ways; block-end memo not slower; both Ngoma apps right; all eight Hesabu apps right)"
