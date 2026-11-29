#!/usr/bin/env bash
# Universal Class Drivers Slice 4 (UNIVERSAL_CLASS_DRIVERS_PLAN.md Section 3.2, ARCHITECT_REVIEWS 26 Nov 2026):
# `10ec:522a` Realtek RTS522A PCIe card reader (`pc/rtsx.rs` + `#![forbid(unsafe_code)]` `pc/rtsx_proto.rs`):
# - Quiet absent-controller / empty-slot probe (`A0-5`) on QEMU q35 (`lssd`, `rtsx`, zero `[rtsx]` boot spam,
#   `rtsx-sd` NOT registered in `devices`);
# - Thorough mock-MMIO/ring `rtsx selftest` (8 cases: SDHC/SDSC `CMD0/8/41/2/3/9/7` init, `A0-3` first-8-blocks
#   `CMD17` FIFO vs `CMD18` DMA parity & mismatch fallback, `A0-2` foreign FAT/MBR write refusal, `SD_WP` write-protect
#   refusal, U4 `trial` read-only refusal, `> 4 GiB` DMA address refusal, removable `raw_info` refusal, claimed blank
#   write + read-back);
# - `installdisk sd` removable-media refusal (`gpt.rs`);
# - `hwscan PCI\VEN_10EC&DEV_522A` -> `rtsx-sd drives it`, `hwscan drivers` -> `0 without a match table`.
#
#   scripts/pc-rtsx-test.sh              # grader selftest, then QEMU q35 boot
#   scripts/pc-rtsx-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

clean() { tr -d '\r' < "$1" 2> /dev/null | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g'; }

answer() { # answer <text> <command>
    C="afrisovera> $2" awk '$0 == ENVIRON["C"] {on = 1; next} /^afrisovera> / {on = 0} on' <<< "$1"
}

grade() { # grade <serial log>
    local fail=0 S G D
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(clean "$1")"
    has() { grep -aqE "$1" <<< "$S"; }
    has '^\[pc\] MANSA-PC BOOT OK$' || _f "boot did not reach MANSA-PC BOOT OK"
    grep -aqE '^\[rtsx\]' <<< "$S" && _f "rtsx printed boot noise when 10ec:522a is absent"
    has '^sd: no SDHCI card reader on PCI \(a USB card reader shows up as USB storage: lsusb\)$' ||
        _f "lssd did not print quiet absent-reader line"
    has '^sd: no Realtek RTS522A PCIe card reader on PCI \(not yet tried on real hardware\)$' ||
        _f "rtsx did not print quiet absent-reader line with hardware disclosure"
    has '^rtsx selftest: 8 of 8 passed \(not yet tried on real hardware\)$' ||
        _f "rtsx selftest did not pass 8 of 8"
    grep -aqE '^rtsx selftest: .* FAILED' <<< "$S" && _f "an rtsx selftest arm failed"
    has '^rtsx selftest: A0-2 foreign FAT/MBR write refusal: ok$' || _f "missing A0-2 foreign FS refusal proof"
    has '^rtsx selftest: SD_WP hardware write-protect refusal: ok$' || _f "missing SD_WP refusal proof"
    has '^rtsx selftest: > 4 GiB DMA address refusal: ok$' || _f "missing > 4 GiB DMA refusal proof"
    has '^installdisk: REFUSED: SD cards are removable media and cannot be used for installdisk; nothing written$' ||
        _f "installdisk sd was not refused as removable media"
    G="$(answer "$S" 'hwscan PCI\VEN_10EC&DEV_522A')"
    grep -aqxE 'hwscan: pci 10ec:522a is Realtek RTS522A PCIe card reader: rtsx-sd drives it' <<< "$G" ||
        _f "hwscan PCI\\VEN_10EC&DEV_522A did not resolve rtsx-sd"
    G="$(answer "$S" 'hwscan drivers')"
    grep -aqE '  driver rtsx-sd:' <<< "$G" &&
        _f "hwscan drivers unexpectedly listed rtsx-sd when 10ec:522a is absent"
    grep -aqxE 'hwscan: [1-9][0-9]* registered driver\(s\), 0 without a match table' <<< "$G" ||
        _f "hwscan drivers reported unbound registered driver"
    D="$(answer "$S" 'devices')"
    grep -aqE '^rtsx-sd ' <<< "$D" && _f "rtsx-sd unexpectedly registered in devices on QEMU without 10ec:522a"
    if grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S"; then _f "the kernel panicked"; fi
    return "$fail"
}

GREEN="[pc] MANSA-PC BOOT OK
afrisovera> lssd
sd: no SDHCI card reader on PCI (a USB card reader shows up as USB storage: lsusb)
afrisovera> rtsx
sd: no Realtek RTS522A PCIe card reader on PCI (not yet tried on real hardware)
afrisovera> rtsx selftest
rtsx selftest: card init CMD0/8/41/2/3/9/7 (SDHC + SDSC): ok
rtsx selftest: A0-3 single-vs-DMA parity & mismatch fallback: ok
rtsx selftest: A0-2 foreign FAT/MBR write refusal: ok
rtsx selftest: SD_WP hardware write-protect refusal: ok
rtsx selftest: trial read-only refusal: ok
rtsx selftest: > 4 GiB DMA address refusal: ok
rtsx selftest: removable raw_info refusal & controller invariant: ok
rtsx selftest: claimed blank mock card write + read-back: ok
rtsx selftest: 8 of 8 passed (not yet tried on real hardware)
afrisovera> installdisk sd
installdisk: REFUSED: SD cards are removable media and cannot be used for installdisk; nothing written
afrisovera> hwscan PCI\\VEN_10EC&DEV_522A
hwscan: pci 10ec:522a is Realtek RTS522A PCIe card reader: rtsx-sd drives it
afrisovera> hwscan drivers
hwscan: registered drivers and how each finds its device
  driver gop-display: fixed place (CPU, firmware or legacy port): no bus id
hwscan: 10 registered driver(s), 0 without a match table
afrisovera> devices
gop-display        display    0x0000000000  OK"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-rtsx-selftest.XXXXXX")" || return 1
    arm() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade "$D/s" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    g() { printf '%s\n' "$GREEN" | sed "$1"; }
    echo "  --- grader selftest (no QEMU) ---"
    arm model-green green "$GREEN"
    arm crlf green "$(printf '%s\n' "$GREEN" | sed 's/$/\r/')"
    arm noisy-boot red "$(printf '[rtsx] 10ec:522a skipped\n%s\n' "$GREEN")"
    arm missing-lssd red "$(g '/^sd: no SDHCI/d')"
    arm missing-disclosure red "$(g 's/ (not yet tried on real hardware)//')"
    arm selftest-short red "$(g 's/8 of 8 passed/7 of 8 passed/')"
    arm selftest-failed red "$(g 's/A0-2 foreign FAT\/MBR write refusal: ok/A0-2 foreign FAT\/MBR write refusal: FAILED/')"
    arm installdisk-sd-allowed red "$(g 's/installdisk: REFUSED:.*/installdisk: writing/')"
    arm hwscan-522a-missing red "$(g 's/rtsx-sd drives it/missing, no driver in AfriSovera yet/')"
    arm unbound-driver red "$(g 's/0 without a match table/1 without a match table/')"
    arm rtsx-registered-absent red "$(printf '%s\nrtsx-sd            storage    0x0000000000  OK\n' "$GREEN")"
    arm panic red "$(printf '%s\nKERNEL PANIC\n' "$GREEN")"
    arm empty red ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 13 ]
}

