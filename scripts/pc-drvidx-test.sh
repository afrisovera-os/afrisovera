#!/usr/bin/env bash
# DRV-AI-2 Slice 3 (AFR-0002): signed MANIFEST.idx (AFRIDRV1) verifier, Slice 3 execution firewall,
# anonymous missing-drivers.req allowlist, and removable-stick confirmation gate.
#
#   scripts/pc-drvidx-test.sh              # grader + builder selftest, then QEMU stick boots
#   scripts/pc-drvidx-test.sh --selftest   # selftest only (no QEMU)
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
SERIAL=DRVIDXSER7
MAC=52:54:00:12:34:88

answer() { # answer <text> <command>
    C="afrisovera> $2" awk '$0 == ENVIRON["C"] {on = 1; next} /^afrisovera> / {on = 0} on' <<< "$1"
}

grade_good1() {
    local fail=0 S C E
    _f() { echo "  FAIL(good1): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL(good1): missing log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    C="$(answer "$S" "hwscan catalog")"
    grep -aqx 'hwscan catalog: signed by the DEMO driver catalog key: a test build, never a real catalog' <<< "$C" || _f "no demo-key notice"
    grep -aqx 'hwscan catalog: MANIFEST.idx sequence 5, 5 entry(ies) verified (read-only metadata; execution disabled in Slice 3)' <<< "$C" || _f "no verified seq 5 line"
    grep -aqxE '  match pci [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] 10ec:8029: ne2000-rtl8029\.asili \(asili-v1, 49152 bytes, exact-id\): read-only catalog match \(not loaded\)' <<< "$C" || _f "exact PCI match missing or did not beat class"
    grep -aq 'generic-eth-class\.asili' <<< "$C" && _f "generic-eth-class beat or leaked alongside exact RTL8029 match"
    grep -aqxE '  match usb 08e6:4433: ccid-smartcard\.asili \(asili-v1, 40960 bytes, exact-id\): read-only catalog match \(not loaded\)' <<< "$C" || _f "exact USB match missing or did not beat class"
    grep -aq 'usb-ccid-class-hint' <<< "$C" && _f "usb-ccid-class-hint beat exact CCID match"
    grep -aqE 'executed|loaded into memory' <<< "$C" && _f "catalog tried to load or execute a package"
    E="$(answer "$S" "hwscan export-req")"
    grep -aqx 'hwscan export-req: preview of missing-drivers.req (anonymous IDs only; no serials, MACs, BSSIDs, or files):' <<< "$E" || _f "no export-req preview header"
    grep -aqx '  AFRISOVERA MISSING DRIVERS REQUEST 1' <<< "$E" || _f "no request header in preview"
    grep -aqx '  arch: x86_64' <<< "$E" || _f "no arch line in preview"
    grep -aqE '^hwscan export-req: nothing written yet\. To do it, type exactly: hwscan export-req yes [0-9a-f]{4}$' <<< "$E" || _f "no confirmation prompt"
    grep -aqi "$SERIAL" <<< "$E" && _f "NVMe serial leaked into export-req preview"
    grep -aqiE '([0-9a-f]{2}:){5}[0-9a-f]{2}' <<< "$E" && _f "MAC address leaked into export-req preview"
    local EBAD
    EBAD="$(answer "$S" "hwscan export-req yes zzzz")"
    grep -aqx 'hwscan export-req: that code does not fit this EFI partition as it is now; nothing written' <<< "$EBAD" || _f "bad confirmation code was not refused"
    grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "kernel panicked"
    return "$fail"
}

grade_good2() {
    local fail=0 S req="$2"
    _f() { echo "  FAIL(good2): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL(good2): missing log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    grep -aqE '^hwscan export-req: SAVED \\AFREPORT\\1\.REQ \([0-9]+ bytes\), read back the same; [0-9]+ KiB free on the stick$' <<< "$S" || _f "missing SAVED 1.REQ line"
    grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "kernel panicked"
    [ -r "$req" ] || { echo "  FAIL(good2): missing extracted $req"; return 1; }
    python3 - "$req" "$SERIAL" "$MAC" <<'PY' || fail=1
import re, sys
path, serial, mac = sys.argv[1:4]
raw = open(path, "rb").read()
text = raw.decode("utf-8", "strict")
lines = text.splitlines()
bad = []
if not text.endswith("\n"):
    bad.append("missing trailing newline")
if len(lines) < 4 or lines[0] != "AFRISOVERA MISSING DRIVERS REQUEST 1":
    bad.append("bad header")
if len(lines) >= 2 and lines[1] not in ("arch: x86_64", "arch: aarch64"):
    bad.append(f"bad arch line: {lines[1]!r}")
stage = 0
for ln in lines[2:]:
    if ln == "pci_ids:" and stage == 0:
        stage = 1
    elif ln == "usb_ids:" and stage == 1:
        stage = 2
    elif ln == "acpi_ids:" and stage == 2:
        stage = 3
    elif stage == 1 and re.fullmatch(r"  pci [0-9a-f]{4}:[0-9a-f]{4} class=[0-9a-f]{6} rev=[0-9a-f]{2}", ln):
        continue
    elif stage == 2 and re.fullmatch(r"  usb [0-9a-f]{4}:[0-9a-f]{4} class=[0-9a-f]{6} rev=[0-9a-f]{2}", ln):
        continue
    elif stage == 3 and re.fullmatch(r"  acpi [A-Z0-9_]{4,9}", ln):
        continue
    else:
        bad.append(f"disallowed allowlist line stage={stage}: {ln!r}")
if stage != 3:
    bad.append(f"incomplete sections stage={stage}")
if serial.lower() in text.lower():
    bad.append("NVMe serial leaked")
if mac.lower() in text.lower() or re.search(r"([0-9a-fA-F]{2}[:-]){5}[0-9a-fA-F]{2}", text):
    bad.append("MAC or BD_ADDR leaked")
for forbid in ("serial", "smbios", "bssid", "ssid", "bd_addr", "bootx64"):
    if forbid in text.lower():
        bad.append(f"forbidden token {forbid!r} present")
if not any("10ec:8029" in ln for ln in lines):
    bad.append("missing 10ec:8029 tuple")
if not any("08e6:4433" in ln for ln in lines):
    bad.append("missing 08e6:4433 tuple")
for b in bad:
    print("  FAIL(req):", b)
sys.exit(1 if bad else 0)
PY
    return "$fail"
}

grade_refused() {
    local fail=0 S want="$2" who="$3"
    _f() { echo "  FAIL($who): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL($who): missing log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    grep -aqE "$want" <<< "$S" || _f "expected refusal line not found: $want"
    grep -aqE 'verified \(read-only|hwscan export-req: SAVED' <<< "$S" && _f "accepted or wrote despite refusal condition"
    grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "kernel panicked"
    return "$fail"
}

selftest() {
    echo "  --- tool selftest (no QEMU) ---"
    python3 tools/drv/mk_manifest_idx.py --selftest || return 1

    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-drvidx-selftest.XXXXXX")" || return 1
    local GOOD1="afrisovera> hwscan catalog
hwscan catalog: signed by the DEMO driver catalog key: a test build, never a real catalog
hwscan catalog: MANIFEST.idx sequence 5, 5 entry(ies) verified (read-only metadata; execution disabled in Slice 3)
  match pci 00:03.0 10ec:8029: ne2000-rtl8029.asili (asili-v1, 49152 bytes, exact-id): read-only catalog match (not loaded)
  match usb 08e6:4433: ccid-smartcard.asili (asili-v1, 40960 bytes, exact-id): read-only catalog match (not loaded)
hwscan catalog: 2 matching catalog entry(ies) for un-driven devices
afrisovera> hwscan export-req
hwscan export-req: preview of missing-drivers.req (anonymous IDs only; no serials, MACs, BSSIDs, or files):
  AFRISOVERA MISSING DRIVERS REQUEST 1
  arch: x86_64
  pci_ids:
    pci 10ec:8029 class=020000 rev=00
  usb_ids:
    usb 08e6:4433 class=0b0000 rev=00
  acpi_ids:
hwscan export-req: nothing written yet. To do it, type exactly: hwscan export-req yes 1a2b
afrisovera> hwscan export-req yes zzzz
hwscan export-req: that code does not fit this EFI partition as it is now; nothing written
afrisovera> "
    local GOOD2="afrisovera> hwscan export-req yes 1a2b
hwscan export-req: SAVED \\AFREPORT\\1.REQ (160 bytes), read back the same; 500000 KiB free on the stick
afrisovera> "
    local GOODREQ=$'AFRISOVERA MISSING DRIVERS REQUEST 1\narch: x86_64\npci_ids:\n  pci 10ec:8029 class=020000 rev=00\nusb_ids:\n  usb 08e6:4433 class=0b0000 rev=00\nacpi_ids:\n'
    printf '%s' "$GOODREQ" > "$D/good.req"

    arm1() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade_good1 "$D/s" > "$D/l" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass + 1)); echo "    arm $1: $got OK"
        else bad=$((bad + 1)); echo "    arm $1: $got expected $2"; sed 's/^/      /' "$D/l"; fi
    }
    arm2() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade_good2 "$D/s" "$4" > "$D/l" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass + 1)); echo "    arm $1: $got OK"
        else bad=$((bad + 1)); echo "    arm $1: $got expected $2"; sed 's/^/      /' "$D/l"; fi
    }
    arm_ref() {
        local got
        printf '%s\n' "$3" > "$D/s"
        if grade_refused "$D/s" "$4" "$1" > "$D/l" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass + 1)); echo "    arm $1: $got OK"
        else bad=$((bad + 1)); echo "    arm $1: $got expected $2"; sed 's/^/      /' "$D/l"; fi
    }

    echo "  --- grader selftest (no QEMU) ---"
    arm1 good1-green green "$GOOD1"
    arm1 good1-crlf green "$(printf '%s\n' "$GOOD1" | sed 's/$/\r/')"
    arm1 good1-no-demo red "$(sed '/DEMO driver catalog key/d' <<< "$GOOD1")"
    arm1 good1-class-beat red "$(sed 's/ne2000-rtl8029\.asili/generic-eth-class.asili/' <<< "$GOOD1")"
    arm1 good1-loaded red "$(sed 's/(not loaded)/(loaded into memory)/' <<< "$GOOD1")"
    arm1 good1-serial red "$(sed "s/pci_ids:/pci_ids:\n  serial=$SERIAL/" <<< "$GOOD1")"
    arm1 good1-mac red "$(sed "s/pci_ids:/pci_ids:\n  mac=$MAC/" <<< "$GOOD1")"
    arm1 good1-panic red "$(printf '%s\nKERNEL PANIC\n' "$GOOD1")"

    printf '%s' "${GOODREQ}  serial=${SERIAL}"$'\n' > "$D/bad_serial.req"
    printf '%s' "${GOODREQ}  bssid=aa:bb:cc:dd:ee:ff"$'\n' > "$D/bad_bssid.req"
    printf '%s' "${GOODREQ}  ssid=OfficeNet"$'\n' > "$D/bad_ssid.req"
    printf '%s' "${GOODREQ}  bd_addr=11:22:33:44:55:66"$'\n' > "$D/bad_bd.req"
    arm2 good2-green green "$GOOD2" "$D/good.req"
    arm2 good2-serial red "$GOOD2" "$D/bad_serial.req"
    arm2 good2-bssid red "$GOOD2" "$D/bad_bssid.req"
    arm2 good2-ssid red "$GOOD2" "$D/bad_ssid.req"
    arm2 good2-bdaddr red "$GOOD2" "$D/bad_bd.req"

    arm_ref refused-badsig green "hwscan catalog: REFUSED: Ed25519 signature check failed" '^hwscan catalog: REFUSED: Ed25519 signature check failed$'
    arm_ref refused-accepted red "hwscan catalog: 5 entry(ies) verified (read-only metadata)" '^hwscan catalog: REFUSED:'
    arm_ref refused-seq0 green "hwscan catalog: REFUSED: catalog sequence 0 is forbidden" '^hwscan catalog: REFUSED: catalog sequence 0 is forbidden$'
    arm_ref refused-internal green "hwscan export-req: AfriSovera started from disk (not a USB stick), and hwscan export-req writes only to the USB stick it started from; nothing written." '^hwscan export-req: AfriSovera started from .* \(not a USB stick\)'

    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 17 ]
}

