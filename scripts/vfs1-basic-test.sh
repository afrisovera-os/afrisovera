#!/usr/bin/env bash
# AFR-0011 V3: the new file system (format 3, AFRIVFS2) in the kernel, end to end.
#
# A blank 16 MiB virtio disk. Every boot with a disk saves the config, so it holds AFRIVFS1 (the system's file and
# the first boot's seeds, none of the person's own) by the time a command runs. Boot 0 asks `vfsformat v1` for the
# owner's code; boot 1 types `vfsformat v1 yes <code>`, then writes a file, syncs, and runs df and vfscheck.
# Boot 2, on the same disk: the boot line says the new file system mounted, the file comes back, and vfscheck is
# clean. Boot 3 writes again, removes a file, syncs, and boot 4 sees exactly that.
# The architect's refusals (a file is the person's unless it is the system's or an untouched first-boot seed):
#   boot E, a second blank disk: motd edited and saved, then `vfsformat v1` must refuse with 1 of your own files;
#   boot F, an AFRIVFS1 image made by mkvfs-big.py holding old.txt (mtime 0, as older kernels and tools write it):
#   `vfsformat v1` must refuse with 1 of your own files. The main flow is the third case: only the config and the
#   untouched seeds, and it formats.
# Runs in the ARM walk (virtio-blk-device) and the PC walk (the shim turns it into virtio-blk-pci, an internal disk).
#   scripts/vfs1-basic-test.sh              # grader selftest, then the QEMU boots
#   scripts/vfs1-basic-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

grade() { # grade <boot1> <boot2> <boot3> <boot4> <bootE> <bootF>
    local fail=0 A B C D E F
    _f() { echo "  FAIL: $*"; fail=1; }
    for f in "$@"; do [ -r "$f" ] || { echo "  FAIL: missing log $f"; return 1; }; done
    A="$(clean "$1")"; B="$(clean "$2")"; C="$(clean "$3")"; D="$(clean "$4")"; E="$(clean "$5")"; F="$(clean "$6")"
    has() { grep -aqE "$2" <<< "$1"; }
    has "$A" '^vfsformat: virtio now holds the new file system \(AFRIVFS2\); [0-9]+ files saved onto it$' ||
        _f "boot 1: vfsformat did not format the blank disk"
    has "$A" '^\[vfs\] synced [0-9]+ files to disk \(the new file system, generation [0-9]+\)$' ||
        _f "boot 1: sync did not commit to the new file system"
    has "$A" '^new file system \(AFRIVFS2\): [0-9]+ of [0-9]+ MiB free' || _f "boot 1: df shows no new file system line"
    has "$A" '^vfscheck: clean$' || _f "boot 1: vfscheck not clean"
    has "$B" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on virtio: generation [0-9]+, [0-9]+ files$' ||
        _f "boot 2: the new file system did not mount at boot"
    has "$B" '^HELLO-V1-BASIC$' || _f "boot 2: the file written in boot 1 did not come back"
    has "$B" '^vfscheck: clean$' || _f "boot 2: vfscheck not clean"
    has "$D" '^SECOND-SAVE$' || _f "boot 4: the second save's file did not come back"
    has "$D" '^cat: no such file: gone\.txt$|gone\.txt: no such file|no file named gone\.txt' ||
        _f "boot 4: the removed file came back"
    has "$D" '^vfscheck: clean$' || _f "boot 4: vfscheck not clean"
    has "$E" '^vfsformat: virtio holds 1 of your own files; moving them to the new file system is migration \(step V4\); nothing written$' ||
        _f "boot E: an edited motd did not refuse the format"
    has "$E" '^vfsformat: virtio now holds' && _f "boot E: a disk with an edited seed was formatted"
    has "$F" '^vfsformat: virtio holds 1 of your own files; moving them to the new file system is migration \(step V4\); nothing written$' ||
        _f "boot F: an old file with mtime 0 did not refuse the format"
    has "$F" '^vfsformat: virtio now holds' && _f "boot F: a disk holding an old file was formatted"
    if grep -aqE 'KERNEL PANIC|EXCEPTION|panicked' <<< "$(printf '%s\n%s\n%s\n%s\n%s\n%s\n' "$A" "$B" "$C" "$D" "$E" "$F")"; then
        _f "the kernel panicked"
    fi
    return "$fail"
}

