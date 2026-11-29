#!/usr/bin/env bash
# AFR-0011 V3 on the PC: the new file system on an NVMe disk, the read-only trial boot, and the removable-disk gate.
#
#   boot 0: a blank 16 MiB NVMe disk claimed, `vfsformat v1` gives the owner's code
#   boot T: the trial switch: `vfsformat v1 yes <code>` refuses (a rollback would hand the disk to an older kernel)
#           and the disk still holds the old format
#   boot 1: `vfsformat v1 yes <code>`, a file written and saved, vfscheck clean
#   boot 2: the boot line says the new file system mounted on nvme; the file comes back
#   boot 3: the rig's vfs1-trial switch (as a U4 trial boot): mounted read-only; a write and a sync save nothing,
#           and the disk image is byte for byte the same before and after
#   boot 4: that disk as a USB stick, no NVMe: the new file system is not mounted from a removable disk; a write and
#           a sync write nothing to it, byte for byte
# Runs the same in an ARM walk and a PC walk: it builds the PC kernel and puts the PC shim on PATH itself.
#   scripts/vfs1-pc-test.sh              # grader selftest, then the QEMU boots
#   scripts/vfs1-pc-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

grade() { # grade <b1> <b2> <b3> <b4> <trial image same: yes|no> <stick image same: yes|no> <bT> <bT disk old: yes|no>
    local fail=0 A B C D E
    _f() { echo "  FAIL: $*"; fail=1; }
    for f in "$1" "$2" "$3" "$4" "$7"; do [ -r "$f" ] || { echo "  FAIL: missing log $f"; return 1; }; done
    A="$(clean "$1")"; B="$(clean "$2")"; C="$(clean "$3")"; D="$(clean "$4")"; E="$(clean "$7")"
    has() { grep -aqE "$2" <<< "$1"; }
    has "$E" '^vfsformat: this is a trial boot of an update; format once the update is kept; nothing written$' ||
        _f "boot T: vfsformat did not refuse on a trial boot"
    has "$E" '^vfsformat: nvme now holds' && _f "boot T: vfsformat formatted on a trial boot"
    [ "$8" = yes ] || _f "boot T: the disk no longer holds the old format"
    has "$A" '^vfsformat: nvme now holds the new file system \(AFRIVFS2\); [0-9]+ files saved onto it$' ||
        _f "boot 1: vfsformat did not format the NVMe disk"
    has "$A" '^vfscheck: clean$' || _f "boot 1: vfscheck not clean"
    has "$B" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on nvme: generation [0-9]+, [0-9]+ files$' ||
        _f "boot 2: the new file system did not mount from NVMe"
    has "$B" '^V1-ON-NVME$' || _f "boot 2: the file did not come back from NVMe"
    has "$C" '^\[vfs\] the new file system \(AFRIVFS2\) mounted on nvme: generation [0-9]+, [0-9]+ files, read-only on this trial boot' ||
        _f "boot 3: the trial boot did not mount read-only"
    has "$C" '^\[vfs\] the new file system is read-only here: nothing saved, the changes stay in memory$' ||
        _f "boot 3: the sync on the trial boot did not say nothing was saved"
    [ "$5" = yes ] || _f "boot 3: the NVMe disk changed on the trial boot"
    has "$D" '^\[vfs\] usb holds the new file system \(AFRIVFS2\); it is not mounted from a removable disk yet' ||
        _f "boot 4: the stick's new file system was not refused as removable"
    has "$D" 'mounted on usb' && _f "boot 4: the new file system was mounted from a USB stick"
    has "$D" '^\[vfs\] this disk holds the new file system, which is not mounted here: nothing written' ||
        _f "boot 4: the sync on the stick did not say nothing was written"
    [ "$6" = yes ] || _f "boot 4: the stick changed"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$(printf '%s\n%s\n%s\n%s\n' "$A" "$B" "$C" "$D")"; then
        _f "the kernel panicked"
    fi
    return "$fail"
}