echo "== DRV-AI-2 Slice 3 catalog and export-req check =="
if ! selftest; then echo "PC DRVIDX TEST FAILED (selftest); no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC DRVIDX SELFTEST ONLY; no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC DRVIDX TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC DRVIDX TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-drvidx.XXXXXX")"
: > "$W/nv.img" && truncate -s 1M "$W/nv.img"
fail=0
_f() { echo "  FAIL: $*"; fail=1; }

make_stick() { # make_stick <img out> <manifest path or NONE>
    python3 - "$1" "$PC_EFI" "$2" <<'PY'
import os, struct, sys
sys.path.insert(0, os.path.join(os.getcwd(), "scripts", "lib"))
import fat32img
img, efi, cat = sys.argv[1:4]
total_disk = 512 * 1024 * 1024 // fat32img.SECTOR
part = 2048
total = total_disk - part
with open(img, "wb") as f:
    f.truncate(total_disk * fat32img.SECTOR)
    mbr = bytearray(fat32img.SECTOR)
    struct.pack_into("<BBBBBBBBII", mbr, 446, 0, 0, 0, 0, 0x0C, 0, 0, 0, part, total)
    mbr[510:512] = b"\x55\xAA"
    f.seek(0)
    f.write(mbr)
    b = fat32img.Builder(f, part, total, fat16=False)
    b.add("EFI/BOOT/BOOTX64.EFI", open(efi, "rb").read())
    if cat != "NONE":
        b.add("MANIFEST.idx", open(cat, "rb").read())
    b.finish(False)
PY
}