A1="afrisovera> vfsformat v1 yes 12345
vfsformat: virtio now holds the new file system (AFRIVFS2); 5 files saved onto it
afrisovera> write note.txt HELLO-V1-BASIC
afrisovera> sync
[vfs] synced 6 files to disk (the new file system, generation 3)
afrisovera> df
new file system (AFRIVFS2): 10 of 14 MiB free (28% used), generation 3, 268435440 inode numbers left
afrisovera> vfscheck
vfscheck: 9 files, 5 folders, 30 blocks reached, 0 blocks lost (marked used, reached by nothing), 0 problem(s)
vfscheck: clean"
B1="[vfs] the new file system (AFRIVFS2) mounted on virtio: generation 3, 6 files
afrisovera> cat note.txt
HELLO-V1-BASIC
afrisovera> vfscheck
vfscheck: clean"
C1="afrisovera> write second.txt SECOND-SAVE
afrisovera> rm gone.txt
afrisovera> sync"
D1="afrisovera> cat second.txt
SECOND-SAVE
afrisovera> cat gone.txt
cat: no such file: gone.txt
afrisovera> vfscheck
vfscheck: clean"

E1="afrisovera> write motd EDITED-MOTD
afrisovera> sync
afrisovera> vfsformat v1
vfsformat: virtio holds 1 of your own files; moving them to the new file system is migration (step V4); nothing written"
F1="afrisovera> vfsformat v1
vfsformat: virtio holds 1 of your own files; moving them to the new file system is migration (step V4); nothing written"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/vfs1-basic-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expect> <a> <b> <c> <d> [<e> <f>]
        local got
        printf '%s\n' "$3" > "$D/a"; printf '%s\n' "$4" > "$D/b"; printf '%s\n' "$5" > "$D/c"; printf '%s\n' "$6" > "$D/d"
        printf '%s\n' "${7-$E1}" > "$D/e"; printf '%s\n' "${8-$F1}" > "$D/f"
        if grade "$D/a" "$D/b" "$D/c" "$D/d" "$D/e" "$D/f" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$A1" "$B1" "$C1" "$D1"
    arm crlf green "$(printf '%s\n' "$A1" | sed 's/$/\r/')" "$B1" "$C1" "$D1"
    arm no-format red "$(printf '%s\n' "$A1" | grep -v '^vfsformat:')" "$B1" "$C1" "$D1"
    arm old-sync red "$(printf '%s\n' "$A1" | sed 's/ (the new file system, generation 3)//')" "$B1" "$C1" "$D1"
    arm not-mounted red "$A1" "$(printf '%s\n' "$B1" | grep -v 'mounted on virtio')" "$C1" "$D1"
    arm not-persisted red "$A1" "$(printf '%s\n' "$B1" | grep -v '^HELLO')" "$C1" "$D1"
    arm check-dirty red "$A1" "$(printf '%s\n' "$B1" | sed 's/^vfscheck: clean$/vfscheck: 1 problem(s)/')" "$C1" "$D1"
    arm second-lost red "$A1" "$B1" "$C1" "$(printf '%s\n' "$D1" | grep -v '^SECOND')"
    arm removed-came-back red "$A1" "$B1" "$C1" "$(printf '%s\n' "$D1" | sed 's/^cat: no such file: gone.txt$/GONE-BUT-HERE/')"
    arm panic red "$A1" "$B1" "$C1" "$D1
