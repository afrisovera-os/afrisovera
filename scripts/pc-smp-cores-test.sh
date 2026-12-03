#!/usr/bin/env bash
# pc-smp-cores: Wave 18-A multi-core SMP worker pool, TLB/WC shootdowns across all APs,
# and concurrent ring-3 preempt UI responsiveness (no freeze under heavy compute).
#   scripts/pc-smp-cores-test.sh              # selftest + live -smp 4 & plain boot checks
#   scripts/pc-smp-cores-test.sh --selftest   # negative-control grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

grade() {
    local fail=0 S P
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing -smp 4 serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    has() { grep -aqE -e "$1" <<< "$S"; }
    has '^\[pc\] SMP: 4 cores online \(boot core \+ 3 AP workers ready\)$' || _f "did not bring 4 cores online"
    has '^\[smp\] cores=4 .*flushes=[0-9]+' || _f "missing initial smp status line"
    has '^\[smp\] bench: cores=4 chunks=64 ap_jobs=[1-9][0-9]* .* PARALLEL_CHECKSUM_OK=1$' ||
        _f "smp bench failed or AP workers ran 0 jobs"
    local flushes_end
    flushes_end="$(sed -n 's/^\[smp\] cores=4 .*flushes=\([0-9]*\).*/\1/p' <<< "$S" | tail -1)"
    if [ -z "$flushes_end" ] || [ "$flushes_end" -lt 2 ]; then
        _f "cross-core WC shootdowns did not advance across APs (flushes=${flushes_end:-0})"
    fi
    has '^\[smpstress\] workers=4/4 .* par_ok=1 ap_jobs=[1-9][0-9]* frames in use ([0-9]+) before and \1 after \(ok\)$' ||
        _f "smpstress failed or leaked frames"
    has '^\[desk\] verify: 0 of [0-9]+ rows differ' || _f "desk verify found stale or corrupt rows"
    has '^heap:' || _f "shell did not answer after stress test"
    has 'PANIC|panicked|STACK OVERFLOW|EXCEPTION' && _f "kernel fault or panic"

    if [ -n "${2:-}" ]; then
        [ -r "$2" ] || { echo "  FAIL: missing plain serial log"; return 1; }
        P="$(tr -d '\r' < "$2" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
        grep -aqF "[smpstress] refused: only the test rig" <<< "$P" || _f "plain boot did not refuse smpstress"
        grep -aq "^heap:" <<< "$P" || _f "plain shell stopped answering"
    fi
    return "$fail"
}

GOOD_S='[pc] SMP: 4 cores online (boot core + 3 AP workers ready)
[smp] cores=4 (BSP apic=0, APs online=3, flushes=0)
[smp] bench: cores=4 chunks=64 ap_jobs=48 time_us=1200 PARALLEL_CHECKSUM_OK=1
[smp] cores=4 (BSP apic=0, APs online=3, flushes=2)
[smpstress] workers=4/4 timer_switches=12 par_ok=1 ap_jobs=47 frames in use 1012 before and 1012 after (ok)
[desk] verify: 0 of 768 rows differ after a full redraw (3 partial frame(s) drawn before it)
heap: 400000 used'

GOOD_P='[smpstress] refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may run smpstress
heap: 400000 used'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-smp-cores-st.XXXXXX")" || return 1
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
    arm single-core red "$(sed 's/4 cores online (boot core + 3 AP workers ready)/2 cores online/' <<< "$GOOD_S")" "$GOOD_P"
    arm bench-fail red "$(sed 's/PARALLEL_CHECKSUM_OK=1/PARALLEL_CHECKSUM_OK=0/' <<< "$GOOD_S")" "$GOOD_P"
    arm zero-ap-jobs red "$(sed 's/bench: cores=4 chunks=64 ap_jobs=48/bench: cores=4 chunks=64 ap_jobs=0/' <<< "$GOOD_S")" "$GOOD_P"
    arm wc-shootdown-fail red "$(sed 's/flushes=2/flushes=0/' <<< "$GOOD_S")" "$GOOD_P"
    arm frame-leak red "$(sed 's/1012 before and 1012 after (ok)/1012 before and 1016 after (LEAK)/' <<< "$GOOD_S")" "$GOOD_P"
    arm plain-no-refuse red "$GOOD_S" "heap: 400000 used"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-smp-cores: Wave 18-A 4-core SMP pool and zero-freeze UI =="
selftest || { echo "PC SMP CORES TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC SMP CORES SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC SMP CORES TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-smp-cores.XXXXXX")"
SER_PORT="${SMP_CORES_SER:-5988}"
QMP_PORT="${SMP_CORES_QMP:-5989}"

boot() {
    local log="$1"; shift
    local q=()
    while [ "$1" != "STEPS" ]; do q+=("$1"); shift; done
    shift
    qemu-system-aarch64 -M virt -smp 4 -m 256M -display none ${q[@]+"${q[@]}"} \
        -serial "tcp:127.0.0.1:$SER_PORT,server,nowait" -qmp "tcp:127.0.0.1:$QMP_PORT,server,nowait" &
    local qpid=$!
    timeout "$LIMIT" $PY -u scripts/lib/cell-keys.py "$SER_PORT" "$QMP_PORT" "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}

LIMIT=200 boot "$W/rig.log" -fw_cfg name=opt/afrisovera/test-grants,string=1 STEPS \
    "smp" \
    "smp bench" \
    "screen wc off" \
    "screen wc on" \
    "smp" \
    "gui" \
    "desk mode pointer" \
    "smpstress" \
    "desk notify SMP 4-core pool active" \
    "desk hover 400 260" \
    "desk verify" \
    "mem"
LIMIT=90 boot "$W/plain.log" STEPS "smpstress" "mem"

S="$(tr -d '\r' < "$W/rig.log" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
grep -aE '^\[pc\] SMP:|^\[core |^\[smp|^\[desk\] verify:|^heap:' <<< "$S" | sed 's/^/  | /' | head -40

if grade "$W/rig.log" "$W/plain.log"; then
    rm -rf "$W"
    echo "PC SMP CORES TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC SMP CORES TEST FAILED"
exit 1