boot() { # boot <name> <stick img> <usb|internal> <ro on|off> <cmds...>
    local name="$1" img="$2" from="$3" ro="$4"
    shift 4
    local bi="" extra=()
    if [ "$from" = usb ]; then
        bi=",bootindex=0"
    else
        mkdir -p "$W/esp2/EFI/BOOT" && cp "$PC_EFI" "$W/esp2/EFI/BOOT/BOOTX64.EFI"
        extra=(-drive "if=none,id=esp2,format=raw,file=fat:rw:$W/esp2" -device "ide-hd,drive=esp2,bus=ide.2,bootindex=0")
        bi=",bootindex=9"
    fi
    qemu-system-aarch64 -M virt -m 256M -display none \
        -netdev user,id=n0 -device "e1000e,netdev=n0,mac=$MAC" -netdev user,id=n1 -device ne2k_pci,netdev=n1 \
        -drive "if=none,id=nv,format=raw,file=$W/nv.img" -device "nvme,serial=$SERIAL,drive=nv" \
        -device qemu-xhci,id=xhci -device "usb-ccid,bus=xhci.0" \
        -drive "if=none,id=stk,format=raw,readonly=$ro,file=$img" -device "usb-storage,bus=xhci.0,drive=stk$bi" \
        "${extra[@]}" \
        -serial "tcp:127.0.0.1:5660,server,nowait" -qmp "tcp:127.0.0.1:5661,server,nowait" 2> "$W/$name.qemu" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py 5660 5661 "$W/$name.png" "$@" > "$W/$name.log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    tr -d '\r' < "$W/$name.log" | grep -aE '^hwscan|match |SAVED|PANIC|EXCEPTION' | sed "s/^/  $name| /"
}

