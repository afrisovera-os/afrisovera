#!/usr/bin/env bash
# pc-compositor: Wave 18-D verification for 2D dirty-rect blitting, deterministic backdrop blur,
# 4 pointer cursors (arrow, resize-h, resize-v, resize-diag), and 16-slot Notification Center.
#
#   scripts/pc-compositor-test.sh              # grader selftest + live QEMU verification
#   scripts/pc-compositor-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <serial_log>
    local fail=0 S p0 p1 delta
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(clean "$1")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "the kernel panicked"

    grep -aqE '^\[desk\] cursor=arrow copy_pixels=[0-9]+$' <<< "$S" || _f "missing arrow cursor line"
    grep -aqE '^\[desk\] cursor=resize-h copy_pixels=[0-9]+$' <<< "$S" || _f "missing resize-h cursor line"
    grep -aqE '^\[desk\] cursor=resize-v copy_pixels=[0-9]+$' <<< "$S" || _f "missing resize-v cursor line"
    grep -aqE '^\[desk\] cursor=resize-diag copy_pixels=[0-9]+$' <<< "$S" || _f "missing resize-diag cursor line"

    p0="$(grep -aE '^\[desk\] cursor=arrow copy_pixels=[0-9]+$' <<< "$S" | sed -n '1p' | sed -nE 's/.*copy_pixels=([0-9]+)$/\1/p')"
    p1="$(grep -aE '^\[desk\] cursor=arrow copy_pixels=[0-9]+$' <<< "$S" | sed -n '2p' | sed -nE 's/.*copy_pixels=([0-9]+)$/\1/p')"
    if [ -z "$p0" ] || [ -z "$p1" ]; then
        _f "missing before/after copy_pixels readings"
    else
        delta=$((p1 - p0))
        if [ "$delta" -le 0 ] || [ "$delta" -ge 5000 ]; then
            _f "2D cursor copy_pixels delta out of range (delta=$delta, expected 1..4999)"
        fi
    fi

    [ "$(grep -acE '^\[desk\] verify: 0 of 768 rows differ' <<< "$S")" -ge 6 ] \
        || _f "desk verify did not pass cleanly 6 times"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify reported stale rows"

    grep -aqE '^\[desk\] notes: kept=1[2-6] unread=1[2-6] cap=16 clear_xy=[0-9]+,[0-9]+$' <<< "$S" \
        || _f "Notification Center did not retain 12+ unread notices under cap=16"
    [ "$(grep -acE '^\[desk\] notes cleared$' <<< "$S")" -ge 2 ] \
        || _f "expected both graphical Clear tap and desk notes clear CLI to log cleared"
    grep -aqE '^\[desk\] notes: kept=0 unread=0 cap=16 clear_xy=[0-9]+,[0-9]+$' <<< "$S" \
        || _f "notifications were not cleared to kept=0 unread=0"

    return "$fail"
}

GOOD='[gui] Tonga desktop rendered; type clear to return to console
[desk] open files
[desk] window files at 120,80 size 372x250 focused
[desk] cursor=arrow copy_pixels=786432
[desk] cursor=resize-h copy_pixels=786657
[desk] cursor=resize-v copy_pixels=786882
[desk] cursor=resize-diag copy_pixels=787107
[desk] cursor=arrow copy_pixels=787332
[desk] verify: 0 of 768 rows differ after a full redraw (0 partial frame(s) drawn before it)
[desk] launcher open
[desk] verify: 0 of 768 rows differ after a full redraw (2 partial frame(s) drawn before it)
[desk] notified: w18_note_12
[desk] notes: kept=13 unread=13 cap=16 clear_xy=300,320
[desk] notifications open
[desk] verify: 0 of 768 rows differ after a full redraw (4 partial frame(s) drawn before it)
[desk] notes cleared
[desk] verify: 0 of 768 rows differ after a full redraw (6 partial frame(s) drawn before it)
[desk] notified: w18_note_after
[desk] notes cleared
[desk] notes: kept=0 unread=0 cap=16 clear_xy=300,320
[desk] verify: 0 of 768 rows differ after a full redraw (7 partial frame(s) drawn before it)
[desk] kazi: panel open
[desk] verify: 0 of 768 rows differ after a full redraw (8 partial frame(s) drawn before it)'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-compositor-selftest.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/s.log"
        if grade "$D/s.log" > "$D/out.log" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/out.log"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD"
    arm panic red "$GOOD"$'\n''KERNEL PANIC: test'
    arm verify-stale red "$(sed 's/verify: 0 of 768/verify: 4 of 768/' <<< "$GOOD")"
    arm missing-resize-diag red "$(grep -v 'cursor=resize-diag' <<< "$GOOD")"
    arm cursor-fullrow-bloat red "$(sed 's/copy_pixels=787332/copy_pixels=848000/' <<< "$GOOD")"
    arm notes-cap8 red "$(sed 's/kept=13 unread=13 cap=16/kept=8 unread=8 cap=8/' <<< "$GOOD")"
    arm notes-not-cleared red "$(sed 's/kept=0 unread=0/kept=1 unread=1/' <<< "$GOOD")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-compositor: Wave 18-D 2D blitter, backdrop blur, 4 cursors, notifications =="
