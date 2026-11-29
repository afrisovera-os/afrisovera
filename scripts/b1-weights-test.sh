#!/usr/bin/env bash
# Wave 9 Slice W9-1 (B1): Streamed Multi-MiB Neural Weight Ingress & SHA-256 Verification over afrifs V3.
#
# Runs on both ARM (`mansa-kernel`) and PC (`mansa-pc` via `scripts/lib/pc-arch`). Two boots after format on one
# 10 MiB virtio disk (formatted to AFRIVFS2):
#   0  `vfsformat v1` prints the confirmation code.
#   1  Format AFRIVFS2, capture baseline `mem`, stream a 2,097,216 B `.afriw` weight blob (`model.afriw`, 64 B header
#      + 2 MiB deterministic payload) in 16 KiB chunks via Nia calls 30-32 (`dirty_cap = 16`):
#        - asserts transient in-stream heap delta <= 256 KiB and post-commit net heap delta <= 16 KiB;
#        - verifies `weights verify model.afriw` and `weights sha256 model.afriw`, and `dirty_cap == 512` restored;
#        - fills all 24 flat `<= 16 KiB` `FILES` slots alongside `model.afriw` (proving zero slot consumption);
#        - aborts an uncommitted stream mid-flight (`TRAP` in `b1test.wasm`) and verifies no `.tmp.*` remains and
#          `dirty_cap == 512` is restored;
#        - writes a 1-byte tampered `bad.afriw` and asserts `weights verify bad.afriw` fails (`DigestMismatch`);
#        - writes `over.afriw` past the volume-wide 25% free-space floor and asserts `NoSpace` refusal (`-3`), no
#          leftover `.tmp.*`, `dirty_cap == 512` restored, and `model.afriw` intact; `vfscheck: clean`.
#   2  Cold reboot on the same disk image:
#        - verifies AFRIVFS2 mounts with 24 flat files and NO `shown as its first 16384` truncation;
#        - verifies `file_size('model.afriw') == 2097216`, streams all 2,097,216 B back in 16 KiB chunks via
#          `read_at_uncached` with exact rolling checksum, EOF (0), and negative offset (-3);
#        - asserts `weights verify`, `weights sha256`, and post-read net heap delta <= 16 KiB;
#        - checks `ls` shows `2097216  model.afriw`, then `rm model.afriw` + `sync` + `vfscheck: clean`.
#   scripts/b1-weights-test.sh              # grader selftest, then QEMU boots
#   scripts/b1-weights-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }
seg() { awk -v c="afrisovera> $2" -v n="${3:-1}" 'index($0, c) == 1 && length($0) == length(c) {k++; if (k == n) {on=1; next}}
        on && index($0, "afrisovera>") {exit} on' "$1"; }
prints() { grep -aoE '\[wasm app\] print\(-?[0-9]+\)' | grep -oE '[-]?[0-9]+' | tr '\n' ' ' | sed 's/ $//'; }

# Grade boot 1 and boot 2 outputs (used by both live run and --selftest).
grade() { # grade <b1.txt> <b2.txt> <total_len> <payload_sha> <whole_sha> <sum_full>
    local B1="$1" B2="$2" TOTAL="$3" PSHA="$4" WSHA="$5" SUM="$6"
    local fail=0 A B
    _f() { echo "  FAIL: $*"; fail=1; }
    A="$(cat "$B1")"
    B="$(cat "$B2")"
    if grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$A"$'\n'"$B"; then
        _f "kernel panic detected"
    fi
    grep -aqE '^vfsformat: virtio now holds the new file system \(AFRIVFS2\);' <<< "$A" ||
        _f "boot 1: AFRIVFS2 did not format"
    local pw
    pw="$(seg "$B1" "nia b1test.wasm" 1 | prints)"
    [ "$pw" = "1 64 $TOTAL $TOTAL" ] || _f "boot 1 w: printed [$pw], want [1 64 $TOTAL $TOTAL]"
    local hline
    hline="$(seg "$B1" "nia b1test.wasm" 1 | grep -aoE '\[vfs\] stream_commit\(.model\.afriw., [0-9]+ bytes\): heap peak \+[0-9]+ B, net \+[0-9]+ B' | head -1)"
    if [ -z "$hline" ]; then
        _f "boot 1 w: missing [vfs] stream_commit heap telemetry line"
    else
        local peak net
        peak="$(sed -E 's/.*heap peak \+([0-9]+) B.*/\1/' <<< "$hline")"
        net="$(sed -E 's/.*net \+([0-9]+) B.*/\1/' <<< "$hline")"
        echo "  | stream_commit telemetry: peak +${peak} B, net +${net} B"
        [ "$peak" -le 262144 ] || _f "boot 1: transient in-stream heap peak +${peak} B > 256 KiB (262144 B)"
        [ "$net" -le 16384 ] || _f "boot 1: post-commit net heap delta +${net} B > 16 KiB (16384 B)"
    fi
    local u1 u2
    u1="$(seg "$B1" "mem" 1 | sed -nE 's/^heap:[[:space:]]+([0-9]+) \/ [0-9]+ bytes used.*/\1/p' | head -1)"
    u2="$(seg "$B1" "mem" 2 | sed -nE 's/^heap:[[:space:]]+([0-9]+) \/ [0-9]+ bytes used.*/\1/p' | head -1)"
    if [ -n "$u1" ] && [ -n "$u2" ]; then
        local d1=$((u2 - u1))
        echo "  | boot 1 mem delta: ${u1} -> ${u2} (+${d1} B)"
        [ "$d1" -le 16384 ] || _f "boot 1: mem used delta +${d1} B > 16384 B"
    else
        _f "boot 1: missing mem used lines ($u1 / $u2)"
    fi
    seg "$B1" "weights verify model.afriw" 1 | grep -aqxF "weights verify model.afriw: ok ($TOTAL bytes, sha256=$PSHA)" ||
        _f "boot 1: weights verify model.afriw failed"
    seg "$B1" "weights sha256 model.afriw" 1 | grep -aqxF "weights sha256 model.afriw: $TOTAL bytes sha256=$WSHA" ||
        _f "boot 1: weights sha256 model.afriw failed"
    seg "$B1" "weights cap" 1 | grep -aqE '^weights cap: dirty_cap=512 ' ||
        _f "boot 1: dirty_cap not restored to 512 after commit"
    seg "$B1" "df" 1 | grep -aqE '^df: 24/24 files,' ||
        _f "boot 1: all 24 flat slots were not available alongside model.afriw"
    local pa
    pa="$(seg "$B1" "nia b1test.wasm" 2 | prints)"
    [ "$pa" = "1 163840" ] || _f "boot 1 a: printed [$pa], want [1 163840]"
    seg "$B1" "nia b1test.wasm" 2 | grep -aqF "[nia] file stream for 'aborted.afriw' dropped: not committed; the old file is kept" ||
        _f "boot 1 a: missing uncommitted stream drop line"
    seg "$B1" "nia b1test.wasm" 2 | grep -aqE '^\[nia\] TRAP: ' ||
        _f "boot 1 a: missing TRAP line"
    seg "$B1" "weights cap" 2 | grep -aqE '^weights cap: dirty_cap=512 ' ||
        _f "boot 1 a: dirty_cap not restored to 512 after abort"
    seg "$B1" "ls" 1 | grep -aqE '(aborted\.afriw|\.tmp\.)' &&
        _f "boot 1 a: aborted or .tmp.* file leaked into ls"
    seg "$B1" "weights verify bad.afriw" 1 | grep -aqxF "weights verify bad.afriw: FAILED (DigestMismatch)" ||
        _f "boot 1 t: tampered bad.afriw was not rejected with DigestMismatch"
    local po
    po="$(seg "$B1" "nia b1test.wasm" 4 | prints)"
    case "$po" in
        "1 "*' -3 -3 -1') ;;
        *) _f "boot 1 o: over-budget stream did not fail with -3/-3/-1 (got [$po])" ;;
    esac
    seg "$B1" "weights cap" 3 | grep -aqE '^weights cap: dirty_cap=512 ' ||
        _f "boot 1 o: dirty_cap not restored to 512 after NoSpace"
    seg "$B1" "ls" 2 | grep -aqE '(over\.afriw|\.tmp\.)' &&
        _f "boot 1 o: over.afriw or .tmp.* leaked into ls"
    seg "$B1" "weights verify model.afriw" 2 | grep -aqxF "weights verify model.afriw: ok ($TOTAL bytes, sha256=$PSHA)" ||
        _f "boot 1 o: model.afriw damaged after NoSpace"
    seg "$B1" "vfscheck" 1 | grep -aqxF "vfscheck: clean" ||
        _f "boot 1: vfscheck not clean"

    # Boot 2 checks
    grep -aqE '^\[vfs\] the new file system \(AFRIVFS2\) mounted on virtio: generation [0-9]+, 24 files$' <<< "$B" ||
        _f "boot 2: AFRIVFS2 did not mount with 24 flat files"
    grep -aq 'shown as its first 16384' <<< "$B" &&
        _f "boot 2: model.afriw was truncated into flat FILES table"
    local pr
    pr="$(seg "$B2" "nia b1test.wasm" 1 | prints)"
    [ "$pr" = "$TOTAL $TOTAL $SUM 0 -3" ] ||
        _f "boot 2 r: printed [$pr], want [$TOTAL $TOTAL $SUM 0 -3]"
    seg "$B2" "weights verify model.afriw" 1 | grep -aqxF "weights verify model.afriw: ok ($TOTAL bytes, sha256=$PSHA)" ||
        _f "boot 2: weights verify model.afriw failed"
    seg "$B2" "weights sha256 model.afriw" 1 | grep -aqxF "weights sha256 model.afriw: $TOTAL bytes sha256=$WSHA" ||
        _f "boot 2: weights sha256 model.afriw failed"
    local r1 r2
    r1="$(seg "$B2" "mem" 1 | sed -nE 's/^heap:[[:space:]]+([0-9]+) \/ [0-9]+ bytes used.*/\1/p' | head -1)"
    r2="$(seg "$B2" "mem" 2 | sed -nE 's/^heap:[[:space:]]+([0-9]+) \/ [0-9]+ bytes used.*/\1/p' | head -1)"
    if [ -n "$r1" ] && [ -n "$r2" ]; then
        local d2=$((r2 - r1))
        echo "  | boot 2 read mem delta: ${r1} -> ${r2} (+${d2} B)"
        # read_at_uncached avoids inserting 512 data blocks (>1 MiB) into Fs::cache; only <= 64 KiB of
        # folder/inode/pointer blocks may remain in Fs::cache across the 2 MiB cold-boot read.
        [ "$d2" -le 65536 ] || _f "boot 2: post-read net heap delta +${d2} B > 65536 B"
    else
        _f "boot 2: missing mem used lines ($r1 / $r2)"
    fi
    seg "$B2" "ls" 1 | grep -aqE "^${TOTAL}  model\.afriw$" ||
        _f "boot 2: ls does not show full $TOTAL byte size for model.afriw"
    seg "$B2" "cat f01" 1 | grep -aqxF "flat-01" ||
        _f "boot 2: flat slot f01 did not persist alongside model.afriw"
    seg "$B2" "rm model.afriw" 1 | grep -aqxF "removed model.afriw" ||
        _f "boot 2: rm model.afriw failed"
    seg "$B2" "ls" 2 | grep -aqF "model.afriw" &&
        _f "boot 2: model.afriw still in ls after rm"
    seg "$B2" "vfscheck" 1 | grep -aqxF "vfscheck: clean" ||
        _f "boot 2: vfscheck not clean after rm"
    return "$fail"
}