dump() { python3 scripts/lib/fat32img.py dump "$1"; }

python3 tools/drv/mk_manifest_idx.py --demo --seq 5 --out "$W/cat5.idx" || exit 1
python3 tools/drv/mk_manifest_idx.py --demo --seq 5 --tamper-sig --out "$W/badsig.idx" || exit 1
python3 tools/drv/mk_manifest_idx.py --demo --seq 0 --out "$W/seq0.idx" || exit 1
python3 tools/drv/mk_manifest_idx.py --demo --seq 5 --seed 0909090909090909090909090909090909090909090909090909090909090909 --out "$W/untrusted.idx" || exit 1

make_stick "$W/good.img" "$W/cat5.idx"
dump "$W/good.img" > "$W/good.before.json"
boot good1 "$W/good.img" usb off "hwscan catalog" "hwscan export-req" "hwscan export-req yes zzzz"
dump "$W/good.img" | cmp -s - "$W/good.before.json" || _f "good1: preview or wrong code modified the stick"
grade_good1 "$W/good1.log" || fail=1

CODE="$(tr -d '\r' < "$W/good1.log" | sed -nE 's/^hwscan export-req: nothing written yet\. To do it, type exactly: hwscan export-req yes ([0-9a-f]{4})$/\1/p' | head -1)"
[ -n "$CODE" ] || _f "good1: could not parse export-req confirmation code"
boot good2 "$W/good.img" usb off "hwscan export-req yes ${CODE:-none}"
mkdir -p "$W/extracted"
python3 scripts/lib/fat32img.py extract "$W/good.img" "$W/extracted" > /dev/null
grade_good2 "$W/good2.log" "$W/extracted/AFREPORT/1.REQ" || fail=1
dump "$W/good.img" > "$W/good.after.json"
python3 - "$W/good.before.json" "$W/good.after.json" <<'PY' || fail=1
import json, sys
b = json.load(open(sys.argv[1]))
a = json.load(open(sys.argv[2]))
bad = []
new = sorted(set(a["files"]) - set(b["files"]))
if new != ["AFREPORT/1.REQ"]:
    bad.append(f"unexpected new files: {new}")
