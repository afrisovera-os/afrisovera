#!/usr/bin/env bash
# Safe updates U4 follow-up (15 Nov 2026): the trial mark on the Spine. While a new version runs on trial nothing is
# saved, and the Spine says so for as long as the trial runs: an OCHRE band (D08A2E) with dark text, "TRIAL" over
# "unsaved", above the power button (the architect's note 1; the desk designer's look; TRIAL_MARK_PLAN.md).
#
# The PC kernel with the test rig's opt/afrisovera/trial-short (fw_cfg; never on a real PC), which lets
# `desk trialmark` show, probe, tap and clear the mark without a whole trial (pc-updatetry covers the trial itself).
# Four QEMU runs:
#   1. upright, 1280x800: the mark shown for version 2; at UI scale 1, 1.5 and 2 the probe (the band's colour at its
#      top row), a tap on its middle through the normal click path (the hit test) and, at 1 and 2, desk verify; then
#      the mark cleared, desk verify and the probe again; desk lang fit; the mark shown again for the screenshot.
#   2. lying, 640x1024 in the touch profile: the phrase on the bar, between the app tiles and the network glyph.
#   3. lying, 768x1024 with the test rig's `desk trialmark strip`: the strip above the bar, which the free space gives
#      up (24 px), forced where the phrase would fit on the bar (the strip's own layout at a wide width).
#   4. lying, 720x1560 (360x780 logical at UI scale 2, MIN_LOGICAL_W, the desk designer's narrow bar): the phrase
#      cannot fit on the bar there, so the strip shows for real, nothing forced.
#   In 2, 3 and 4: a window open (touch fills the free space), desk verify (it settles the frames first, so the probe
#   reads the finished screen), the probe, a tap, desk list, desk verify.
# Graded:
#   - the probe finds OCHRE (D08A2E) at every scale while the mark is shown, and "none" after it is cleared;
#   - every tap posts the notice (a sign that only explains itself, never a button);
#   - desk verify: 0 rows differ after the mark appears and after it clears (its box damaged on both changes);
#   - desk lang fit: 0 too wide (each word fits where it is drawn, in every language);
#   - lying: on the bar at 640, between the tiles (286) and 10 px before the network glyph (440), the free space and
#     the window ending at the bar (968); the strip at 768 (0 944
#     768x24, the free space and the window end at 944, above the strip); the strip at 360 unforced (0 700 360x24, the
#     free space and the window end at 700);
#   - no panic.
# The four screenshots go to build/shots/ (the desk designer's evidence: the upright band with the power and
# network marks, the bell run, the forced strip and the narrow strip, each with a window).
#   scripts/pc-desktrial-test.sh [--selftest]
cd "$(dirname "$0")/.." || exit 1
T="${TMPDIR:-/tmp}"

grade() { # grade <serial log>
    local L fail=0 n
    L="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    n="$(grep -acE '^\[desk\] trial mark: at -?[0-9]+ [0-9]+ [0-9]+x[0-9]+, colour D08A2E at ' <<< "$L")"
    [ "$n" -eq 3 ] || { echo "  FAIL: the probe found the ochre band $n time(s), not 3 (scales 1, 1.5, 2)"; fail=1; }
    n="$(grep -acx '\[desk\] trial mark: the notice posted' <<< "$L")"
    [ "$n" -eq 3 ] || { echo "  FAIL: $n tap(s) on the mark posted the notice, not 3"; fail=1; }
    n="$(grep -acE '^\[desk\] verify: 0 of [0-9]+ rows differ after a full redraw' <<< "$L")"
    [ "$n" -eq 3 ] || { echo "  FAIL: desk verify was clean $n time(s), not 3"; fail=1; }
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$L" && { echo "  FAIL: desk verify found rows that differ"; fail=1; }
    grep -aqx '\[desk\] trial mark: cleared' <<< "$L" || { echo "  FAIL: the mark was not cleared"; fail=1; }
    grep -aqx '\[desk\] trial mark: none' <<< "$L" || { echo "  FAIL: the probe still finds the mark after it was cleared"; fail=1; }
    grep -aqE '^\[desk\] lang fit: [0-9]+ language\(s\), 0 too wide' <<< "$L" || { echo "  FAIL: desk lang fit: a word is too wide"; fail=1; }
    grep -aqiE 'panic' <<< "$L" && { echo "  FAIL: panic"; fail=1; }
    return $fail
}

