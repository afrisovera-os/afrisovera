#!/usr/bin/env bash
# AFR-0011 V3: the new file system's memory check (the architect's rule: the measured peak, 2,355,624 B, plus 25%
# must be free, or nothing is done). The PC rig's `vfs1-heapshort` switch (fw_cfg) makes the check see 1 MiB free.
#
#   boot 0: a blank 16 MiB NVMe disk claimed, `vfsformat v1` gives the owner's code
#   boot 1: switch on: `vfsformat v1 yes <code>` refuses for memory; the disk still holds the old format
#   boot 2: switch off: format, a file written and saved
#   boot 3: switch on: the mount refuses for memory; a write and a sync write nothing (byte for byte)
#   boot 4: switch off: the volume mounts and the file from boot 2 is there, the one from boot 3 is not
# Runs the same in an ARM walk and a PC walk: it builds the PC kernel and puts the PC shim on PATH itself.
#   scripts/vfs1-heap-test.sh              # grader selftest, then the QEMU boots
#   scripts/vfs1-heap-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

grade() { # grade <b1> <b2> <b3> <b4> <boot 1 disk same: yes|no> <boot 3 disk same: yes|no>
    local fail=0 A B C D
    _f() { echo "  FAIL: $*"; fail=1; }
    for f in "$1" "$2" "$3" "$4"; do [ -r "$f" ] || { echo "  FAIL: missing log $f"; return 1; }; done
    A="$(clean "$1")"; B="$(clean "$2")"; C="$(clean "$3")"; D="$(clean "$4")"
    has() { grep -aqE "$2" <<< "$1"; }
    has "$A" '^vfsformat: not enough memory for the new file system \(1024 KiB free\); nothing written$' ||
        _f "boot 1: vfsformat did not refuse for memory"
    has "$A" '^vfsformat: nvme now holds' && _f "boot 1: vfsformat formatted with memory short"
    [ "$5" = yes ] || _f "boot 1: the disk is no longer AfriSovera's old format although vfsformat refused"
    has "$B" '^vfsformat: nvme now holds the new file system \(AFRIVFS2\); [0-9]+ files saved onto it$' ||
        _f "boot 2: vfsformat did not format with the switch off"
    has "$C" '^\[vfs\] not enough memory to mount the new file system \(1024 KiB free, [0-9]+ KiB needed\): the files stay in memory and nothing is written to the disk$' ||
        _f "boot 3: the mount did not refuse for memory"
    has "$C" 'mounted on nvme' && _f "boot 3: the volume mounted with memory short"
    has "$C" '^\[vfs\] this disk holds the new file system, which is not mounted here: nothing written' ||
        _f "boot 3: the sync did not say nothing was written"
    [ "$6" = yes ] || _f "boot 3: the disk changed although the mount refused"
    has "$D" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on nvme: generation [0-9]+, [0-9]+ files$' ||
        _f "boot 4: the volume did not mount with the switch off"
    has "$D" '^V1-HEAP$' || _f "boot 4: the file from boot 2 did not come back"
    has "$D" '^LOST-HEAP$' && _f "boot 4: a file written with the volume not mounted reached it"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$(printf '%s\n%s\n%s\n%s\n' "$A" "$B" "$C" "$D")"; then
        _f "the kernel panicked"
    fi
    return "$fail"
}

