#!/usr/bin/env bash
# pc-watchdog-recovery: Wave 18-A automatic hang recovery watchdog, SYS_APP_HEARTBEAT (100),
# SYS_YIELD (101), zero false positives on blocked sleepers, resource reclamation on forced
# stop, and 3-hang-in-60s restart loop-breaker.
#   scripts/pc-watchdog-recovery-test.sh              # selftest + live QEMU verification
#   scripts/pc-watchdog-recovery-test.sh --selftest   # negative-control selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

grade() {
    local fail=0 S P
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing rig serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    has() { grep -aqE -e "$1" <<< "$S"; }
    has '^\[watchdog\] enabled=true warn_ms=5000 kill_ms=12000 ' ||
        _f "default watchdog thresholds missing (must preserve 5000/12000 for manual Close anyway)"
    has '^\[watchdog\] selftest: PASS$' || _f "watchdog unit selftest failed"
    has '^\[watchdog\] P[0-9]+ \(wd-hang\) not responding \([0-9]+ ms\)$' || _f "no hang warning emitted"
    has '^\[watchdog\] P[0-9]+ \(wd-hang\) force-closed after [0-9]+ ms \(restart=true, loop_breaker=false\)$' ||
        _f "hang recovery did not emit restart=true before loop-breaker"
    has '^\[watchdog\] P[0-9]+ \(wd-hang\) force-closed after [0-9]+ ms \(restart=false, loop_breaker=true\)$' ||
        _f "3-hang loop-breaker did not trip to restart=false"
    has '^\[watchdogtest\] sleeper_fp=0 passes=3 recoveries=3 restarts=2 loop_trips=1 frames=([0-9]+)->\1 .* vmo_reserved=0$' ||
        _f "watchdogtest metrics failed (false positive, wrong counts, or frame/VMO leak)"
    has '^\[watchdogtest\] PASS: sleeper_fp=0 recoveries=3 restarts=2 loop_trips=1 frames in use ([0-9]+) before and \1 after \(ok\)$' ||
        _f "no watchdogtest PASS summary"
    has '^\[desk\] verify: 0 of [0-9]+ rows differ' || _f "desk verify found stale pixels after auto-close"
    has '^heap:' || _f "shell did not answer"
    has 'PANIC|panicked|STACK OVERFLOW|EXCEPTION' && _f "kernel fault or panic"

    if [ -n "${2:-}" ]; then
        [ -r "$2" ] || { echo "  FAIL: missing plain serial log"; return 1; }
        P="$(tr -d '\r' < "$2" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
        grep -aqF "[watchdogtest] refused: only the test rig" <<< "$P" || _f "plain boot did not refuse watchdogtest"
        grep -aq "^heap:" <<< "$P" || _f "plain shell stopped answering"
    fi
    return "$fail"
}

GOOD_S='[watchdog] enabled=true warn_ms=5000 kill_ms=12000 warnings=0 recoveries=0 loop_trips=0
[watchdog] selftest: PASS
[watchdog] P0 (wd-hang) not responding (210 ms)
[watchdog] P0 (wd-hang) force-closed after 510 ms (restart=true, loop_breaker=false)
[watchdog] P0 (wd-hang) not responding (210 ms)
[watchdog] P0 (wd-hang) force-closed after 510 ms (restart=true, loop_breaker=false)
[watchdog] P0 (wd-hang) not responding (210 ms)
[watchdog] P0 (wd-hang) force-closed after 510 ms (restart=false, loop_breaker=true)
[watchdogtest] sleeper_fp=0 passes=3 recoveries=3 restarts=2 loop_trips=1 frames=1014->1014 heap=400000->400000 vmo_reserved=0
[watchdogtest] PASS: sleeper_fp=0 recoveries=3 restarts=2 loop_trips=1 frames in use 1014 before and 1014 after (ok)
[desk] verify: 0 of 768 rows differ after a full redraw (5 partial frame(s) drawn before it)
heap: 400000 used'

GOOD_P='[watchdogtest] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run watchdogtest
heap: 400000 used'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-watchdog-st.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/s.log"
        printf '%s\n' "$4" > "$D/p.log"
        if grade "$D/s.log" "$D/p.log" > "$D/out.log" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/out.log"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD_S" "$GOOD_P"
    arm panic red "$GOOD_S"$'\n''KERNEL PANIC: test' "$GOOD_P"
    arm unit-selftest-fail red "$(sed 's/selftest: PASS/selftest: FAIL/' <<< "$GOOD_S")" "$GOOD_P"
    arm sleeper-false-positive red "$(sed 's/sleeper_fp=0/sleeper_fp=1/g' <<< "$GOOD_S")" "$GOOD_P"
    arm missing-warn red "$(grep -v 'not responding' <<< "$GOOD_S")" "$GOOD_P"
    arm wrong-recoveries red "$(sed 's/recoveries=3/recoveries=2/g' <<< "$GOOD_S")" "$GOOD_P"
    arm wrong-restarts red "$(sed 's/restarts=2/restarts=3/g' <<< "$GOOD_S")" "$GOOD_P"
    arm missing-loop-breaker red "$(sed 's/loop_breaker=true/loop_breaker=false/g' <<< "$GOOD_S")" "$GOOD_P"
    arm frame-leak red "$(sed 's/frames=1014->1014/frames=1014->1018/' <<< "$GOOD_S")" "$GOOD_P"
    arm vmo-leak red "$(sed 's/vmo_reserved=0/vmo_reserved=4/' <<< "$GOOD_S")" "$GOOD_P"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-watchdog-recovery: Wave 18-A automatic hang recovery and loop-breaker =="
selftest || { echo "PC WATCHDOG RECOVERY TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC WATCHDOG RECOVERY SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC WATCHDOG RECOVERY TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-watchdog.XXXXXX")"
SER_PORT="${WD_SER:-5990}"
QMP_PORT="${WD_QMP:-5991}"

boot() {
    local log="$1"; shift
    local q=()
    while [ "$1" != "STEPS" ]; do q+=("$1"); shift; done
    shift
    qemu-system-aarch64 -M virt -m 256M -display none ${q[@]+"${q[@]}"} \
        -serial "tcp:127.0.0.1:$SER_PORT,server,nowait" -qmp "tcp:127.0.0.1:$QMP_PORT,server,nowait" &
    local qpid=$!
    timeout "$LIMIT" $PY -u scripts/lib/cell-keys.py "$SER_PORT" "$QMP_PORT" "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}

LIMIT=200 boot "$W/rig.log" -fw_cfg name=opt/afrisovera/test-grants,string=1 STEPS \
    "watchdog" \
    "watchdog selftest" \
    "gui" \
    "desk mode pointer" \
    "watchdogtest" \
    "watchdog" \
    "desk verify" \
    "mem"
LIMIT=90 boot "$W/plain.log" STEPS "watchdogtest" "mem"

S="$(tr -d '\r' < "$W/rig.log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
grep -aE '^\[watchdog|^\[desk\] (cell|verify)|^heap:' <<< "$S" | sed 's/^/  | /' | head -40

if grade "$W/rig.log" "$W/plain.log"; then
    rm -rf "$W"
    echo "PC WATCHDOG RECOVERY TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC WATCHDOG RECOVERY TEST FAILED"
exit 1
