#!/usr/bin/env bash
# AFR-0011 V3: the flat names keep today's 24-file limit on the new file system (the architect's ruling: write-through,
# no eviction cache until V5).
#
#   boot 0: a blank 16 MiB virtio disk, `vfsformat v1` gives the owner's code
#   boot 1: format, then write f01..f26 one by one, sync, vfscheck: the table fills and the last writes are refused
#   boot 2: every file written in boot 1 comes back, no refused one does, no "more than 24 files" line, vfscheck
#           clean; then rm f01 and write the first refused name again (the freed slot), sync
#   boot 3: f01 is gone, the once-refused name is there, vfscheck clean
#   scripts/vfs1-flat-test.sh              # grader selftest, then the QEMU boots
#   scripts/vfs1-flat-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
N=26

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }
nn() { printf 'f%02d' "$1"; }

# The first name boot 1 refused, or empty.
first_refused() {
    local i A; A="$(clean "$1")"
    for i in $(seq 1 "$N"); do
        grep -aqE "^wrote [0-9]+ bytes to $(nn "$i")$" <<< "$A" || { nn "$i"; return; }
    done
}

grade() { # grade <b1> <b2> <b3>
    local fail=0 A B C i f wrote=0 refused=0 r
    _f() { echo "  FAIL: $*"; fail=1; }
    for f in "$1" "$2" "$3"; do [ -r "$f" ] || { echo "  FAIL: missing log $f"; return 1; }; done
    A="$(clean "$1")"; B="$(clean "$2")"; C="$(clean "$3")"
    has() { grep -aqE "$2" <<< "$1"; }
    has "$A" '^vfsformat: virtio now holds the new file system \(AFRIVFS2\); [0-9]+ files saved onto it$' ||
        _f "boot 1: vfsformat did not format the disk"
    for i in $(seq 1 "$N"); do
        f="$(nn "$i")"
        if has "$A" "^wrote [0-9]+ bytes to $f$"; then
            wrote=$((wrote+1))
            [ "$refused" -eq 0 ] || _f "boot 1: $f was written after an earlier name was refused"
            has "$B" "^FLAT-$f$" || _f "boot 2: $f was written but did not come back"
        else
            refused=$((refused+1))
            has "$A" "could not be written to the new file system" && _f "boot 1: the volume refused a write (not the table)"
            has "$B" "^FLAT-$f$" && _f "boot 2: $f was refused but came back"
        fi
    done
    echo "  | boot 1: $wrote written, $refused refused"
    [ "$refused" -ge 1 ] || _f "boot 1: no write was refused: the 24-file table did not fill"
    [ "$wrote" -ge 5 ] || _f "boot 1: only $wrote files written"
    has "$A" '^write: failed \(name too long or filesystem full\)$' || _f "boot 1: no refusal line"
    has "$A" '^vfscheck: clean$' || _f "boot 1: vfscheck not clean"
    has "$B" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on virtio: generation [0-9]+, 24 files$' ||
        _f "boot 2: the volume did not mount with exactly 24 files"
    has "$B" 'more than 24 files' && _f "boot 2: the volume holds more files than the table"
    has "$B" '^vfscheck: clean$' || _f "boot 2: vfscheck not clean"
    r="$(first_refused "$1")"
    if [ -n "$r" ]; then
        has "$B" "^wrote [0-9]+ bytes to $r$" || _f "boot 2: $r was refused again after rm f01"
        has "$C" "^FLAT-$r$" || _f "boot 3: $r did not come back"
    fi
    has "$C" '^FLAT-f01$' && _f "boot 3: f01 came back after rm"
    has "$C" '^vfscheck: clean$' || _f "boot 3: vfscheck not clean"
    if grep -aqE 'KERNEL PANIC|EXCEPTION|panicked' <<< "$(printf '%s\n%s\n%s\n' "$A" "$B" "$C")"; then _f "the kernel panicked"; fi
    return "$fail"
}

# Selftest logs: 21 files fit (3 slots taken by the config and seeds).
mk1() { local i k=${1:-21}
    echo "vfsformat: virtio now holds the new file system (AFRIVFS2); 3 files saved onto it"
    for i in $(seq 1 "$N"); do
        echo "afrisovera> write $(nn "$i") FLAT-$(nn "$i")"
        if [ "$i" -le "$k" ]; then echo "wrote 9 bytes to $(nn "$i")"; else echo "write: failed (name too long or filesystem full)"; fi
    done
    echo "vfscheck: clean"; }