grade_lying() { # grade_lying <serial log> <bell|strip|narrow>
    local L fail=0 n probe win
    L="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    if [ "$2" = bell ]; then
        probe='^\[desk\] trial mark: at [0-9]+ 972 [0-9]+x52, colour D08A2E at [0-9]+ [0-9]+; free space ends at 968$'
        win='^\[desk\] window files at 0,0 size 640x968'
    elif [ "$2" = narrow ]; then
        # the narrow desk at MIN_LOGICAL_W: 2x, the strip unforced
        grep -aqF '[pc] screen: the desktop at 360x780 logical pixels, UI scale 2x (touch profile)' <<< "$L" ||
            { echo "  FAIL ($2): the desk is not 360x780 logical at 2x"; fail=1; }
        grep -aqF 'strip forced' <<< "$L" && { echo "  FAIL ($2): the strip was forced; here it must show by itself"; fail=1; }
        probe='^\[desk\] trial mark: at 0 700 360x24, colour D08A2E at [0-9]+ [0-9]+; free space ends at 700$'
        win='^\[desk\] window files at 0,0 size 360x700'
    else
        grep -aqx '\[desk\] trial mark: the strip forced (test rig)' <<< "$L" || { echo "  FAIL ($2): the strip was not forced"; fail=1; }
        probe='^\[desk\] trial mark: at 0 944 768x24, colour D08A2E at [0-9]+ [0-9]+; free space ends at 944$'
        win='^\[desk\] window files at 0,0 size 768x944'
    fi
    grep -aqE "$probe" <<< "$L" || { echo "  FAIL ($2): the probe did not find the ochre mark where it belongs, with the free space ending above it"; fail=1; }
    if [ "$2" = bell ]; then
        # on the bar it ends 10 px before the network glyph (W-190 = 450 at 640) and starts right of the tiles (286)
        local x w
        read -r x w < <(sed -n 's/^\[desk\] trial mark: at \([0-9]*\) 972 \([0-9]*\)x52,.*/\1 \2/p' <<< "$L" | head -1)
        { [ -n "$x" ] && [ $((x + w)) -le 440 ] && [ "$x" -ge 286 ]; } ||
            { echo "  FAIL (bell): the mark (x ${x:-?}, ${w:-?} wide) is not between the tiles (286) and the network glyph (440)"; fail=1; }
    fi
    grep -aqE "$win" <<< "$L" || { echo "  FAIL ($2): the open window does not stop where the free space ends"; fail=1; }
    n="$(grep -acx '\[desk\] trial mark: the notice posted' <<< "$L")"
    [ "$n" -eq 1 ] || { echo "  FAIL ($2): $n tap(s) posted the notice, not 1"; fail=1; }
    grep -aqE '^\[desk\] verify: 0 of [0-9]+ rows differ after a full redraw' <<< "$L" || { echo "  FAIL ($2): desk verify was not clean"; fail=1; }
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$L" && { echo "  FAIL ($2): desk verify found rows that differ"; fail=1; }
    grep -aqiE 'panic' <<< "$L" && { echo "  FAIL ($2): panic"; fail=1; }
    return $fail
}

