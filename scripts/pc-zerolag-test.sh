#!/usr/bin/env bash
# pc-zerolag: Wave 14A W14-2 Zero-Lag Engine (ZL-1 / ZL-3 / ZL-4) + C2 hygiene verification on the PC kernel.
#
#   scripts/pc-zerolag-test.sh              # grader selftest, then NVMe format + QEMU Zero-Lag audit
#   scripts/pc-zerolag-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <serial_log>
    local fail=0 S gap_zl gap_sl
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(clean "$1")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "the kernel panicked"
    grep -aqE '^c2check: 13 of 13 PASS$' <<< "$S" || _f "c2check did not print 13 of 13 PASS"
    grep -aqE '^\[zerolag\] zl1-reserve: .* bg_refused=true vmo_refused=true ui_ok=true .* \(ok\)$' <<< "$S" \
        || _f "ZL-1 frame reserve check failed"
    grep -aqE '^\[zerolag\] zl1-cpu: fg=[0-9]+ bg_during=[0-9]+ fg_pct=(7[0-9]|[89][0-9]|100)% ended=2 \(ok\)$' <<< "$S" \
        || _f "ZL-1 70% foreground CPU floor check failed"
    grep -aqE '^\[zerolag\] zl1-workconserving: ended=2 \(ok\)$' <<< "$S" \
        || _f "ZL-1 work-conserving fallback check failed"
    grep -aqE '^\[zerolag\] zl3-vault: pages=256 raw=[1-9][0-9]* in=1048576B .* ratio=([2-9]\.[5-9]|[3-9]\.[0-9]|[1-9][0-9]+\.[0-9])x .* wiped=true exact=true ro_preserved=true vaultfull_rollback=ok slots=0 frames=([0-9]+)/\2 heap=([0-9]+)/\3 \(ok\)$' <<< "$S" \
        || _f "ZL-3 PageVault 256-page park/restore/wipe check failed"
    grep -aqE '^\[zerolag\] zl3-cell-vault: pages=16 slots_parked=16 frames_reclaimed=16 wake=ok slots=0 frames=([0-9]+)/\1 heap=([0-9]+)/\2 \(ok\)$' <<< "$S" \
        || _f "ZL-3 live CELL_PID PageVault park/wake check failed"
    grep -aqE '^\[zerolag\] zl4-audit: cycles=20/20 frames=([0-9]+)/\1 heap=([0-9]+)/\2 vmo=0 vault=0 vfs_free=([0-9]+)/\3 tick_gap=[0-9]+us \(ok\)$' <<< "$S" \
        || _f "ZL-4 20-cycle zero-leak audit failed"
    grep -aqE '^\[zerolag\] summary: PASS$' <<< "$S" || _f "zerolag summary was not PASS"

    gap_zl="$(grep -aoE 'tick_gap=[0-9]+us' <<< "$S" | head -1 | grep -oE '[0-9]+')"
    if [ -z "$gap_zl" ] || [ "$gap_zl" -gt 20000 ]; then
        _f "ZL-4 max tick gap ${gap_zl:-missing} us exceeds 20000 us"
    fi
    gap_sl="$(grep -aoE 'the longest gap between ticks [0-9]+ us' <<< "$S" | head -1 | grep -oE '[0-9]+')"
    if [ -z "$gap_sl" ] || [ "$gap_sl" -gt 20000 ]; then
        _f "sleepgap max tick gap ${gap_sl:-missing} us exceeds 20000 us"
    fi
    grep -aqE '^\[desk\] verify: 0 of 768 rows differ' <<< "$S" || _f "desk verify did not pass 0 of 768 rows"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify found stale rows"
    grep -aqE '^vfscheck: clean$' <<< "$S" || _f "vfscheck was not clean"
    grep -aq 'heap:' <<< "$S" || _f "the shell stopped answering"
    return "$fail"
}

GOOD_LOG='[pc] MANSA-PC BOOT OK
[vfs] the new file system (AFRIVFS2) mounted on nvme: generation 2, 3 files
afrisovera> c2check
  PASS the desk stack 0x9b60100: Err("a kernel stack")
  PASS the net stack 0x9b80100: Err("a kernel stack")
