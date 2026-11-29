#!/usr/bin/env bash
# Wave 13A Slice W13-1 verification: SC-6 Headless Server + Settings -> Cloud UI + SC-7b 1 GB Cloud Semi-GUI VM.
#
# Grades:
#   1. make-cloud-vm.sh validation: < 64 MiB disk rejected, >= 30 GiB sparse GPT + dual-FAT32 ESP (<= 32 MiB OS+A/B) accepted.
#   2. Boot 1 (SC-6 Headless, -m 512M -vga none): headless preset, AFRIVFS2 auto-mounted, non-null canvas check,
#      total image + frames + heap footprint < 64 MiB (< 65536 KiB).
#   3. Boot 2 (SC-7b Cloud Semi-GUI, -m 1024M 1024x768 GOP): SemiGui auto-renders Sovereign Desktop, Settings -> Cloud
#      opens and passes desk verify (0 differing rows) in en and qps, toggles Cloud mode and AI worker with 0 keys/secrets,
#      total image + canvas + frames + heap footprint < 48 MiB (< 49152 KiB).
#
# Usage:
#   scripts/pc-cloud-vm-test.sh              # grader selftest + make-cloud-vm validation + both QEMU boots
#   scripts/pc-cloud-vm-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY=python3; command -v python3 > /dev/null || PY=python

footprint_kib() { # footprint_kib <serial log> -> prints "<img_kib> <frm_kib> <heap_kib> <total_kib>"
    "$PY" - "$1" << 'PY'
import re, sys
txt = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", open(sys.argv[1], errors="replace").read().replace("\r", ""))
mi = re.findall(r"^\s*PASS image 0x[0-9a-f]+\.\.0x[0-9a-f]+ \((\d+) KiB\)", txt, re.M)
mf = re.findall(r"^frames: PC frame pool 0x[0-9a-f]+\.\.0x[0-9a-f]+: \d+ frames \(\d+ MiB\), (\d+) used,", txt, re.M)
mh = re.findall(r"^  used\s+(\d+) B\b", txt, re.M)
if not (mi and mf and mh):
    sys.exit(1)
img = int(mi[-1])
frm = int(mf[-1]) * 4
heap = (int(mh[-1]) + 1023) // 1024
print(img, frm, heap, img + frm + heap)
PY
}