echo "== PC Universal Class Drivers Slice 4 (10ec:522a Realtek RTS522A PCIe Card Reader) =="
if ! selftest; then echo "PC RTSX TEST FAILED (grader selftest); no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC RTSX SELFTEST ONLY; no measurement taken"; exit 0; }
awk '/asili::register\("rtsx-sd"/{reg=NR} /cpu::sti\(\)/{sti=NR} END{exit !(reg && sti && reg < sti)}' kernel/src/pc/main.rs || {
    echo "PC RTSX TEST FAILED (rtsx-sd must be registered before cpu::sti() in kernel/src/pc/main.rs)"
    exit 1
}

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC RTSX TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
PY=python3; command -v python3 > /dev/null || PY=python
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC RTSX TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"

REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""; VARS=""
for d in "$QDIR/../share/qemu" "$QDIR/share" /usr/share/qemu; do
    if [ -z "$OVMF" ] && [ -r "$d/edk2-x86_64-code.fd" ] && [ -r "$d/edk2-i386-vars.fd" ]; then
        OVMF="$d/edk2-x86_64-code.fd"; VARS="$d/edk2-i386-vars.fd"; fi
done
for f in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd; do
    if [ -z "$OVMF" ] && [ -r "$f" ] && [ -r "${f/CODE/VARS}" ]; then OVMF="$f"; VARS="${f/CODE/VARS}"; fi
done
[ -n "$OVMF" ] || { echo "PC RTSX TEST FAILED (harness: no x86-64 UEFI firmware with VARS)"; exit 1; }

W="$(mktemp -d "$T/pc-rtsx.XXXXXX")"
cp "$VARS" "$W/vars.fd"
mkdir -p "$W/stick/EFI/BOOT"
cp "$PC_EFI" "$W/stick/EFI/BOOT/BOOTX64.EFI"

echo "  --- boot: q35 without 10ec:522a; lssd, rtsx, rtsx selftest, installdisk sd, hwscan, devices ---"
"$REALQ" -M q35 -m 256M -display none -nic none \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$(winpath "$OVMF")" \
    -drive "if=pflash,format=raw,unit=1,file=$(winpath "$W/vars.fd")" \
    -drive "format=raw,file=fat:rw:$(winpath "$W/stick")" \
    -serial "tcp:127.0.0.1:5660,server,nowait" -qmp "tcp:127.0.0.1:5661,server,nowait" &
Q=$!
AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" "$PY" scripts/shell-demo.py 5660 5661 "$W/shot.png" \
    lssd rtsx "rtsx selftest" "installdisk sd" \
    'hwscan PCI\VEN_10EC&DEV_522A' "hwscan drivers" devices > "$W/boot.log" 2>&1
kill "$Q" 2> /dev/null
wait "$Q" 2> /dev/null
tr -d '\r' < "$W/boot.log" | grep -aE '^sd:|^rtsx|^installdisk|^hwscan|^  driver|^rtsx-sd|^afrisovera>' | sed 's/^/  | /'

echo "  --- grading ---"
if grade "$W/boot.log"; then
    rm -rf "$W"
    echo "PC RTSX TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC RTSX TEST FAILED"
exit 1