for p, h in b["files"].items():
    if a["files"].get(p) != h:
        bad.append(f"existing file changed: {p}")
if not a["fats_equal"] or not a["clean"] or a["free"] != a["fsinfo_free"]:
    bad.append("FAT32 metadata not clean/consistent")
for m in bad:
    print("  FAIL(img):", m)
sys.exit(1 if bad else 0)
PY

make_stick "$W/badsig.img" "$W/badsig.idx"
dump "$W/badsig.img" > "$W/badsig.before.json"
boot badsig "$W/badsig.img" usb off "hwscan catalog"
dump "$W/badsig.img" | cmp -s - "$W/badsig.before.json" || _f "badsig: stick changed"
grade_refused "$W/badsig.log" '^hwscan catalog: REFUSED: Ed25519 signature check failed$' badsig || fail=1

make_stick "$W/seq0.img" "$W/seq0.idx"
boot seq0 "$W/seq0.img" usb off "hwscan catalog"
grade_refused "$W/seq0.log" '^hwscan catalog: REFUSED: catalog sequence 0 is forbidden$' seq0 || fail=1

make_stick "$W/untrusted.img" "$W/untrusted.idx"
boot untrusted "$W/untrusted.img" usb off "hwscan catalog"
grade_refused "$W/untrusted.log" '^hwscan catalog: REFUSED: signer key is not in DRIVER_CATALOG_KEYS$' untrusted || fail=1

boot ro "$W/good.img" usb on "hwscan catalog"
if ! grep -aqx 'hwscan catalog: MANIFEST.idx sequence 5, 5 entry(ies) verified (read-only metadata; execution disabled in Slice 3)' <<< "$(tr -d '\r' < "$W/ro.log")"; then
    _f "ro: read-only stick did not verify catalog"
fi

make_stick "$W/int.img" "$W/cat5.idx"
dump "$W/int.img" > "$W/int.before.json"
boot internal "$W/int.img" internal off "hwscan export-req"
dump "$W/int.img" | cmp -s - "$W/int.before.json" || _f "internal: stick changed"
grade_refused "$W/internal.log" '^hwscan export-req: AfriSovera started from .* \(not a USB stick\)' internal || fail=1

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC DRVIDX TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC DRVIDX TEST FAILED"
exit 1