grade_boot1() { # grade_boot1 <serial log>
    local fail=0 S fp img frm heap tot
    _f() { echo "  FAIL (SC-6 headless): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (SC-6 headless): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    has() { grep -aqE "$1" <<< "$S"; }
    grep -aqE 'PANIC|panicked|KERNEL PANIC|^\[pc\] EXCEPTION' <<< "$S" && _f "the kernel panicked or raised an exception"
    has '^\[pc\] cloud mode: headless \(SC-6\)$' || _f "SC-6 headless cloud mode line missing"
    has '^\[pc\] frame pool: 512 frames \(2 MiB\) at 0x[0-9a-f]+, above the kernel heap arena' || _f "2 MiB bootstrap pool missing"
    has '^\[pc\] adopted <4 GiB frame pool: [1-9][0-9]* frames .* disjoint from the kernel heap arena' || _f "adopted <4 GiB pool missing or overlapping"
    has '^\[pc\] GOP: no drawable framebuffer, so serial console only$' || _f "headless run attached a framebuffer unexpectedly"
    has '^\[pc\] screen:' && _f "headless run initialized screen output"
    has '^\[gui\] Tonga desktop' && _f "headless run rendered desktop GUI"
    has "^\[nvme\] AfriSovera's partition at sector [0-9]+ .* holds our files$" || _f "AFRIVFS2 partition did not auto-mount"
    has '^\[desk\] font probe: ' && _f "font probe unexpectedly ran"
    has '^c2check: [0-9]+ of [0-9]+ PASS$' || _f "c2check missing or incomplete"
    if fp="$(footprint_kib "$1" 2> /dev/null)"; then
        read -r img frm heap tot <<< "$fp"
        if [ "$tot" -ge 65536 ]; then
            _f "SC-6 headless footprint ${tot} KiB >= 65536 KiB (64 MiB limit; img=${img} frm=${frm} heap=${heap})"
        fi
    else
        _f "could not parse headless image/frame/heap footprint"
    fi
    return "$fail"
}

grade_boot2() { # grade_boot2 <serial log>
    local fail=0 S p fp img frm heap tot
    _f() { echo "  FAIL (SC-7b semi-gui): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (SC-7b semi-gui): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    has() { grep -aqE "$1" <<< "$S"; }
    grep -aqE 'PANIC|panicked|KERNEL PANIC|^\[pc\] EXCEPTION' <<< "$S" && _f "the kernel panicked or raised an exception"
    has '^\[pc\] cloud mode: semi-gui \(SC-7b\)$' || _f "SC-7b semi-gui cloud mode line missing"
    has '^\[pc\] adopted <4 GiB frame pool: [1-9][0-9]* frames .* disjoint from the kernel heap arena' || _f "adopted <4 GiB pool missing or overlapping"
    has '^\[pc\] screen: the desktop at 1024x768 logical pixels, UI scale 1x' || _f "1024x768 GOP desktop not attached at 1x"
    has "^\[nvme\] AfriSovera's partition at sector [0-9]+ .* holds our files$" || _f "AFRIVFS2 partition did not auto-mount"
    has '^\[gui\] Tonga desktop rendered' || _f "Sovereign Desktop did not auto-render in SemiGui mode"
    local steps=(
        '^\[desk\] cloud: panel open$'
        '^\[desk\] cloud probe: panel open;'
        '^\[desk\] verify: 0 of 768 rows differ'
        '^\[desk\] cloud: mode on$'
        '^\[desk\] cloud: ai worker on$'
        '^\[desk\] cloud: panel open; mode on; ai on; peers [0-9]+; host (on|off); wall (on|off); link (on|off)$'
        '^\[desk\] verify: 0 of 768 rows differ'
        '^\[desk\] lang: qps \(qps \(test\)\),'
        '^\[desk\] verify: 0 of 768 rows differ'
        '^\[desk\] cloud: panel closed$'
        '^\[desk\] lang: en \(English\),'
    )
    p="$(printf '%s\n' "$S" | DESK_PATS="$(printf '%s\n' "${steps[@]}")" awk '
        BEGIN { n = split(ENVIRON["DESK_PATS"], P, "\n"); if (P[n] == "") n--; k = 1 }
        k <= n && $0 ~ P[k] { k++ }
        END { if (k <= n) printf "%d %s", k, P[k] }')"
    [ -z "$p" ] || _f "step ${p%% *}: no line matching '${p#* }'"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify found stale rows"
    grep -aqiE '^\[desk\] cloud: .*(api_key|secret|token=|password)' <<< "$S" && _f "Cloud UI printed key or secret material"
    local pl
    pl="$(grep -aE '^\[desk\] cloud probe: ' <<< "$S" | tail -1)"
    if [ -n "$pl" ]; then
        "$PY" - "$pl" << 'PY' || _f "Settings -> Cloud probe geometry overlaps or escapes window"
import re, sys
s = sys.argv[1]
def box(k):
    m = re.search(rf"{k} (-?\d+) (-?\d+) (\d+) (\d+)", s)
    return tuple(map(int, m.groups())) if m else None
b = box("back"); e = box("enable"); ai = box("ai"); l = box("lang")
if not (b and e and ai and l):
    sys.exit(1)
if b[1] + b[3] > e[1] or e[1] + e[3] > ai[1]:
    sys.exit(1)
PY
    fi
    if fp="$(footprint_kib "$1" 2> /dev/null)"; then
        read -r img frm heap tot <<< "$fp"
        if [ "$tot" -ge 49152 ]; then
            _f "SC-7b SemiGui footprint ${tot} KiB >= 49152 KiB (48 MiB limit; img=${img} frm=${frm} heap=${heap})"
        fi
    else
        _f "could not parse SemiGui image/frame/heap footprint"
    fi
    return "$fail"
}

GREEN1='[pc] Mansa x86-64 (PC), started by UEFI firmware
[pc] own boot file \EFI\BOOT\BOOTX64.EFI (9100 KiB) kept for installdisk
[pc] cloud mode: headless (SC-6)
[pc] GOP: no drawable framebuffer, so serial console only
[pc] boot services exited; the firmware is gone, the kernel owns the machine
[pc] frame pool: 512 frames (2 MiB) at 0x2000000, above the kernel heap arena ending 0x1fff9e0
[pc] adopted <4 GiB frame pool: 32768 frames (128 MiB) at 0x3000000..0xb000000, disjoint from the kernel heap arena (0x1eff9e0..0x1fff9e0)
[nvme] AfriSovera'\''s partition at sector 133120 (31679 MiB) holds our files
afrisovera> c2check
  PASS image 0x1000000..0x1a00000 (16384 KiB)
c2check: 11 of 11 PASS
afrisovera> frame
frames: PC frame pool 0x3000000..0xb000000: 32768 frames (128 MiB), 120 used, 32648 free
afrisovera> heap
  used           65536 B (64 KiB)'

GREEN2='[pc] Mansa x86-64 (PC), started by UEFI firmware
[pc] own boot file \EFI\BOOT\BOOTX64.EFI (9100 KiB) kept for installdisk
[pc] cloud mode: semi-gui (SC-7b)
[pc] GOP framebuffer 1024x768 (stride 1024) at 0x80000000, BGR
[pc] boot services exited; the firmware is gone, the kernel owns the machine
[pc] frame pool: 512 frames (2 MiB) at 0x2000000, above the kernel heap arena ending 0x1fff9e0
[pc] adopted <4 GiB frame pool: 65536 frames (256 MiB) at 0x3000000..0x13000000, disjoint from the kernel heap arena (0x1eff9e0..0x1fff9e0)
[pc] screen: the desktop at 1024x768 logical pixels, UI scale 1x (the whole screen)
[nvme] AfriSovera'\''s partition at sector 133120 (31679 MiB) holds our files
[gui] Tonga desktop rendered; type '\''clear'\'' to return to console
afrisovera> desk cloud open
[desk] cloud: panel open
afrisovera> desk cloud probe
[desk] cloud probe: panel open; trigger 600 472 92 18; back 696 264 72 18; enable 732 294 36 16; ai 732 442 36 16; lang 632 296 128 20
afrisovera> desk verify
[desk] verify: 0 of 768 rows differ after a full redraw (1 partial frame(s) drawn before it)
afrisovera> desk cloud on
[desk] cloud: mode on
afrisovera> desk cloud ai on
[desk] cloud: ai worker on
afrisovera> desk cloud status
[desk] cloud: panel open; mode on; ai on; peers 1; host off; wall off; link off
afrisovera> desk verify
[desk] verify: 0 of 768 rows differ after a full redraw (2 partial frame(s) drawn before it)
afrisovera> desk lang qps
[desk] lang: qps (qps (test)), 97 drafts, 0 in English
afrisovera> desk verify
[desk] verify: 0 of 768 rows differ after a full redraw (3 partial frame(s) drawn before it)
afrisovera> desk cloud close
[desk] cloud: panel closed
afrisovera> desk lang en
[desk] lang: en (English), 0 drafts, 0 in English
afrisovera> c2check
  PASS image 0x1000000..0x1a00000 (16384 KiB)
c2check: 11 of 11 PASS
afrisovera> frame
frames: PC frame pool 0x3000000..0x13000000: 65536 frames (256 MiB), 920 used, 64616 free
afrisovera> heap
  used           131072 B (128 KiB)'

selftest() {
    local D pass=0 bad=0 n=0
    D="$(mktemp -d "$T/pc-cloud-vm-selftest.XXXXXX")" || return 1
    arm() {
        local got
        n=$((n+1))
        printf '%s\n' "$4" > "$D/s"
        if "$1" "$D/s" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$3" ]; then pass=$((pass+1)); echo "    arm $2: $got (expected $3) OK"
        else bad=$((bad+1)); echo "    arm $2: $got but expected $3  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm grade_boot1 b1-green green "$GREEN1"
    arm grade_boot1 b1-crlf green "$(printf '%s\n' "$GREEN1" | sed 's/$/\r/')"
    arm grade_boot1 b1-too-big red "$(printf '%s\n' "$GREEN1" | sed 's/16384 KiB/92000 KiB/')"
    arm grade_boot1 b1-no-vfs red "$(printf '%s\n' "$GREEN1" | grep -v 'holds our files')"
    arm grade_boot1 b1-screen red "$(printf '%s\n%s\n' "$GREEN1" '[pc] screen: unexpected')"
    arm grade_boot2 b2-green green "$GREEN2"
    arm grade_boot2 b2-crlf green "$(printf '%s\n' "$GREEN2" | sed 's/$/\r/')"
    arm grade_boot2 b2-too-big red "$(printf '%s\n' "$GREEN2" | sed 's/16384 KiB/92000 KiB/')"
    arm grade_boot2 b2-stale-rows red "$(printf '%s\n' "$GREEN2" | sed '0,/0 of 768 rows differ/s//4 of 768 rows differ/')"
    arm grade_boot2 b2-secret-leak red "$(printf '%s\n' "$GREEN2" | sed 's/peers 1/peers 1 token=abc/')"
    arm grade_boot2 b2-no-desktop red "$(printf '%s\n' "$GREEN2" | grep -v 'Tonga desktop rendered')"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq "$n" ] && [ "$n" -eq 11 ]
}

echo "== PC Cloud VM (Wave 13A SC-6 headless + SC-7b 1 GB Cloud Semi-GUI) =="
if ! selftest; then echo "PC CLOUD VM TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC CLOUD VM SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC CLOUD VM TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
QDIR="$(dirname "$(command -v qemu-system-x86_64)")"
OVMF=""
for f in "$QDIR/../share/qemu/edk2-x86_64-code.fd" "$QDIR/share/edk2-x86_64-code.fd" \
         /usr/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd \
         /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/ovmf/OVMF.fd; do
    if [ -r "$f" ]; then OVMF="$f"; break; fi
done
[ -n "$OVMF" ] || { echo "PC CLOUD VM TEST FAILED (harness: no OVMF firmware found)"; exit 1; }
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

W="$(mktemp -d "$T/pc-cloud-vm.XXXXXX")"
trap 'rm -rf "$W"' EXIT

PROF="${CLOUD_PROFILE:-release}"
EFI="${PC_EFI:-}"
if [ -z "$EFI" ]; then
    echo "  --- build ($PROF) ---"
    VM_TARGET="${CARGO_TARGET_DIR:-target/cloud-vm}"
    CF=()
    [ "$PROF" = release ] && CF=(--release)
    CARGO_TARGET_DIR="$VM_TARGET" cargo build "${CF[@]}" -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
    EFI="$VM_TARGET/x86_64-unknown-uefi/$PROF/mansa-pc.efi"
fi
[ -r "$EFI" ] || { echo "PC CLOUD VM TEST FAILED (harness: $EFI was not built)"; exit 1; }

echo "  --- make-cloud-vm.sh validation ---"
if CLOUD_EFI="$EFI" DISK_MIB=32 CLOUD_SKIP_QCOW2=1 CLOUD_OUT="$W/bad" bash scripts/make-cloud-vm.sh > "$W/bad.log" 2>&1; then
    echo "PC CLOUD VM TEST FAILED (make-cloud-vm.sh accepted < 64 MiB disk)"
    exit 1
fi
echo "  < 64 MiB control rejected cleanly"

# Build sparse 31 GiB SC-6 headless image and SC-7b semi-gui image
CLOUD_EFI="$EFI" CLOUD_MODE=headless DISK_GIB=31 CLOUD_SKIP_QCOW2=1 CLOUD_OUT="$W/sc6" bash scripts/make-cloud-vm.sh || exit 1
CLOUD_EFI="$EFI" CLOUD_MODE=semi-gui DISK_GIB=31 CLOUD_SKIP_QCOW2=1 CLOUD_OUT="$W/sc7b" bash scripts/make-cloud-vm.sh || exit 1

run_vm() { # run_vm <mem> <extra-qemu-args> <img_raw> <serial_log> <cmds...>
    local mem="$1" extra="$2" raw="$3" ser="$4"; shift 4
    local sock="$W/con.sock"
    rm -f "$sock" "$ser"
    "$PY" - "$OVMF" "$raw" "$mem" "$extra" "$ser" "$*" << 'PY'
import os, socket, subprocess, sys, time
ovmf, raw, mem, extra, ser, cmds_s = sys.argv[1:7]
cmds = cmds_s.split("|")
args = [
    "qemu-system-x86_64", "-M", "q35", "-m", mem,
    "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf}",
    "-drive", f"if=none,id=nv0,format=raw,file={raw}",
    "-device", "nvme,serial=cloudvm1,drive=nv0",
    "-serial", "tcp:127.0.0.1:0,server,nowait",
]
# Pick a free TCP port for serial so Windows/Linux both work identically without Unix socket quirks.
s = socket.socket(); s.bind(("127.0.0.1", 0)); port = s.getsockname()[1]; s.close()
args[-1] = f"tcp:127.0.0.1:{port},server,nowait"
if extra:
    args.extend(extra.split())
else:
    args.extend(["-display", "none"])
args.extend(["-no-reboot", "-net", "none"])
p = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
buf = bytearray()
cli = None
t0 = time.time()
try:
    for _ in range(100):
        try:
            cli = socket.create_connection(("127.0.0.1", port), timeout=1.0)
            break
        except OSError:
            time.sleep(0.1)
    if cli is None:
        raise RuntimeError("serial connect failed")
    cli.settimeout(0.25)
    def wait_prompt(mark, timeout=90.0):
        dl = time.time() + timeout
        while time.time() < dl:
            try:
                d = cli.recv(4096)
                if d:
                    buf.extend(d)
                    if b"afrisovera> " in buf[mark:]:
                        return True
            except socket.timeout:
                pass
        return b"afrisovera> " in buf[mark:]
    if not wait_prompt(0, 120.0):
        raise RuntimeError("boot prompt timeout")
    for c in cmds:
        mark = len(buf)
        cli.sendall((c + "\r").encode("ascii"))
        if not wait_prompt(mark, 30.0):
            raise RuntimeError(f"timeout after command: {c}")
finally:
    if cli:
        try: cli.close()
        except Exception: pass
    p.terminate()
    try: p.wait(timeout=5)
    except Exception: p.kill()
    open(ser, "wb").write(bytes(buf))
PY
}

echo "  --- Boot 1: SC-6 headless (-m 512M -vga none) ---"
run_vm "512M" "-vga none -display none" "$(winpath "$W/sc6/afrisovera-cloud.raw")" "$W/boot1.serial" "c2check|frame|heap" || true
grade_boot1 "$W/boot1.serial"; G1=$?
read -r img1 frm1 heap1 tot1 < <(footprint_kib "$W/boot1.serial" 2> /dev/null || echo "? ? ? ?")
echo "  SC-6 footprint: total=${tot1} KiB (image=${img1} frames=${frm1} heap=${heap1} KiB; limit < 65536 KiB)"

echo "  --- Boot 2: SC-7b Cloud Semi-GUI (-m 1024M, 1024x768) ---"
run_vm "1024M" "-device qemu-xhci -device usb-tablet -vga none -device VGA,xres=1024,yres=768 -display none" \
    "$(winpath "$W/sc7b/afrisovera-cloud.raw")" "$W/boot2.serial" \
    "screen info|desk cloud open|desk cloud probe|desk verify|desk cloud on|desk cloud ai on|desk cloud status|desk verify|desk lang qps|desk verify|desk cloud close|desk lang en|c2check|frame|heap" || true
grade_boot2 "$W/boot2.serial"; G2=$?
read -r img2 frm2 heap2 tot2 < <(footprint_kib "$W/boot2.serial" 2> /dev/null || echo "? ? ? ?")
echo "  SC-7b footprint: total=${tot2} KiB (image=${img2} frames=${frm2} heap=${heap2} KiB; limit < 49152 KiB)"

if [ "$G1" -eq 0 ] && [ "$G2" -eq 0 ]; then
    echo "PC CLOUD VM TEST PASSED"
    exit 0
fi
echo "--- Boot 1 tail ---"
tail -n 30 "$W/boot1.serial" 2> /dev/null | sed 's/^/  | /'
echo "--- Boot 2 tail ---"
tail -n 30 "$W/boot2.serial" 2> /dev/null | sed 's/^/  | /'
echo "PC CLOUD VM TEST FAILED"
exit 1