mk2() { local i k=${1:-21}
    echo "[vfs] the new file system (AFRIVFS2) mounted on virtio: generation 3, 24 files"
    for i in $(seq 1 "$N"); do
        echo "afrisovera> cat $(nn "$i")"
        if [ "$i" -le "$k" ]; then echo "FLAT-$(nn "$i")"; else echo "cat: no such file: $(nn "$i")"; fi
    done
    echo "vfscheck: clean"; echo "afrisovera> rm f01"; echo "wrote 9 bytes to $(nn $((k+1)))"; }
mk3() { echo "cat: no such file: f01"; echo "FLAT-f22"; echo "vfscheck: clean"; }

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/vfs1-flat-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expect> <a> <b> <c>
        local got
        printf '%s\n' "$3" > "$D/a"; printf '%s\n' "$4" > "$D/b"; printf '%s\n' "$5" > "$D/c"
        if grade "$D/a" "$D/b" "$D/c" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$(mk1)" "$(mk2)" "$(mk3)"
    arm none-refused red "$(mk1 26)" "$(mk2 26)" "$(mk3)"
    arm lost-one red "$(mk1)" "$(mk2 | grep -v '^FLAT-f05$')" "$(mk3)"
    arm refused-came-back red "$(mk1)" "$(mk2; echo FLAT-f25)" "$(mk3)"
    arm too-many-on-disk red "$(mk1)" "$(mk2; echo '[vfs] more than 24 files: f25 is not shown under the flat names')" "$(mk3)"
    arm mount-count red "$(mk1)" "$(mk2 | sed 's/, 24 files$/, 25 files/')" "$(mk3)"
    arm volume-refused red "$(mk1; echo '[vfs] f22 could not be written to the new file system (NoSpace); it is kept in memory')" "$(mk2)" "$(mk3)"
    arm slot-not-reused red "$(mk1)" "$(mk2 | sed '$d')" "$(mk3 | grep -v FLAT-f22)"
    arm removed-came-back red "$(mk1)" "$(mk2)" "$(mk3; echo FLAT-f01)"
    arm check-dirty red "$(mk1)" "$(mk2)" "$(mk3 | sed 's/^vfscheck: clean$/vfscheck: 1 problem(s)/')"
    arm empty red "" "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 11 ]
}

echo "== the flat names' 24-file limit on the new file system (AFR-0011 V3) =="
if ! selftest; then echo "VFS1 FLAT TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "VFS1 FLAT SELFTEST ONLY: no measurement taken"; exit 0; }

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
W="$(mktemp -d "$T/vfs1-flat.XXXXXX")"
IMG="$W/disk.img"
head -c 16777216 /dev/zero > "$IMG"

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
    clean "$log" | grep -aE '^vfsformat|^\[vfs\]|^vfscheck|^write: failed' | sed "s/^/  | $(basename "$log" .log): /"
}

echo "  --- boot 0: vfsformat v1 asks for the owner's code ---"
boot 5580 "$W/b0.log" "vfsformat v1"
CODE="$(clean "$W/b0.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0.log" | tail -20; rm -f "$W"/*.img; echo "VFS1 FLAT TEST FAILED (vfsformat v1 gave no code)"; exit 1; }
echo "  --- boot 1: format, write f01..f$N, sync, vfscheck ---"
cmds=("vfsformat v1 yes $CODE")
for i in $(seq 1 "$N"); do cmds+=("write $(nn "$i") FLAT-$(nn "$i")"); done
boot 5582 "$W/b1.log" "${cmds[@]}" "sync" "vfscheck"
R="$(first_refused "$W/b1.log")"
echo "  --- boot 2: cat each, vfscheck, rm f01, write ${R:-nothing} again, sync ---"
cmds=()
for i in $(seq 1 "$N"); do cmds+=("cat $(nn "$i")"); done
cmds+=("vfscheck" "rm f01")
[ -n "$R" ] && cmds+=("write $R FLAT-$R")
boot 5584 "$W/b2.log" "${cmds[@]}" "sync"
echo "  --- boot 3: f01 gone, ${R:-nothing} there ---"
boot 5586 "$W/b3.log" "cat f01" ${R:+"cat $R"} "vfscheck"

echo "  --- grading ---"
if grade "$W/b1.log" "$W/b2.log" "$W/b3.log"; then
    rm -rf "$W"
    echo "VFS1 FLAT TEST PASSED"
    exit 0
fi
rm -f "$W"/*.img
echo "  logs kept in $W"
echo "VFS1 FLAT TEST FAILED"
exit 1