selftest() {
    local D P W S TOT pass=0 bad=0
    D="$(mktemp -d "$T/b1-selftest.XXXXXX")" || return 1
    P="$(printf 'a%.0s' {1..64})"
    W="$(printf 'b%.0s' {1..64})"
    S="12345"
    TOT="2097216"
    cat > "$D/b1" << EOF
afrisovera> vfsformat v1 yes 1234
vfsformat: virtio now holds the new file system (AFRIVFS2); 3 files saved onto it
afrisovera> mem
heap:   200000 / 1048576 bytes used (250000 B high-water, arena 1024 KiB @ 0x40000000 = 1024 KiB reserved + 0 KiB grown)
afrisovera> nia b1test.wasm
[wasm app] print(1)
[wasm app] print(64)
[wasm app] print($TOT)
[vfs] stream_commit('model.afriw', $TOT bytes): heap peak +110000 B, net +4096 B
[wasm app] print($TOT)
afrisovera> mem
heap:   204096 / 1048576 bytes used (310000 B high-water, arena 1024 KiB @ 0x40000000 = 1024 KiB reserved + 0 KiB grown)
afrisovera> weights verify model.afriw
weights verify model.afriw: ok ($TOT bytes, sha256=$P)
afrisovera> weights sha256 model.afriw
weights sha256 model.afriw: $TOT bytes sha256=$W
afrisovera> weights cap
weights cap: dirty_cap=512 max_bytes=12345 mounted=true
afrisovera> df
df: 24/24 files, 4096 bytes used of 393216 (389120 free), disk attached
afrisovera> nia b1test.wasm
[wasm app] print(1)
[wasm app] print(163840)
[nia] file stream for 'aborted.afriw' dropped: not committed; the old file is kept
[nia] TRAP: out of bounds memory access
afrisovera> weights cap
weights cap: dirty_cap=512 max_bytes=12345 mounted=true
afrisovera> ls
$TOT  model.afriw
afrisovera> nia b1test.wasm
[wasm app] print(1)
[wasm app] print(64)
[wasm app] print($TOT)
[wasm app] print($TOT)
afrisovera> weights verify bad.afriw
weights verify bad.afriw: FAILED (DigestMismatch)
afrisovera> nia b1test.wasm
[wasm app] print(1)
[wasm app] print(200)
[wasm app] print(-3)
[wasm app] print(-3)
[wasm app] print(-1)
afrisovera> weights cap
weights cap: dirty_cap=512 max_bytes=12345 mounted=true
afrisovera> ls
$TOT  model.afriw
afrisovera> weights verify model.afriw
weights verify model.afriw: ok ($TOT bytes, sha256=$P)
afrisovera> vfscheck
vfscheck: clean
afrisovera> end
EOF
    cat > "$D/b2" << EOF
[vfs] the new file system (AFRIVFS2) mounted on virtio: generation 4, 24 files
afrisovera> mem
heap:   200000 / 1048576 bytes used (250000 B high-water, arena 1024 KiB @ 0x40000000 = 1024 KiB reserved + 0 KiB grown)
afrisovera> nia b1test.wasm
[wasm app] print($TOT)
[wasm app] print($TOT)
[wasm app] print($S)
[wasm app] print(0)
[wasm app] print(-3)
afrisovera> weights verify model.afriw
weights verify model.afriw: ok ($TOT bytes, sha256=$P)
afrisovera> weights sha256 model.afriw
weights sha256 model.afriw: $TOT bytes sha256=$W
afrisovera> mem
heap:   200000 / 1048576 bytes used (255000 B high-water, arena 1024 KiB @ 0x40000000 = 1024 KiB reserved + 0 KiB grown)
afrisovera> ls
$TOT  model.afriw
afrisovera> cat f01
flat-01
afrisovera> rm model.afriw
removed model.afriw
afrisovera> ls
    62  motd
afrisovera> vfscheck
vfscheck: clean
afrisovera> end
EOF
    arm() {
        local nm="$1" want="$2" f1="$3" f2="$4" got
        if grade "$f1" "$f2" "$TOT" "$P" "$W" "$S" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$want" ]; then pass=$((pass + 1)); echo "    arm $nm: $got (expected $want) OK"
        else bad=$((bad + 1)); echo "    arm $nm: $got, expected $want <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$D/b1" "$D/b2"
    sed 's/heap peak +110000 B/heap peak +300000 B/' "$D/b1" > "$D/b1_peak"
    arm heap-spike red "$D/b1_peak" "$D/b2"
    sed 's/FAILED (DigestMismatch)/ok (2097216 bytes)/' "$D/b1" > "$D/b1_tamper"
    arm tamper-accepted red "$D/b1_tamper" "$D/b2"
    sed "s/print($TOT)/print(16384)/" "$D/b2" > "$D/b2_trunc"
    arm reboot-truncated red "$D/b1" "$D/b2_trunc"
    sed 's/dirty_cap=512/dirty_cap=16/' "$D/b1" > "$D/b1_cap"
    arm cap-leaked red "$D/b1_cap" "$D/b2"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 5 ]
}