A1="vfsformat: not enough memory for the new file system (1024 KiB free); nothing written"
B1="vfsformat: nvme now holds the new file system (AFRIVFS2); 3 files saved onto it"
C1="[vfs] not enough memory to mount the new file system (1024 KiB free, 2875 KiB needed): the files stay in memory and nothing is written to the disk
afrisovera> sync
[vfs] this disk holds the new file system, which is not mounted here: nothing written, the files stay in memory"
D1="[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 2, 4 files
afrisovera> cat a.txt
V1-HEAP
afrisovera> cat b.txt
cat: no such file: b.txt"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/vfs1-heap-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expect> <a> <b> <c> <d> <same1> <same3>
        local got
        printf '%s\n' "$3" > "$D/a"; printf '%s\n' "$4" > "$D/b"; printf '%s\n' "$5" > "$D/c"; printf '%s\n' "$6" > "$D/d"
        if grade "$D/a" "$D/b" "$D/c" "$D/d" "$7" "$8" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$A1" "$B1" "$C1" "$D1" yes yes
    arm format-not-refused red "$B1" "$B1" "$C1" "$D1" yes yes
    arm format-disk-changed red "$A1" "$B1" "$C1" "$D1" no yes
    arm no-format red "$A1" "" "$C1" "$D1" yes yes
    arm mount-not-refused red "$A1" "$B1" "[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 2, 4 files" "$D1" yes yes
    arm mount-disk-changed red "$A1" "$B1" "$C1" "$D1" yes no
    arm no-remount red "$A1" "$B1" "$C1" "$(printf '%s\n' "$D1" | grep -v mounted)" yes yes
    arm file-lost red "$A1" "$B1" "$C1" "$(printf '%s\n' "$D1" | grep -v '^V1-HEAP$')" yes yes
    arm short-write-landed red "$A1" "$B1" "$C1" "$D1
LOST-HEAP" yes yes
    arm empty red "" "" "" "" no no
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 10 ]
}

echo "== the new file system's memory check (AFR-0011 V3) =="
if ! selftest; then echo "VFS1 HEAP TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "VFS1 HEAP SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "VFS1 HEAP TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -1
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "VFS1 HEAP TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/vfs1-heap.XXXXXX")"
IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"

boot() { # boot <serial port> <log> <disk args> <extra args> <shell commands...>
    local sp=$1 log=$2 disk=$3 extra=$4; shift 4
    # shellcheck disable=SC2086
    qemu-system-aarch64 -M virt -m 256M -display none $disk $extra \
        -serial "tcp:127.0.0.1:$sp,server,nowait" -qmp "tcp:127.0.0.1:$((sp+1)),server,nowait" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py "$sp" "$((sp+1))" "$W/shot.png" "$@" > "$log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    clean "$log" | grep -aE '^vfsformat|^\[vfs\]|V1-HEAP|LOST-HEAP|^claimdisk' | sed "s/^/  | $(basename "$log" .log): /"
}
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afri01,drive=d0"
SHORT="-fw_cfg name=opt/afrisovera/vfs1-heapshort,string=1"

echo "  --- boot 0: claimdisk nvme, vfsformat v1 asks for the code ---"
boot 5590 "$W/b0.log" "$NVME" "" "claimdisk nvme" "vfsformat v1"
CODE="$(clean "$W/b0.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0.log" | tail -20; rm -f "$W"/*.img; echo "VFS1 HEAP TEST FAILED (vfsformat v1 gave no code)"; exit 1; }
echo "  --- boot 1: memory short: vfsformat v1 yes $CODE ---"
# the old format's own boot save writes the disk (the boot counter), so "unchanged" here means still AFRIVFS1
boot 5592 "$W/b1.log" "$NVME" "$SHORT" "vfsformat v1 yes $CODE"
same1=no; [ "$(head -c 8 "$IMG")" = AFRIVFS1 ] && same1=yes
echo "  --- boot 2: memory as it is: format, a file, sync ---"
boot 5594 "$W/b2.log" "$NVME" "" "vfsformat v1 yes $CODE" "write a.txt V1-HEAP" "sync"
echo "  --- boot 3: memory short: the mount refuses; a write and a sync ---"
before="$(md5sum < "$IMG")"
boot 5596 "$W/b3.log" "$NVME" "$SHORT" "write b.txt LOST-HEAP" "sync"
same3=no; [ "$before" = "$(md5sum < "$IMG")" ] && same3=yes
echo "  --- boot 4: memory as it is: the volume again ---"
boot 5598 "$W/b4.log" "$NVME" "" "cat a.txt" "cat b.txt"
echo "  | boot 1 disk unchanged: $same1; boot 3 disk unchanged: $same3"

echo "  --- grading ---"
if grade "$W/b1.log" "$W/b2.log" "$W/b3.log" "$W/b4.log" "$same1" "$same3"; then
    rm -rf "$W"
    echo "VFS1 HEAP TEST PASSED"
    exit 0
fi
rm -f "$W"/*.img
echo "  logs kept in $W"
echo "VFS1 HEAP TEST FAILED"
exit 1