selftest_lying() {
    local W pass=0 bad=0
    W="$(mktemp -d "$T/pc-desktrial-st2.XXXXXX")"
    {
        echo '[desk] window files at 0,0 size 640x968'
        echo '[desk] trial mark: at 340 972 100x52, colour D08A2E at 390 975; free space ends at 968'
        echo '[desk] trial mark: the notice posted'
        echo '[desk] verify: 0 of 1024 rows differ after a full redraw (2 partial frame(s) drawn before it)'
    } > "$W/bell.log"
    {
        echo '[desk] trial mark: the strip forced (test rig)'
        echo '[desk] window files at 0,0 size 768x944'
        echo '[desk] trial mark: at 0 944 768x24, colour D08A2E at 384 947; free space ends at 944'
        echo '[desk] trial mark: the notice posted'
        echo '[desk] verify: 0 of 1024 rows differ after a full redraw (2 partial frame(s) drawn before it)'
    } > "$W/strip.log"
    {
        echo '[pc] screen: the desktop at 360x780 logical pixels, UI scale 2x (touch profile)'
        echo '[desk] window files at 0,0 size 360x700'
        echo '[desk] trial mark: at 0 700 360x24, colour D08A2E at 360 1406; free space ends at 700'
        echo '[desk] trial mark: the notice posted'
        echo '[desk] verify: 0 of 1560 rows differ after a full redraw (2 partial frame(s) drawn before it)'
    } > "$W/narrow.log"
    arm() { # arm <name> <kind> <expect> <sed>
        sed "$4" "$W/$2.log" > "$W/$1.log"
        local got=red
        grade_lying "$W/$1.log" "$2" > "$W/out" 2>&1 && got=green
        if [ "$got" = "$3" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $3) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $3  <-- GRADER BUG"; sed 's/^/      /' "$W/out"; fi
    }
    arm bell-good bell green 's/^$//'
    arm strip-good strip green 's/^$//'
    arm bell-under-window bell red 's/free space ends at 968/free space ends at 1024/'
    arm strip-not-given strip red 's/free space ends at 944/free space ends at 968/'
    arm strip-window-under strip red 's/size 768x944/size 768x968/'
    arm strip-on-tiles strip red 's/at 0 944 768x24/at 0 972 768x52/'
    arm strip-not-forced strip red '/strip forced/d'
    arm bell-over-glyphs bell red 's/at 340 972 100x52/at 344 972 100x52/'
    arm bell-over-tiles bell red 's/at 340 972 100x52/at 250 972 100x52/'
    arm strip-wrong-colour strip red 's/colour D08A2E/colour 16110E/'
    arm bell-tap-missed bell red '/notice posted/d'
    arm strip-verify-rows strip red 's/verify: 0 of/verify: 3 of/'
    arm strip-panic strip red '$a KERNEL PANIC'
    arm narrow-good narrow green 's/^$//'
    arm narrow-forced narrow red '1i [desk] trial mark: the strip forced (test rig)'
    arm narrow-on-bar narrow red 's/at 0 700 360x24/at 100 728 100x52/'
    arm narrow-at-640 narrow red 's/at 360x780 logical pixels, UI scale 2x/at 720x1560 logical pixels, UI scale 1x/'
    rm -rf "$W"
    echo "  grader selftest (lying): $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 17 ]
}

selftest() {
    local W pass=0 bad=0
    W="$(mktemp -d "$T/pc-desktrial-st.XXXXXX")"
    {
        echo '[gui] the desktop is up'
        echo '[desk] trial mark: version 2'
        for sc in 1 1.5 2; do
            echo '[desk] trial mark: at 0 636 40x30, colour D08A2E at 20 639'
            echo '[desk] trial mark: the notice posted'
            [ "$sc" = 1.5 ] || echo '[desk] verify: 0 of 800 rows differ after a full redraw (3 partial frame(s) drawn before it)'
        done
        echo '[desk] trial mark: cleared'
        echo '[desk] verify: 0 of 800 rows differ after a full redraw (1 partial frame(s) drawn before it)'
        echo '[desk] trial mark: none'
        echo '[desk] lang fit: 3 language(s), 0 too wide'
    } > "$W/good.log"
    arm() { # arm <name> <expect> <sed>
        sed "$3" "$W/good.log" > "$W/$1.log"
        local got=red
        grade "$W/$1.log" > "$W/out" 2>&1 && got=green
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$W/out"; fi
    }
    arm all-good green 's/^$//'
    arm wrong-colour red '0,/colour D08A2E/s/colour D08A2E/colour 16110E/'
    arm tap-missed red '0,/notice posted/{/notice posted/d}'
    arm verify-rows red '0,/verify: 0 of/s/verify: 0 of/verify: 7 of/'
    arm not-cleared red '/trial mark: cleared/d'
    arm still-shown red 's/trial mark: none/trial mark: at 0 636 40x30, colour D08A2E at 20 639/'
    arm too-wide red 's/0 too wide/1 too wide/'
    arm panic red '$a KERNEL PANIC'
    rm -rf "$W"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 8 ]
}