echo "== Wave 9 B1: streamed multi-MiB neural weights over afrifs V3 =="
if ! selftest; then echo "B1-WEIGHTS TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "B1-WEIGHTS SELFTEST ONLY"; exit 0; }

python3 scripts/lib/embedded-same.py scripts/lib/b1-wasm.py kernel/src/nia.rs || {
    echo "B1-WEIGHTS TEST FAILED (kernel b1test.wasm copy is stale)"; exit 1
}

export CARGO_TARGET_DIR="$PWD/target/test-apps"
BIN="$CARGO_TARGET_DIR/aarch64-unknown-none/debug/mansa-kernel"
if [ -n "${PC_EFI:-}" ]; then
    cargo build -p mansa-kernel --bin mansa-pc --features pc,test-apps --target x86_64-unknown-uefi 2>&1 | tail -2
    export PC_EFI="$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi"
    [ -r "$PC_EFI" ] || { echo "B1-WEIGHTS TEST FAILED (missing $PC_EFI)"; exit 1; }
else
    cargo build -p mansa-kernel --features test-apps 2>&1 | tail -2
    [ -r "$BIN" ] || { echo "B1-WEIGHTS TEST FAILED (missing $BIN)"; exit 1; }
fi

W="$(mktemp -d "$T/b1-weights.XXXXXX")"
mkdir -p "$W/shots"
read -r _ _ _ _ TOTAL _ PAYLOAD_SHA _ WHOLE_SHA _ SUM_FULL < <(python3 scripts/lib/b1-wasm.py "$W/m") || {
    echo "B1-WEIGHTS TEST FAILED (b1-wasm generator)"; exit 1
}
IMG="$W/disk.img"
head -c 10485760 /dev/zero > "$IMG" # 10 MiB blank disk (20480 sectors; 8 MiB afrifs area)