KERNEL PANIC: x"
    arm edited-seed-formatted red "$A1" "$B1" "$C1" "$D1" "$(printf '%s\n' "$E1" | sed 's/^vfsformat: virtio holds.*/vfsformat: virtio now holds the new file system (AFRIVFS2); 3 files saved onto it/')" "$F1"
    arm old-file-formatted red "$A1" "$B1" "$C1" "$D1" "$E1" "vfsformat: virtio now holds the new file system (AFRIVFS2); 3 files saved onto it"
    arm old-file-no-refusal red "$A1" "$B1" "$C1" "$D1" "$E1" "afrisovera> vfsformat v1"
    arm empty red "" "" "" "" "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 14 ]
}

echo "== the new file system in the kernel (AFR-0011 V3) =="
if ! selftest; then echo "VFS1 BASIC TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "VFS1 BASIC SELFTEST ONLY: no measurement taken"; exit 0; }

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
W="$(mktemp -d "$T/vfs1-basic.XXXXXX")"
IMG="$W/disk.img"
head -c 16777216 /dev/zero > "$IMG" # a blank 16 MiB disk: 32768 sectors

boot() { # boot <serial port> <log> <shell commands...>
    local sp=$1 log=$2; shift 2
    qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
        -global virtio-mmio.force-legacy=false -device ramfb -display none \
        -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
        -serial "tcp:127.0.0.1:$sp,server,nowait" \
        -qmp "tcp:127.0.0.1:$((sp+1)),server,nowait" -kernel "$BIN" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py "$sp" "$((sp+1))" "$W/shot.png" "$@" > "$log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    clean "$log" | grep -aE '^vfsformat|^\[vfs\]|^vfscheck|^new file system|HELLO|SECOND|gone|EDITED' | sed "s/^/  | $(basename "$log" .log): /"
}

echo "  --- boot 0: vfsformat v1 asks for the owner's code ---"
boot 5558 "$W/b0.log" "vfsformat v1"
CODE="$(clean "$W/b0.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0.log" | tail -20; rm -f "$W"/*.img; echo "VFS1 BASIC TEST FAILED (vfsformat v1 gave no code)"; exit 1; }
echo "  --- boot 1: vfsformat v1 yes $CODE, write, sync, df, vfscheck ---"
boot 5550 "$W/b1.log" "vfsformat v1 yes $CODE" "write note.txt HELLO-V1-BASIC" "write gone.txt BYE" "sync" "df" "vfscheck"
echo "  --- boot 2: the same disk ---"
boot 5552 "$W/b2.log" "cat note.txt" "vfscheck"
echo "  --- boot 3: a second save, a removal ---"
boot 5554 "$W/b3.log" "write second.txt SECOND-SAVE" "rm gone.txt" "sync"
echo "  --- boot 4: what the second save left ---"
boot 5556 "$W/b4.log" "cat second.txt" "cat gone.txt" "vfscheck"

echo "  --- boot E: a second blank disk, motd edited and saved, then vfsformat v1 ---"
IMG_MAIN="$IMG"
IMG="$W/edited.img"
head -c 16777216 /dev/zero > "$IMG"
boot 5560 "$W/bE.log" "write motd EDITED-MOTD" "sync" "vfsformat v1"
echo "  --- boot F: an AFRIVFS1 image holding old.txt with mtime 0 (mkvfs-big.py), then vfsformat v1 ---"
printf 'an old file, written by a tool' > "$W/old.txt"
IMG="$W/old.img"
python3 scripts/lib/mkvfs-big.py image "$IMG" --sectors 32768 "old.txt=$W/old.txt" > /dev/null
boot 5562 "$W/bF.log" "vfsformat v1"
IMG="$IMG_MAIN"

echo "  --- grading ---"
if grade "$W/b1.log" "$W/b2.log" "$W/b3.log" "$W/b4.log" "$W/bE.log" "$W/bF.log"; then
    rm -rf "$W"
    echo "VFS1 BASIC TEST PASSED"
    exit 0
fi
rm -f "$W"/*.img
echo "  logs kept in $W"
echo "VFS1 BASIC TEST FAILED"
exit 1