echo "== PC desk: the trial mark on the Spine (safe updates U4 follow-up) =="
if ! selftest || ! selftest_lying; then echo "PC DESKTRIAL TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC DESKTRIAL SELFTEST ONLY: no measurement taken"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC DESKTRIAL TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC DESKTRIAL TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

W="$(mktemp -d "$T/pc-desktrial.XXXXXX")"
qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1280,yres=800 \
    -fw_cfg name=opt/afrisovera/trial-short,string=1 \
    -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
    -serial "tcp:127.0.0.1:4956,server,nowait" -qmp "tcp:127.0.0.1:4957,server,nowait" &
QPID=$!
python3 scripts/lib/usb-steps.py 4956 4957 "$W/serial.log" "$(winpath "$W/shot.png")" \
    "type:gui" "type:screen ui 1" "type:desk trialmark 2" "wait:1" \
    "type:desk trialmark probe" "type:desk trialmark tap" "type:desk verify" \
    "type:screen ui 1.5" "wait:1" "type:desk trialmark probe" "type:desk trialmark tap" \
    "type:screen ui 2" "wait:1" "type:desk trialmark probe" "type:desk trialmark tap" "type:desk verify" \
    "type:desk trialmark 0" "wait:1" "type:desk verify" "type:desk trialmark probe" \
    "type:screen ui 1" "type:desk lang fit" "type:desk trialmark 2" "wait:2"
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/serial.log" | grep -aE '^\[gui\]|\[desk\] (trial|verify|lang fit)|^screen: the desktop' | sed 's/^/  | /'

lying() { # lying <kind> <xres>x<yres> <port> [extra trialmark argument]
    qemu-system-aarch64 -M virt -m 256M -display none -vga none -device "VGA,xres=${2%x*},yres=${2#*x}" \
        -fw_cfg name=opt/afrisovera/trial-short,string=1 \
        -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
        -serial "tcp:127.0.0.1:$3,server,nowait" -qmp "tcp:127.0.0.1:$(($3 + 1)),server,nowait" &
    QPID=$!
    local extra="wait:0"
    [ -n "${4:-}" ] && extra="type:desk trialmark $4"
    python3 scripts/lib/usb-steps.py "$3" "$(($3 + 1))" "$W/$1.log" "$(winpath "$W/$1.png")" \
        "type:gui" "type:desk mode touch" "type:desk open files" "wait:1" \
        "type:desk trialmark 2" "$extra" "wait:1" "type:desk verify" "type:desk trialmark probe" "type:desk trialmark tap" \
        "type:desk list" "type:desk verify" "wait:2"
    kill "$QPID" 2> /dev/null
    wait "$QPID" 2> /dev/null
    tr -d '\r' < "$W/$1.log" | grep -aE '\[desk\] (trial|verify|window)|screen: the desktop' | sed "s/^/  | $1: /"
}
lying bell 640x1024 4958
lying strip 768x1024 4960 strip
lying narrow 720x1560 4962
mkdir -p build/shots
cp "$W/shot.png" build/shots/desktrial-upright.png 2> /dev/null
cp "$W/bell.png" build/shots/desktrial-bell.png 2> /dev/null
cp "$W/strip.png" build/shots/desktrial-strip.png 2> /dev/null
cp "$W/narrow.png" build/shots/desktrial-narrow.png 2> /dev/null

echo "  --- grading ---"
ok=1
grade "$W/serial.log" || ok=0
grade_lying "$W/bell.log" bell || ok=0
grade_lying "$W/strip.log" strip || ok=0
grade_lying "$W/narrow.log" narrow || ok=0
if [ "$ok" = 1 ]; then
    rm -rf "$W"
    echo "PC DESKTRIAL TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC DESKTRIAL TEST FAILED"
exit 1
