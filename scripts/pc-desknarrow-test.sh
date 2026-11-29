#!/usr/bin/env bash
# The desk on a phone held upright, at its narrowest (the architect's OK, 22 Nov 2026: MIN_LOGICAL_W = 360).
#
# The touch profile on a screen taller than wide lays the desk out at least 360 logical px wide (landscape and the
# pointer profile keep 640x480), and the automatic scale takes the largest that keeps 360x640: a 720x1560 screen is
# 360x780 at 2x, a 768x1664 one 384x832 at 2x. Below 482 px the lying bar stacks network and power in one column by
# the bell and its app tiles give way from the right (the Circle holds every app). Two boots, typed on the USB
# keyboard: gui, desk mode touch, Files and Terminal open, desk bar, desk list, the Circle (desk verify circle: a
# typed Enter while the Circle is open is its walk's), an unsigned app's title
# (desk cell titletest), desk lang fit, desk verify twice, then desk mode pointer. Graded, at each size:
#   - the desk's size line at 2x with touch, and back to the 640 floor (720x1200 or 768x1200 at 1x) with the pointer;
#   - `desk bar`: lying, narrow, 2 app tiles at 360 (the right group from x 222), 3 at 384 (from x 246);
#   - Terminal maximised above the bar (0,0 360x724 or 384x776) and in front;
#   - `desk lang fit`: all 11 languages fit (an unsigned app's title takes 1x text when 2x would not);
#   - `desk verify`: 0 rows differ, with the Circle open and with the unsigned title;
#   - the screenshot: the screen's size; the bar's night where the next app tile would have been (no tile drawn
#     under the network column), the woven edge, Terminal's body.
#   scripts/pc-desknarrow-test.sh              # grader selftest, then the two boots
#   scripts/pc-desknarrow-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

# per size: logical width, height, app tiles, the right group's x, the screen, the pointer floor's height
SIZES=("360 780 2 222 720x1560 1200" "384 832 3 246 768x1664 1200")

points() { # points <w> <h> <tiles>: the bar's night where tile <tiles>+1 would be, the woven edge, Terminal's body
    local w="$1" h="$2" k="$3"
    echo "$((8 + (k + 1) * 54 + 12 + 22)),$((h - 26)) 2,$((h - 56)) $((w - 8)),$((h / 2))"
}
want_px() { # want_px <point index>
    case "$1" in
        0) echo 100C0A ;; # the bar's night: no tile here
        1) echo C8963A ;; # the woven edge on the bar: gold-deep
        2) echo 0E0B09 ;; # Terminal's body
    esac
}