c2check: 13 of 13 PASS
afrisovera> gui
[gui] Tonga desktop rendered; type clear to return
afrisovera> desk verify
[desk] verify: 0 of 768 rows differ after a full redraw (0 partial frame(s) drawn before it)
afrisovera> zerolagtest
[zerolag] zl1-reserve: total=60000 reserve=1024 rem=1024 bg_refused=true vmo_refused=true ui_ok=true frames=40/40 (ok)
[zerolag] zl1-cpu: fg=28 bg_during=12 fg_pct=70% ended=2 (ok)
[zerolag] zl1-workconserving: ended=2 (ok)
[zerolag] zl3-vault: pages=256 raw=32 in=1048576B stored=143360B ratio=7.3x avg_restore=14us wiped=true exact=true ro_preserved=true vaultfull_rollback=ok slots=0 frames=40/40 heap=4096/4096 (ok)
[zerolag] zl3-cell-vault: pages=16 slots_parked=16 frames_reclaimed=16 wake=ok slots=0 frames=40/40 heap=4096/4096 (ok)
[zerolag] zl4-audit: cycles=20/20 frames=40/40 heap=4096/4096 vmo=0 vault=0 vfs_free=3800/3800 tick_gap=10120us (ok)
[zerolag] summary: PASS
afrisovera> desk verify
[desk] verify: 0 of 768 rows differ after a full redraw (1 partial frame(s) drawn before it)
afrisovera> vfscheck
vfscheck: clean
afrisovera> sleepgap
[sleep] P1 slept by SYS_SLEEP(1000); the run took 1002 ms; the longest gap between ticks 10050 us
afrisovera> mem
heap: 1048576 bytes'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-zerolag-selftest.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/$name.log"
        if grade "$D/$name.log" > "$D/$name.out" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/$name.out"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD_LOG"
    arm reserve-bypass red "$(sed 's/bg_refused=true/bg_refused=false/' <<< "$GOOD_LOG")"
    arm cpu-floor-50 red "$(sed 's/fg_pct=70%/fg_pct=50%/' <<< "$GOOD_LOG")"
    arm vault-leak red "$(sed 's/vault=0/vault=1/' <<< "$GOOD_LOG")"
    arm frame-leak red "$(sed 's/frames=40\/40/frames=40\/41/' <<< "$GOOD_LOG")"
    arm desk-stale red "$(sed 's/verify: 0 of 768/verify: 3 of 768/' <<< "$GOOD_LOG")"
    arm tick-gap-high red "$(sed 's/tick_gap=10120us/tick_gap=25000us/' <<< "$GOOD_LOG")"
    arm c2-old red "$(sed 's/13 of 13 PASS/11 of 11 PASS/' <<< "$GOOD_LOG")"
    arm ro-escalated red "$(sed 's/ro_preserved=true/ro_preserved=false/' <<< "$GOOD_LOG")"
    arm vaultfull-leak red "$(sed 's/vaultfull_rollback=ok/vaultfull_rollback=WRONG/' <<< "$GOOD_LOG")"
    arm raw-zero red "$(sed 's/raw=32/raw=0/' <<< "$GOOD_LOG")"
    arm cell-vault-fail red "$(sed 's/wake=ok/wake=WRONG/' <<< "$GOOD_LOG")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-zerolag: Zero-Lag Engine (ZL-1/ZL-3/ZL-4) & Gate #3 Hygiene, PC kernel =="
selftest || { echo "PC ZEROLAG TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC ZEROLAG SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC ZEROLAG TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-zerolag.XXXXXX")"
IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=zerolag01,drive=d0"

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6390,server,nowait" -qmp "tcp:127.0.0.1:6391,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6390 6391 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25; rm -f "$IMG"; rm -rf "$W"
    echo "PC ZEROLAG TEST FAILED (vfsformat v1 gave no code)"; exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6390,server,nowait" -qmp "tcp:127.0.0.1:6391,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6390 6391 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- boot 1: 1024x768 Zero-Lag ZL-1/ZL-3/ZL-4 + 20-cycle audit ---"
PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1024,yres=768 \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    $NVME \
    -serial "tcp:127.0.0.1:6390,server,nowait" -qmp "tcp:127.0.0.1:6391,server,nowait" &
QPID=$!
timeout 240 $PY -u scripts/lib/cell-keys.py 6390 6391 "$W" \
    "c2check" "gui" "desk verify" "zerolagtest" "desk verify" "vfscheck" "sleepgap" "mem" > "$W/boot1.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

clean "$W/boot1.log" | grep -aE '^c2check|^\[zerolag\]|^\[desk\] verify|^vfscheck:|^\[sleep\]|PANIC' | sed 's/^/  | /'

rm -f "$IMG"
if grade "$W/boot1.log"; then
    rm -rf "$W"
    echo "PC ZEROLAG TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC ZEROLAG TEST FAILED"
exit 1