A1="vfsformat: nvme now holds the new file system (AFRIVFS2); 3 files saved onto it
vfscheck: clean"
B1="[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 2, 3 files
afrisovera> cat a.txt
V1-ON-NVME"
C1="[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 2, 3 files, read-only on this trial boot (nothing is saved until the update is kept)
afrisovera> sync
[vfs] the new file system is read-only here: nothing saved, the changes stay in memory"
T1="afrisovera> vfsformat v1 yes 1234
vfsformat: this is a trial boot of an update; format once the update is kept; nothing written"
D1="[vfs] usb holds the new file system (AFRIVFS2); it is not mounted from a removable disk yet: the files stay in memory and nothing is written to it
afrisovera> sync
[vfs] this disk holds the new file system, which is not mounted here: nothing written, the files stay in memory"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/vfs1-pc-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expect> <a> <b> <c> <d> <same3> <same4> [<t> <t old>]
        local got
        printf '%s\n' "$3" > "$D/a"; printf '%s\n' "$4" > "$D/b"; printf '%s\n' "$5" > "$D/c"; printf '%s\n' "$6" > "$D/d"
        printf '%s\n' "${9-$T1}" > "$D/t"
        if grade "$D/a" "$D/b" "$D/c" "$D/d" "$7" "$8" "$D/t" "${10-yes}" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$A1" "$B1" "$C1" "$D1" yes yes
    arm not-formatted red "$(printf '%s\n' "$A1" | grep -v '^vfsformat')" "$B1" "$C1" "$D1" yes yes
    arm not-mounted red "$A1" "$(printf '%s\n' "$B1" | grep -v mounted)" "$C1" "$D1" yes yes
    arm trial-writable red "$A1" "$B1" "$(printf '%s\n' "$C1" | sed 's/, read-only on this trial boot.*//')" "$D1" yes yes
    arm trial-saved red "$A1" "$B1" "$(printf '%s\n' "$C1" | grep -v 'read-only here')" "$D1" yes yes
    arm trial-disk-changed red "$A1" "$B1" "$C1" "$D1" no yes
    arm stick-mounted red "$A1" "$B1" "$C1" "[vfs] the new file system (AFRIVFS2) mounted on usb: generation 2, 3 files" yes yes
    arm stick-written red "$A1" "$B1" "$C1" "$(printf '%s\n' "$D1" | grep -v 'not mounted here')" yes yes
    arm stick-changed red "$A1" "$B1" "$C1" "$D1" yes no
    arm trial-formatted red "$A1" "$B1" "$C1" "$D1" yes yes "vfsformat: nvme now holds the new file system (AFRIVFS2); 3 files saved onto it" no
    arm trial-no-refusal red "$A1" "$B1" "$C1" "$D1" yes yes "afrisovera> vfsformat v1 yes 1234" yes
    arm trial-disk-not-old red "$A1" "$B1" "$C1" "$D1" yes yes "$T1" no
    arm empty red "" "" "" "" no no "" no
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 13 ]
}

echo "== the new file system on the PC: NVMe, trial boot, removable gate (AFR-0011 V3) =="
if ! selftest; then echo "VFS1 PC TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "VFS1 PC SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "VFS1 PC TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -1
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "VFS1 PC TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/vfs1-pc.XXXXXX")"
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
    clean "$log" | grep -aE '^vfsformat|^\[vfs\]|^vfscheck|V1-ON-NVME|^\[blk\]|^claimdisk' | sed "s/^/  | $(basename "$log" .log): /"
}
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afri01,drive=d0"

echo "  --- boot 0: claimdisk nvme, vfsformat v1 asks for the code ---"
boot 5570 "$W/b0.log" "$NVME" "" "claimdisk nvme" "vfsformat v1"
CODE="$(clean "$W/b0.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
[ -n "$CODE" ] || { clean "$W/b0.log" | tail -20; rm -f "$W"/*.img; echo "VFS1 PC TEST FAILED (vfsformat v1 gave no code)"; exit 1; }
echo "  --- boot T: the trial switch: vfsformat v1 yes $CODE must refuse ---"
TRIAL="-fw_cfg name=opt/afrisovera/vfs1-trial,string=1"
boot 5568 "$W/bT.log" "$NVME" "$TRIAL" "vfsformat v1 yes $CODE"
oldT=no; [ "$(head -c 8 "$IMG")" = AFRIVFS1 ] && oldT=yes
echo "  --- boot 1: vfsformat v1 yes $CODE, a file, sync, vfscheck ---"
boot 5572 "$W/b1.log" "$NVME" "" "vfsformat v1 yes $CODE" "write a.txt V1-ON-NVME" "sync" "vfscheck"
echo "  --- boot 2: the same NVMe disk ---"
boot 5574 "$W/b2.log" "$NVME" "" "cat a.txt"
echo "  --- boot 3: the trial switch: read-only ---"
before="$(md5sum < "$IMG")"
boot 5576 "$W/b3.log" "$NVME" "$TRIAL" "write b.txt TRIAL" "sync"
after="$(md5sum < "$IMG")"
same3=no; [ "$before" = "$after" ] && same3=yes
echo "  --- boot 4: the same disk as a USB stick, no NVMe ---"
cp "$IMG" "$W/stick.img"
sbefore="$(md5sum < "$W/stick.img")"
STICK="-drive file=$W/stick.img,if=none,format=raw,id=d0 -device qemu-xhci,id=xhci -device usb-storage,drive=d0,bus=xhci.0"
boot 5578 "$W/b4.log" "$STICK" "" "write c.txt STICK" "sync"
safter="$(md5sum < "$W/stick.img")"
same4=no; [ "$sbefore" = "$safter" ] && same4=yes
echo "  | trial disk unchanged: $same3; stick unchanged: $same4; old format after the trial vfsformat: $oldT"

echo "  --- grading ---"
if grade "$W/b1.log" "$W/b2.log" "$W/b3.log" "$W/b4.log" "$same3" "$same4" "$W/bT.log" "$oldT"; then
    rm -rf "$W"
    echo "VFS1 PC TEST PASSED"
    exit 0
fi
rm -f "$W"/*.img
echo "  logs kept in $W"
echo "VFS1 PC TEST FAILED"
exit 1