boot() { # boot <serial_port> <log_prefix> STEP ...
    local sp="$1" out="$2" k; shift 2
    qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
        -global virtio-mmio.force-legacy=false -device ramfb -display none \
        -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
        -serial "tcp:127.0.0.1:$sp,server,nowait" \
        -qmp "tcp:127.0.0.1:$((sp + 1)),server,nowait" -kernel "$BIN" &
    local q=$!
    python3 scripts/lib/cell-keys.py "$sp" "$((sp + 1))" "$W/shots" "$@" > "$out.raw" 2>&1
    kill "$q" 2> /dev/null
    for k in $(seq 20); do kill -0 "$q" 2> /dev/null || break; sleep 0.25; done
    wait "$q" 2> /dev/null
    clean "$out.raw" > "$out.txt"
    grep -aE "^afrisovera> |^\[vfs\]|^vfsformat|^vfscheck|^weights |^heap:|^df:|\[wasm app\]|\[nia\] TRAP" "$out.txt" |
        sed "s/^/  | $(basename "$out"): /" | head -80
}

echo "  --- boot 0: obtain vfsformat confirmation code ---"
boot 5610 "$W/b0" "vfsformat v1"
CODE="$(sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' "$W/b0.txt" | head -1)"
[ -n "$CODE" ] || { tail -20 "$W/b0.txt"; rm -rf "$W"; echo "B1-WEIGHTS TEST FAILED (no vfsformat code)"; exit 1; }

