#!/usr/bin/env bash
# The Circle's uptime line draws only the Circle (the architect's item, 22 Nov 2026).
#
# While the Circle is open its info strip's "Up N s" line is redrawn once a second. The phone draws straight into
# the screen it shows (the ramfb, no back buffer), so a partial frame that drew the wallpaper and the Terminal under
# that line before the Circle showed them for an instant: a screenshot caught a Terminal row through the strip.
# A box wholly inside the strip's opaque part now draws the Circle alone. `desk verify` cannot see this (it compares
# settled frames), so the desk counts the layers the box drew. On the ARM kernel, over the serial line: gui, the
# pointer profile, Terminal open, the Circle open, `desk tick` (the uptime line redrawn as the tick does), `desk
# verify`. Graded: the tick drew 1 layer (the Circle only); desk verify finds 0 rows; no panic.
#   scripts/desk-circletick-test.sh              # grader selftest, then the boot
#   scripts/desk-circletick-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

grade() { # grade <serial>
    local fail=0 S
    _f() { echo "  FAIL: $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//; s/[[:space:]]*$//')"
    grep -aqE 'PANIC|panicked' <<< "$S" && _f "the kernel panicked"
    grep -aqxF "[desk] launcher open" <<< "$S" || _f "the Circle did not open"
    grep -aqxF "[desk] tick: the Circle's uptime line drew 1 layer(s), the Circle only" <<< "$S" ||
        _f "the uptime line did not draw the Circle alone: $(grep -a '^\[desk\] tick' <<< "$S" || echo 'no tick line')"
    grep -aqE '^\[desk\] verify: 0 of [0-9]+ rows differ after a full redraw' <<< "$S" || _f "desk verify did not find 0 rows"
    return "$fail"
}

GREEN="[gui] Tonga desktop rendered; type 'clear' to return to console
[desk] input profile: pointer
[desk] open terminal
[desk] launcher open
[desk] tick: the Circle's uptime line drew 1 layer(s), the Circle only
[desk] verify: 0 of 480 rows differ after a full redraw (3 partial frame(s) drawn before it)"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/desk-circletick-selftest.XXXXXX")" || return 1
    case_() { # case_ <name> <expected> <log>
        local got
        printf '%s\n' "$3" > "$D/l"
        if grade "$D/l" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    case_ green green "$GREEN"
    case_ crlf green "$(sed 's/$/\r/' <<< "$GREEN")"
    case_ under-drawn red "$(sed 's/drew 1 layer(s), the Circle only/drew 3 layer(s)/' <<< "$GREEN")"
    case_ no-tick red "$(grep -v 'tick' <<< "$GREEN")"
    case_ stale-rows red "$(sed 's/verify: 0 of/verify: 9 of/' <<< "$GREEN")"
    case_ no-circle red "$(grep -v 'launcher open' <<< "$GREEN")"
    case_ panic red "$(printf '%s\nKERNEL PANIC at paint.rs\n' "$GREEN")"
    case_ empty red ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 8 ]
}

echo "== the Circle's uptime line draws only the Circle (no frame shows what lies under its strip) =="
if ! selftest; then echo "DESK CIRCLETICK TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "DESK CIRCLETICK SELFTEST ONLY: no measurement taken"; exit 0; }

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
[ -r "$BIN" ] || { echo "DESK CIRCLETICK TEST FAILED (harness: $BIN was not built)"; exit 1; }
W="$(mktemp -d "$T/desk-circletick.XXXXXX")"
qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -serial tcp:127.0.0.1:4950,server,nowait \
    -qmp tcp:127.0.0.1:4951,server,nowait -kernel "$BIN" &
QPID=$!
. "$(dirname "$0")/lib/afrish-boot.sh"
afrish_wait_boot
python3 scripts/shell-demo.py 4950 4951 "$W/screen.png" \
    "gui" "desk mode pointer" "desk open terminal" "desk launcher" "desk tick" "desk verify" > "$W/serial.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/serial.log" | grep -aE '^\[gui\]|\[desk\]|panic|PANIC' | sed 's/^/  | /'
[ -n "${DESK_SHOT_DIR:-}" ] && cp "$W/screen.png" "$DESK_SHOT_DIR/desk-circletick.png"

echo "  --- grading ---"
if grade "$W/serial.log"; then
    rm -rf "$W"
    echo "DESK CIRCLETICK TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "DESK CIRCLETICK TEST FAILED"
exit 1
