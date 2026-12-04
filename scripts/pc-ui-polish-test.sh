#!/usr/bin/env bash
# pc-ui-polish: Wave 18-D2..D5 UI polish & interactive verification:
#   - Notification Center wrapping + per-row [x] dismiss + row click-to-app
#   - Picha 1-step Undo + 2x Zoom + zero frame leaks
#   - Files Size/Name sort toggle + inline Quick-Look PNG preview + cache cleanup (0 leaked frames)
#   - Live 4-edge/corner smooth resize + responsive 2-column Settings (bw >= 560)
#   - Terminal scrollbar & clean verify
#
#   scripts/pc-ui-polish-test.sh              # grader selftest + live QEMU verification
#   scripts/pc-ui-polish-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <serial_log>
    local fail=0 S f_base f_picha f_files_pre f_files_post
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(clean "$1")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "the kernel panicked"

    grep -aqE '^\[desk\] note dismissed$' <<< "$S" || _f "per-row [x] dismiss did not log [desk] note dismissed"
    grep -aqE '^\[desk\] notes: kept=1 unread=0 cap=16 ' <<< "$S" || _f "expected kept=1 after dismissing 1 of 2 notices"
    grep -aqE '^\[desk\] note jump files$' <<< "$S" || _f "clicking notice row did not jump to Files"

    grep -aqE '^\[picha\] undone \(120x90\)$' <<< "$S" || _f "picha undo did not restore 120x90 image"
    grep -aqE '^\[picha\] zoom=2x$' <<< "$S" || _f "picha zoom=2x did not activate"
    grep -aqE '^\[picha\] zoom=1x$' <<< "$S" || _f "picha zoom=1x did not restore"
    grep -aqE '^\[picha\] saved snap_ui\.png' <<< "$S" || _f "picha did not save snap_ui.png"

    grep -aqE '^\[desk\] files: sort=size$' <<< "$S" || _f "clicking Files Size header did not log sort=size"
    grep -aqE '^\[desk\] files: selected snap_ui\.png$' <<< "$S" || _f "Files did not select snap_ui.png for inline thumbnail preview"
    grep -aqE '^\[desk\] files: search=snap \(1 match\)$' <<< "$S" || _f "Files search did not match snap_ui.png"
    grep -aqE '^\[desk\] files: search=clear \([0-9]+ match\)$' <<< "$S" || _f "Files search clear did not restore listing"

    grep -aqE '^\[kazi\] prio #1=true$' <<< "$S" || _f "Kazi GUI per-row prio toggle failed"
    grep -aqE '^\[kazi\] removed #1$' <<< "$S" || _f "Kazi GUI per-row delete failed"

    grep -aqE '^\[desk\] resized settings to (5[6-9][0-9]|[6-9][0-9][0-9]|[1-9][0-9]{3,})x[0-9]+$' <<< "$S" \
        || _f "live 4-edge resize did not widen Settings to >= 560 px"
    grep -aqE '^\[desk\] settings: wallpaper off$' <<< "$S" || _f "2-column Settings left column click did not toggle wallpaper"

    [ "$(grep -acE '^\[desk\] verify: 0 of [0-9]+ rows differ' <<< "$S")" -ge 10 ] \
        || _f "expected at least 10 clean desk verify passes"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify reported stale rows"

    f_base="$(grep -aE '^TAG_F_BASE used=[0-9]+' <<< "$S" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    f_picha="$(grep -aE '^TAG_F_PICHA used=[0-9]+' <<< "$S" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    f_files_pre="$(grep -aE '^TAG_F_FILES_PRE used=[0-9]+' <<< "$S" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    f_files_post="$(grep -aE '^TAG_F_FILES_POST used=[0-9]+' <<< "$S" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    if [ -z "$f_base" ] || [ -z "$f_picha" ] || [ -z "$f_files_pre" ] || [ -z "$f_files_post" ]; then
        _f "missing frame pool baseline/after readings"
    else
        [ "$f_picha" -eq "$f_base" ] || _f "picha leaked frames across open/undo/zoom/close ($f_base -> $f_picha)"
        [ "$f_files_post" -eq "$f_files_pre" ] || _f "Files thumbnail preview leaked frames on close ($f_files_pre -> $f_files_post)"
    fi

    return "$fail"
}

GOOD='[gui] Tonga desktop rendered; type clear to return to console
[desk] notified: picha saved snap_ui.png cleanly to disk now
[desk] notified: w18_note_dismiss_target
[desk] notifications open
[desk] verify: 0 of 800 rows differ after a full redraw (1 partial frame(s) drawn before it)
[desk] note dismissed
[desk] notes: kept=1 unread=0 cap=16 clear_xy=342,390
[desk] verify: 0 of 800 rows differ after a full redraw (2 partial frame(s) drawn before it)
[desk] note jump files
[desk] verify: 0 of 800 rows differ after a full redraw (3 partial frame(s) drawn before it)
TAG_F_BASE used=1350
[picha] new 80x60
[picha] undone (120x90)
[picha] zoom=2x
[picha] zoom=1x
[picha] saved snap_ui.png (1600 bytes)
TAG_F_PICHA used=1350
[desk] open files
[desk] files: sort=size
[desk] verify: 0 of 800 rows differ after a full redraw (4 partial frame(s) drawn before it)
TAG_F_FILES_PRE used=1350
[desk] files: selected snap_ui.png
[desk] verify: 0 of 800 rows differ after a full redraw (5 partial frame(s) drawn before it)
[desk] files: search=snap (1 match)
[desk] verify: 0 of 800 rows differ after a full redraw (6 partial frame(s) drawn before it)
[desk] files: search=clear (2 match)
[desk] close files
TAG_F_FILES_POST used=1350
[desk] open settings
[desk] resized settings to 600x300
[desk] verify: 0 of 800 rows differ after a full redraw (7 partial frame(s) drawn before it)
[desk] settings: wallpaper off
[desk] open terminal
[desk] verify: 0 of 800 rows differ after a full redraw (8 partial frame(s) drawn before it)
[kazi] open
[kazi] verify
[desk] verify: 0 of 800 rows differ after a full redraw (9 partial frame(s) drawn before it)
[kazi] prio #1=true
[kazi] removed #1
[desk] verify: 0 of 800 rows differ after a full redraw (10 partial frame(s) drawn before it)'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-ui-polish-selftest.XXXXXX")" || return 1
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
    arm dismiss-missing red "$(grep -v 'note dismissed' <<< "$GOOD")"
    arm jump-missing red "$(grep -v 'note jump files' <<< "$GOOD")"
    arm undo-missing red "$(grep -v 'undone (120x90)' <<< "$GOOD")"
    arm zoom-missing red "$(grep -v 'zoom=2x' <<< "$GOOD")"
    arm sort-missing red "$(grep -v 'sort=size' <<< "$GOOD")"
    arm files-search-missing red "$(grep -v 'search=snap' <<< "$GOOD")"
    arm kazi-prio-missing red "$(grep -v 'prio #1=true' <<< "$GOOD")"
    arm kazi-del-missing red "$(grep -v 'removed #1' <<< "$GOOD")"
    arm thumb-leak red "$(sed 's/TAG_F_FILES_POST used=1350/TAG_F_FILES_POST used=1358/' <<< "$GOOD")"
    arm picha-leak red "$(sed 's/TAG_F_PICHA used=1350/TAG_F_PICHA used=1354/' <<< "$GOOD")"
    arm settings-narrow red "$(sed 's/resized settings to 600x300/resized settings to 420x300/' <<< "$GOOD")"
    arm verify-stale red "$(sed 's/verify: 0 of 800/verify: 3 of 800/' <<< "$GOOD")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-ui-polish: Wave 18-D2..D5 UI polish & interactive verification =="
selftest || { echo "PC UI POLISH TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC UI POLISH SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC UI POLISH TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-ui-polish.XXXXXX")"
IMG="$W/disk.img"
printf 'boot-seed\n' > "$W/seed.txt"
$PY scripts/lib/mkvfs-big.py image "$IMG" --sectors 2048 seed.txt="$W/seed.txt" || {
    rm -rf "$W"; echo "PC UI POLISH TEST FAILED (mkvfs-big)"; exit 1
}
PORT="${UIP_PORT:-6440}"

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1280,yres=800 \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -device qemu-xhci -device usb-mouse \
    -fw_cfg name=opt/afrisovera/names-serial,string=1 \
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

def frames_used(tag):
    out = cmd("frame").decode("utf-8", errors="replace")
    m = re.search(r"frames: PC frame pool.*?(\d+)\s+used", out)
    if not m:
        raise RuntimeError(f"failed to parse frame pool from: {out!r}")
    print(f"\n{tag} used={m.group(1)}", flush=True)

sys.stdout.buffer.write(read_until(PROMPT, timeout=90))
cmd("gui")
cmd("screen ui 1.5")

# 1. Notification Center: wrapped long message, per-row [x] dismiss, row click-to-app
cmd("desk notes clear")
cmd('desk notify "picha saved snap_ui.png cleanly to disk now"')
cmd("desk notify w18_note_dismiss_target")
ns_out = cmd("desk notes status").decode("utf-8", errors="replace")
nm = re.search(r"clear_xy=(\d+),(\d+)", ns_out)
if not nm:
    raise RuntimeError(f"failed to parse clear_xy from: {ns_out!r}")
clx, cly = int(nm.group(1)), int(nm.group(2))
cmd("desk notes")
cmd("desk verify")
# Top row [x] sits horizontally aligned with clear_xy and 20 px lower (ny + 34)
cmd(f"desk tap {clx} {cly + 20}")
cmd("desk notes status")
cmd("desk verify")
# Remaining top row points to Files ("picha saved...")
cmd(f"desk tap {clx - 90} {cly + 20}")
cmd("desk verify")
cmd("desk close files")

# 2. Picha undo + 2x zoom + PNG save + 0 leaked frames
frames_used("TAG_F_BASE")
cmd("picha new 120 90")
cmd("picha box 2 10 10 60 50")
cmd("picha brush 5 60 45 14")
cmd("picha undo")
cmd("picha zoom 2")
cmd("picha zoom 1")
cmd("picha save snap_ui.png")
cmd("picha close")
cmd("picha new 1 4")
cmd("picha zoom 2")
cmd("desk verify")
cmd("picha close")
frames_used("TAG_F_PICHA")

# 3. Files sort toggle + inline Quick-Look PNG thumbnail preview + cache free on close
cmd("desk open files")
out = cmd("desk list").decode("utf-8", errors="replace")
m = re.search(r"window files at (-?\d+),(\d+) size (\d+)x(\d+)", out)
if not m:
    raise RuntimeError(f"failed to parse files geometry from: {out!r}")
wx, wy, ww, wh = (int(v) for v in m.groups())
split = max(150, (ww * 46) // 100)
cmd(f"desk tap {wx + split - 24} {wy + 26 + 10}")
cmd("desk verify")
frames_used("TAG_F_FILES_PRE")
cmd(f"desk tap {wx + 60} {wy + 26 + 22 + 8}")
cmd("desk select snap_ui.png")
cmd("desk verify")
cmd("desk files search snap")
cmd("desk verify")
cmd("desk files search clear")
cmd("desk close files")
frames_used("TAG_F_FILES_POST")

# 4. Live smooth 4-edge resize + responsive 2-column Settings (bw >= 560)
cmd("desk open settings")
sout = cmd("desk list").decode("utf-8", errors="replace")
sm = re.search(r"window settings at (-?\d+),(\d+) size (\d+)x(\d+)", sout)
if not sm:
    raise RuntimeError(f"failed to parse settings geometry from: {sout!r}")
sx, sy, sw, sh = (int(v) for v in sm.groups())
if sx >= 260:
    cmd("desk press settings left -220 0")
else:
    cmd("desk press settings right 220 0")
cmd("desk verify")
sout2 = cmd("desk list").decode("utf-8", errors="replace")
sm2 = re.search(r"window settings at (-?\d+),(\d+) size (\d+)x(\d+)", sout2)
if not sm2:
    raise RuntimeError(f"failed to parse resized settings from: {sout2!r}")
sx2, sy2, sw2, sh2 = (int(v) for v in sm2.groups())
bw2 = sw2 - 2
col_w = (bw2 - 42) // 2
# Tap wallpaper switch in left column of 2-col Settings (body_x = 14 + col_w - 20, body_y = 165)
cmd(f"desk tap {sx2 + 1 + 14 + col_w - 20} {sy2 + 26 + 165}")

# 5. Terminal open + clean verify
cmd("desk open terminal")
cmd("desk verify")

# 6. Kazi Task Notes GUI CRUD (inline bar + per-row ! prio & X delete)
cmd("tasks add GUI Task")
cmd("tasks open")
cmd("desk verify")
kp = cmd("tasks probe").decode("utf-8", errors="replace")
km = re.search(r"row0_prio=(-?\d+),(-?\d+) row0_del=(-?\d+),(-?\d+) input=(-?\d+),(-?\d+) prio=(-?\d+),(-?\d+)", kp)
if not km:
    raise RuntimeError(f"failed to parse tasks probe from: {kp!r}")
kpx, kpy, kdx, kdy, kix, kiy, kfx, kfy = (int(v) for v in km.groups())
cmd(f"desk tap {kix} {kiy}")
cmd(f"desk tap {kfx} {kfy}")
cmd(f"desk tap {kpx} {kpy}")
cmd(f"desk tap {kdx} {kdy}")
cmd("desk verify")
cmd("tasks close")
cmd("poweroff")
s.close()
PYEOF
PYRC=$?
kill "$QPID" 2> /dev/null || true
wait "$QPID" 2> /dev/null || true

grep -aE '^\[gui\]|^\[desk\]|^\[picha\]|^\[kazi\]|^TAG_F_|PANIC|panicked' "$W/serial.log" | sed 's/^/  | /'
if [ "$PYRC" -ne 0 ]; then
    echo "  harness error pyrc=$PYRC (logs in $W)"
    echo "PC UI POLISH TEST FAILED"
    exit 1
fi

echo "  --- grading ---"
if grade "$W/serial.log"; then
    rm -rf "$W"
    echo "PC UI POLISH TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC UI POLISH TEST FAILED"
exit 1