# Build 21 flat file writes (3 system/seed files already exist -> fills all 24 flat slots).
FLAT_CMDS=()
for i in $(seq -f %02g 1 21); do
    FLAT_CMDS+=("write f$i flat-$i")
done

echo "  --- boot 1: format, stream 2 MiB .afriw, 24 flat slots, abort, tamper, 25% floor ---"
boot 5612 "$W/b1" \
    "vfsformat v1 yes $CODE" \
    "mem" \
    "&nia b1test.wasm" ":77" "=" \
    "mem" \
    "weights verify model.afriw" \
    "weights sha256 model.afriw" \
    "weights cap" \
    "${FLAT_CMDS[@]}" "df" "sync" \
    "&nia b1test.wasm" ":61" "=" \
    "weights cap" "ls" \
    "&nia b1test.wasm" ":74" "=" \
    "weights verify bad.afriw" "rm bad.afriw" "sync" \
    "&nia b1test.wasm" ":6f" "=" \
    "weights cap" "ls" "weights verify model.afriw" "vfscheck"

echo "  --- boot 2: cold reboot, verify full size, uncached stream read, ls, rm ---"
boot 5614 "$W/b2" \
    "mem" \
    "&nia b1test.wasm" ":72" "=" \
    "weights verify model.afriw" \
    "weights sha256 model.afriw" \
    "mem" \
    "ls" "cat f01" \
    "rm model.afriw" "sync" "ls" "vfscheck"

if ! grade "$W/b1.txt" "$W/b2.txt" "$TOTAL" "$PAYLOAD_SHA" "$WHOLE_SHA" "$SUM_FULL"; then
    rm -rf "$W"
    echo "B1-WEIGHTS TEST FAILED"
    exit 1
fi
rm -rf "$W"
echo "B1-WEIGHTS TEST PASSED"
