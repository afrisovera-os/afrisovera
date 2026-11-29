#!/usr/bin/env bash
# AFR-0011 V3: a power cut during a save on the new file system, in the kernel. The crate's harness already cuts
# every single write (afrifs/tests); this suite checks the kernel's save order on a real driver: blocks, flush, root
# record, flush.
#
# The cut: QEMU's blkdebug, below the raw format, counts the disk's flushes and fails every write after the Kth (a
# disk whose power went at that flush: nothing after it lands). For each K in CUTS:
#   cut boot  : the disk with OLD-A in a.txt; `write a.txt NEW-A`, `sync`; the writes after flush K fail
#   check boot: the same disk without blkdebug: the volume mounts, vfscheck is clean, and a.txt reads OLD-A or NEW-A,
#               never anything else
# Across K the answer may turn from OLD-A to NEW-A only once (a later cut never loses what an earlier one kept);
# K=0 (no write lands) must read OLD-A and the last K (every write lands) NEW-A.
# Runs the same in an ARM walk and a PC walk: it builds the PC kernel and puts the PC shim on PATH itself.
#   scripts/vfs1-cut-test.sh              # grader selftest, then the QEMU boots
#   scripts/vfs1-cut-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
CUTS="0 1 2 3 4 8"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

grade() { # grade <dir with b1.log and check-K.log for each K in CUTS>
    local fail=0 dir=$1 K L got seen_new=0 first=1 last=""
    _f() { echo "  FAIL: $*"; fail=1; }
    has() { grep -aqE "$2" <<< "$1"; }
    [ -r "$dir/b1.log" ] || { echo "  FAIL: missing log b1.log"; return 1; }
    L="$(clean "$dir/b1.log")"
    has "$L" '^vfsformat: nvme now holds the new file system \(AFRIVFS2\); [0-9]+ files saved onto it$' ||
        _f "boot 1: vfsformat did not format the NVMe disk"
    for K in $CUTS; do
        [ -r "$dir/check-$K.log" ] || { _f "missing log check-$K.log"; continue; }
        L="$(clean "$dir/check-$K.log")"
        has "$L" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on nvme: generation [0-9]+, [0-9]+ files$' ||
            _f "cut after flush $K: the volume did not mount"
        has "$L" '^vfscheck: clean$' || _f "cut after flush $K: vfscheck not clean"
        if has "$L" '^NEW-A$'; then got=NEW
        elif has "$L" '^OLD-A$'; then got=OLD
        else got=none; _f "cut after flush $K: a.txt is neither the old nor the new contents"; fi
        echo "  | cut after flush $K: a.txt is $got"
        if [ "$first" = 1 ] && [ "$got" != OLD ]; then _f "cut after flush $K (no write lands): a.txt is not the old contents"; fi
        [ "$got" = NEW ] && seen_new=1
        [ "$got" = OLD ] && [ "$seen_new" = 1 ] && _f "cut after flush $K: the old contents came back after a shorter cut kept the new"
        if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$L"; then _f "cut after flush $K: the kernel panicked"; fi
        first=0; last=$got
    done
    [ "$last" = NEW ] || _f "the last cut (every write lands): a.txt is not the new contents"
    return "$fail"
}

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/vfs1-cut-selftest.XXXXXX")" || return 1
    mk() { # mk <answers, one per K in CUTS: OLD|NEW|none> [mount|check|format]
        local K i=0 a; rm -f "$D"/*.log
        [ "${2:-}" = format ] || echo "vfsformat: nvme now holds the new file system (AFRIVFS2); 3 files saved onto it" > "$D/b1.log"
        [ "${2:-}" = format ] && echo "afrisovera> vfsformat v1 yes 1" > "$D/b1.log"
        set -- $1 "${2:-}"
        for K in $CUTS; do
            a=$1; shift
            {
                [ "${!#}" = mount ] && [ "$K" = 2 ] || echo "[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 3, 18 files"
                echo "afrisovera> cat a.txt"
                [ "$a" = none ] && echo "OLD-ANEW-A" || echo "$a-A"
                [ "${!#}" = check ] && [ "$K" = 3 ] && echo "vfscheck: 1 problem(s)" || echo "vfscheck: clean"
            } > "$D/check-$K.log"
        done
    }
    arm() { # arm <name> <expect>
        local got
        if grade "$D" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    mk "OLD OLD OLD OLD NEW NEW"; arm green green
    mk "OLD OLD NEW NEW NEW NEW"; arm green-early green
    mk "NEW NEW NEW NEW NEW NEW"; arm k0-new red
    mk "OLD OLD OLD OLD OLD OLD"; arm never-new red
    mk "OLD NEW OLD NEW NEW NEW"; arm went-back red
    mk "OLD OLD none OLD NEW NEW"; arm mixed red
    mk "OLD OLD OLD OLD NEW NEW" mount; arm no-mount red
    mk "OLD OLD OLD OLD NEW NEW" check; arm check-dirty red
    mk "OLD OLD OLD OLD NEW NEW" format; arm no-format red
    rm -f "$D"/*.log; arm empty red
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 10 ]
}

echo "== a power cut during a save on the new file system (AFR-0011 V3) =="
if ! selftest; then echo "VFS1 CUT TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "VFS1 CUT SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "VFS1 CUT TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -1
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "VFS1 CUT TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/vfs1-cut.XXXXXX")"
BASE="$W/base.img"
head -c 16777216 /dev/zero > "$BASE"

boot() { # boot <serial port> <log> <disk args> <shell commands...>
    local sp=$1 log=$2 disk=$3; shift 3
    # shellcheck disable=SC2086
    qemu-system-aarch64 -M virt -m 256M -display none $disk \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$((sp+1)),server,nowait" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py "$sp" "$((sp+1))" "$W/shot.png" "$@" > "$log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    clean "$log" | grep -aE '^vfsformat|^\[vfs\]|^vfscheck|OLD-A|NEW-A|^\[blk\]' | sed "s/^/  | $(basename "$log" .log): /"
}
nvme() { echo "-drive file=$1,if=none,format=raw,id=d0 -device nvme,serial=afri01,drive=d0"; }
# blkdebug below the raw format (as pc-blkflush's nvme-werr): every write fails from the state after flush K
cutconf() { # cutconf <K> <file>
    local i
    : > "$2"
    for i in $(seq 1 "$1"); do
        printf '[set-state]\nstate = "%d"\nevent = "flush_to_disk"\nnew_state = "%d"\n\n' "$i" "$((i+1))" >> "$2"
    done
    for e in write_aio pwritev; do
        printf '[inject-error]\nstate = "%d"\nevent = "%s"\niotype = "write"\nerrno = "5"\n\n' "$(($1+1))" "$e" >> "$2"
    done
}

echo "  --- boot 0: claimdisk nvme, vfsformat v1 asks for the code ---"
boot 5600 "$W/b0.log" "$(nvme "$BASE")" "claimdisk nvme" "vfsformat v1"
CODE="$(clean "$W/b0.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0.log" | tail -20; rm -f "$W"/*.img; echo "VFS1 CUT TEST FAILED (vfsformat v1 gave no code)"; exit 1; }
echo "  --- boot 1: format, a.txt OLD-A, sync ---"
boot 5602 "$W/b1.log" "$(nvme "$BASE")" "vfsformat v1 yes $CODE" "write a.txt OLD-A" "sync"
port=5604
for K in $CUTS; do
    echo "  --- cut after flush $K: write a.txt NEW-A, sync; then the disk on its own ---"
    cp "$BASE" "$W/cut.img"
    cutconf "$K" "$W/cut-$K.conf"
    boot "$port" "$W/cut-$K.log" \
        "-drive driver=raw,if=none,id=d0,file.driver=blkdebug,file.config=$W/cut-$K.conf,file.image.driver=file,file.image.filename=$W/cut.img -device nvme,serial=afri01,drive=d0" \
        "write a.txt NEW-A" "sync"
    boot "$((port+2))" "$W/check-$K.log" "$(nvme "$W/cut.img")" "cat a.txt" "vfscheck"
    port=$((port+4))
done

echo "  --- grading ---"
if grade "$W"; then
    rm -rf "$W"
    echo "VFS1 CUT TEST PASSED"
    exit 0
fi
rm -f "$W"/*.img
echo "  logs kept in $W"
echo "VFS1 CUT TEST FAILED"
exit 1