selftest || { echo "PC COMPOSITOR TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC COMPOSITOR SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC COMPOSITOR TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-compositor.XXXXXX")"
PORT="${CMP_PORT:-6430}"

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1024,yres=768 \
    -device qemu-xhci -device usb-mouse \
    -serial "tcp:127.0.0.1:$PORT,server,nowait" &
QPID=$!

$PY -u - "$PORT" > "$W/serial.log" 2>&1 << 'PYEOF'
import re, socket, sys, time

port = int(sys.argv[1])
PROMPT = b"afrisovera> "

def connect(p):
    for _ in range(120):
        try:
            s = socket.create_connection(("127.0.0.1", p), timeout=10)
            s.settimeout(5)
            return s
        except OSError:
            time.sleep(0.25)
    raise RuntimeError("serial connect timeout")

s = connect(port)
buf = bytearray()

def read_until(needle, timeout=60):
    deadline = time.time() + timeout
    while needle not in buf:
        left = deadline - time.time()
        if left <= 0:
            sys.stdout.buffer.write(buf)
            raise TimeoutError(f"timeout waiting for {needle!r}")
        s.settimeout(min(left, 2.0))
        try:
            chunk = s.recv(4096)
            if not chunk:
                break
            buf.extend(chunk)
        except socket.timeout:
            pass
    idx = buf.find(needle)
    if idx < 0:
        out = bytes(buf)
        buf.clear()
        return out
    out = bytes(buf[:idx + len(needle)])
    del buf[:idx + len(needle)]
    return out

def cmd(c):
    s.sendall((c + "\n").encode())
    res = read_until(PROMPT)
    sys.stdout.buffer.write(res)
    sys.stdout.buffer.flush()
    return res

sys.stdout.buffer.write(read_until(PROMPT, timeout=90))
cmd("gui")
cmd("screen ui 1.5")
cmd("desk open files")
cmd("desk notes clear")
out = cmd("desk list").decode("utf-8", errors="replace")
m = re.search(r"window files at (-?\d+),(\d+) size (\d+)x(\d+)", out)
if not m:
    raise RuntimeError(f"failed to parse files geometry from: {out!r}")
wx, wy, ww, wh = (int(v) for v in m.groups())
cx, cy = wx + ww // 2, wy + wh // 2

for hx, hy in [
    (cx, cy),
    (wx + ww - 2, wy + wh // 2),
    (wx + ww // 2, wy + wh - 2),
    (wx + ww - 3, wy + wh - 3),
    (cx, cy),
]:
    cmd(f"desk hover {hx} {hy}")
    cmd("desk cursor")

cmd("desk verify")
cmd("desk launcher")
cmd("desk verify")
cmd("desk key esc")
for i in range(1, 13):
    cmd(f"desk notify w18_note_{i}")
ns_out = cmd("desk notes status").decode("utf-8", errors="replace")
nm = re.search(r"clear_xy=(\d+),(\d+)", ns_out)
if not nm:
    raise RuntimeError(f"failed to parse clear_xy from: {ns_out!r}")
clx, cly = int(nm.group(1)), int(nm.group(2))
cmd("desk notes")
cmd("desk verify")
cmd(f"desk tap {clx} {cly}")
cmd("desk verify")
cmd("desk notify w18_note_after")
cmd("desk notes clear")
cmd("desk notes status")
cmd("desk verify")
cmd("desk notes")
cmd("desk kazi open")
cmd("desk verify")
cmd("poweroff")
s.close()
PYEOF
PYRC=$?
kill "$QPID" 2> /dev/null || true
wait "$QPID" 2> /dev/null || true

grep -aE '^\[gui\]|^\[desk\]|PANIC|panicked' "$W/serial.log" | sed 's/^/  | /'
if [ "$PYRC" -ne 0 ]; then
    echo "  harness error pyrc=$PYRC (logs in $W)"
    echo "PC COMPOSITOR TEST FAILED"
    exit 1
fi

echo "  --- grading ---"
if grade "$W/serial.log"; then
    rm -rf "$W"
    echo "PC COMPOSITOR TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC COMPOSITOR TEST FAILED"
exit 1