grade() { # grade <serial> <pixels> <w> <h> <tiles> <right x> <screen> <pointer h>
    local fail=0 S P w="$3" h="$4" k="$5" rx="$6" scr="$7" ph="$8" i p got
    _f() { echo "  FAIL ($w): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL ($w): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//; s/[[:space:]]*$//')"
    P="$(tr -d '\r' < "$2" 2> /dev/null)"
    has() { grep -aqxF "$1" <<< "$S" || _f "no line: $1"; }
    grep -aqE 'PANIC|panicked' <<< "$S" && _f "the kernel panicked"
    has "[pc] screen: the desktop at ${w}x${h} logical pixels, UI scale 2x (touch profile)"
    has "[desk] bar: lying, narrow, $k app tile(s), the right group from x $rx"
    has "[desk] window terminal at 0,0 size ${w}x$((h - 56)) focused"
    has "[desk] lang fit: 11 language(s), 0 too wide"
    has "[desk] cell titletest: averyveryverylongname.wa (unsigned, Close anyway offered)"
    [ "$(grep -acE '^\[desk\] verify: 0 of '"$h"' rows differ after a full redraw' <<< "$S")" -eq 2 ] ||
        _f "desk verify did not find 0 of $h rows twice"
    has "[pc] screen: the desktop at ${scr%x*}x$ph logical pixels, UI scale 1x (pointer profile)"
    grep -aqxF "size=$scr" <<< "$P" || _f "the screenshot is not $scr: $(grep -a '^size=' <<< "$P")"
    i=0
    for p in $(points "$w" "$h" "$k"); do
        got="$(sed -n "s/^$p=//p" <<< "$P")"
        [ "$got" = "$(want_px $i)" ] || _f "pixel $p is ${got:-missing}, not $(want_px $i)"
        i=$((i + 1))
    done
    return "$fail"
}

green() { # green <w> <h> <tiles> <right x> <screen> <pointer h>: a serial log that passes
    printf '%s\n' "[gui] Tonga desktop rendered; type 'clear' to return to console" \
        "[pc] screen: the desktop at $1x$2 logical pixels, UI scale 2x (touch profile)" \
        "[desk] bar: lying, narrow, $3 app tile(s), the right group from x $4" \
        "[desk] window terminal at 0,0 size $1x$(($2 - 56)) focused" \
        "[desk] verify: 0 of $2 rows differ after a full redraw (2 partial frame(s) drawn before it)" \
        "[desk] cell titletest: averyveryverylongname.wa (unsigned, Close anyway offered)" \
        "[desk] lang fit: 11 language(s), 0 too wide" \
        "[desk] verify: 0 of $2 rows differ after a full redraw (1 partial frame(s) drawn before it)" \
        "[pc] screen: the desktop at ${5%x*}x$6 logical pixels, UI scale 1x (pointer profile)"
}
gpx() { # gpx <w> <h> <tiles> <screen>: pixels that pass
    local i=0 p
    echo "size=$4"
    for p in $(points "$1" "$2" "$3"); do echo "$p=$(want_px $i)"; i=$((i + 1)); done
}

selftest() {
    local D pass=0 bad=0 G X
    D="$(mktemp -d "$T/pc-desknarrow-selftest.XXXXXX")" || return 1
    arm() { # arm <name> <expected> <serial> <pixels>
        local got
        printf '%s\n' "$3" > "$D/s"
        printf '%s\n' "$4" > "$D/p"
        if grade "$D/s" "$D/p" 360 780 2 222 720x1560 1200 > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    G="$(green 360 780 2 222 720x1560 1200)"
    X="$(gpx 360 780 2 720x1560)"
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$G" "$X"
    arm crlf green "$(sed 's/$/\r/' <<< "$G")" "$X"
    if grade <(green 384 832 3 246 768x1664 1200) <(gpx 384 832 3 768x1664) 384 832 3 246 768x1664 1200 > "$D/log" 2>&1; then
        pass=$((pass+1)); echo "    green-384: green (expected green) OK"
    else bad=$((bad+1)); echo "    green-384: red but expected green  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    arm still-640 red "$(sed 's/at 360x780 logical pixels, UI scale 2x/at 720x1560 logical pixels, UI scale 1x/' <<< "$G")" "$X"
    arm wide-bar red "$(sed 's/bar: lying, narrow, 2 app tile(s), the right group from x 222/bar: lying, 4 app tile(s), the right group from x 170/' <<< "$G")" "$X"
    arm three-tiles red "$(sed 's/narrow, 2 app tile(s)/narrow, 3 app tile(s)/' <<< "$G")" "$X"
    arm under-bar red "$(sed 's/size 360x724 focused/size 360x780 focused/' <<< "$G")" "$X"
    arm misfit red "$(sed 's/11 language(s), 0 too wide/11 language(s), 11 too wide/' <<< "$G")" "$X"
    arm stale-rows red "$(sed '0,/verify: 0 of 780/s/verify: 0 of 780/verify: 4 of 780/' <<< "$G")" "$X"
    arm floor-stays red "$(grep -v 'pointer profile' <<< "$G")" "$X"
    arm tile-under-glyphs red "$G" "$(sed 's/^\(204,[0-9]*\)=.*/\1=2A211B/' <<< "$X")"
    arm no-bar red "$G" "$(sed 's/^\(2,[0-9]*\)=.*/\1=0E0B09/' <<< "$X")"
    arm landscape red "$G" "$(sed 's/^size=.*/size=1280x800/' <<< "$X")"
    arm panic red "$(printf '%s\nKERNEL PANIC at desk.rs\n' "$G")" "$X"
    arm empty red "" ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 15 ]
}

echo "== the desk held upright at its narrowest (360 and 384 logical px, touch) =="
if ! selftest; then echo "PC DESKNARROW TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC DESKNARROW SELFTEST ONLY: no measurement taken"; exit 0; }

echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC DESKNARROW TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

W="$(mktemp -d "$T/pc-desknarrow.XXXXXX")"
fails=0
for size in "${SIZES[@]}"; do
    read -r w h k rx scr ph <<< "$size"
    qemu-system-aarch64 -M virt -m 256M -display none -vga none -device "VGA,xres=${scr%x*},yres=${scr#*x}" \
        -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
        -serial "tcp:127.0.0.1:4948,server,nowait" -qmp "tcp:127.0.0.1:4949,server,nowait" &
    QPID=$!
    python3 scripts/lib/usb-steps.py 4948 4949 "$W/serial-$w.log" "$(winpath "$W/shot-$w.png")" \
        "type:gui" "type:desk mode touch" "wait:1" "type:desk open files" "type:desk open terminal" "type:desk bar" \
        "type:desk list" "type:desk verify circle" "wait:1" "keys:esc" "wait:1" \
        "type:desk cell open" "type:desk cell titletest averyveryverylongname.wasm" "type:desk lang fit" \
        "type:desk verify" "type:desk cell titletest off" "type:desk cell close" "type:desk open terminal" "wait:1" \
        "type:desk mode pointer" "wait:1" "type:desk mode touch" "wait:2"
    kill "$QPID" 2> /dev/null
    wait "$QPID" 2> /dev/null
    python3 scripts/lib/png-px.py "$W/shot-$w.png" --desk 2 $(points "$w" "$h" "$k") size > "$W/pixels-$w.txt" 2>&1
    tr -d '\r' < "$W/serial-$w.log" | grep -aE '^\[gui\]|\[desk\] (bar|window|verify|lang fit|cell titletest)|^\[pc\] screen: the desktop' |
        sed "s/^/  $w | /"
    sed "s/^/  $w px /" "$W/pixels-$w.txt"
    [ -n "${DESK_SHOT_DIR:-}" ] && cp "$W/shot-$w.png" "$DESK_SHOT_DIR/pc-desknarrow-$w.png"
    grade "$W/serial-$w.log" "$W/pixels-$w.txt" "$w" "$h" "$k" "$rx" "$scr" "$ph" || fails=$((fails + 1))
done

echo "  --- grading ---"
if [ "$fails" -eq 0 ]; then
    rm -rf "$W"
    echo "PC DESKNARROW TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC DESKNARROW TEST FAILED"
exit 1
