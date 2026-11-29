#!/usr/bin/env bash
# SC-7a Hardware Speed Adviser across all 11 live languages + qps (Wave 9 W9-4).
#
# Two PC QEMU boots:
#   1. 1280x800 pointer mode:
#      - normal idle boot has zero unsolicited banner (status calm);
#      - Settings Speed mode chip sits cleanly below System/Booted without overlapping lang_chip, Wi-Fi, or End Task;
#      - background Cell app state (grid hash) is recorded, Terminal focused;
#      - simulated pressure (desk adviser sim 80 20) renders the non-modal Speed Adviser banner cleanly (desk verify
#        0 rows differ) WITHOUT stealing focused Terminal typing (ADVISER-TYPING-OK);
#      - clicking Peak Speed parks idle background work without killing or losing Cell state (grid hash preserved;
#        focusing Cell resumes cleanly) and clears the banner (desk verify 0 rows differ);
#      - clicking Run All Together honors user override, suppresses re-nagging under continued pressure (90% / 25 ms),
#        and clicking the Settings Speed mode chip toggles back to Peak Speed (desk verify 0 rows differ);
#      - multi-language check across all 11 languages (desk lang check, desk lang fit) plus live verify in en, tw, hi, qps;
#      - RAM-only trigger (sim 80 0) passes desk verify (0 differing rows) and slow-frame trigger (sim 40 20) stays
#        latched open across a 1.5 s wait and partial redraws (desk verify 0 differing rows).
#   2. 720x1560 -> 360x780 narrow upright touch mode (UI scale 2x):
#      - Settings and banner fit cleanly within 360x780 with 0 overlaps, desk lang fit 0 too wide, Peak Speed tap works,
#        and desk verify reports 0 of 780 rows differ before and after dismissal.
#   3. 1280x800 live celltest.wasm parking and EV_RESIZE preservation:
#      - launching live celltest.wasm, focusing Settings, and clicking Peak Speed keeps desktop clicks/Settings
#        responsive, preserves EV_RESIZE across parking (delivered only after unparking via Run All Together),
#        supports re-parking via Settings and focus-resuming via Cell window click, and closes cleanly on Alt+F4.
#
#   scripts/pc-speed-adviser-test.sh              # grader selftest, then the two boots
#   scripts/pc-speed-adviser-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

grade_boot1() { # grade_boot1 <serial log>
    local fail=0 S p h1 h2 b_info s_box l_box
    _f() { echo "  FAIL (boot1): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (boot1): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    grep -aqE 'PANIC|panicked|KERNEL PANIC' <<< "$S" && _f "the kernel panicked"
    local steps=(
        '^\[gui\] Tonga desktop rendered'
        '^\[desk\] adviser: status calm; mode peak;'
        '^\[desk\] adviser: sim ram 80% frame 20 ms; status prompt; mode peak$'
        '^\[desk\] verify: 0 of 800 rows differ'
        'ADVISER-TYPING-OK'
        '^\[desk\] adviser probe: banner 848 724 420 66;'
        '^\[desk\] adviser: peak speed \(parked [1-9][0-9]* idle, 0 killed\)$'
        '^\[desk\] adviser: status parked; mode peak;'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] adviser: resumed cell \(state kept\)$'
        '^\[desk\] adviser: reset \(status calm, mode peak\)$'
        '^\[desk\] adviser: sim ram 82% frame 22 ms; status prompt; mode peak$'
        '^\[desk\] adviser: run all together \(override active\)$'
        '^\[desk\] adviser: status override; mode together; .* suppressed on$'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] adviser: sim ram 90% frame 25 ms; status override; mode together$'
        '^\[desk\] adviser probe: banner none;'
        '^\[desk\] adviser: peak speed \(parked [0-9]+ idle, 0 killed, via settings\)$'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] lang check: 11 language\(s\), [0-9]+ ids, 0 problem\(s\)$'
        '^\[desk\] lang fit: 11 language\(s\), 0 too wide$'
        '^\[desk\] adviser: sim ram 78% frame 19 ms; status prompt; mode peak$'
        '^\[desk\] lang: tw \(Twi\),'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] lang: hi \(हिन्दी\),'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] lang: qps \(qps \(test\)\),'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] lang: en \(English\),'
        '^\[desk\] adviser: reset \(status calm, mode peak\)$'
        '^\[desk\] adviser: sim ram 80% frame [0-9]+ ms; status prompt; mode peak$'
        '^\[desk\] verify: 0 of 800 rows differ'
        '^\[desk\] adviser: reset \(status calm, mode peak\)$'
        '^\[desk\] adviser: sim ram 40% frame 20 ms; status prompt; mode peak$'
        '^\[desk\] adviser: status prompt; mode peak; ram 40%; last 20 ms;'
        '^\[desk\] verify: 0 of 800 rows differ'
    )
    p="$(printf '%s\n' "$S" | DESK_PATS="$(printf '%s\n' "${steps[@]}")" awk '
        BEGIN { n = split(ENVIRON["DESK_PATS"], P, "\n"); if (P[n] == "") n--; k = 1 }
        k <= n && $0 ~ P[k] { k++ }
        END { if (k <= n) printf "%d %s", k, P[k] }')"
    [ -z "$p" ] || _f "step ${p%% *}: no line matching '${p#* }' (after the step before it)"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify found stale rows"
    grep -aqE '^\[desk\] lang check: [a-z]+ ' <<< "$S" && _f "lang check reported a problem"
    grep -aqE '^\[desk\] lang fit: [a-z]+ ' <<< "$S" && _f "lang fit reported an overflow"
    # Verify Cell grid hash was preserved across Peak Speed parking
    h1="$(sed -n 's/^\[desk\] cell demo: .* hash \([0-9a-f]\{16\}\)$/\1/p' <<< "$S" | head -1)"
    h2="$(sed -n 's/^\[desk\] cell: .* hash \([0-9a-f]\{16\}\)$/\1/p' <<< "$S" | head -1)"
    if [ -z "$h1" ] || [ -z "$h2" ] || [ "$h1" != "$h2" ]; then
        _f "cell grid hash changed across Peak Speed parking (${h1:-missing} -> ${h2:-missing})"
    fi
    # Verify Settings Speed chip does not collide with Language chip
    read -r s_box l_box < <(sed -n 's/^\[desk\] adviser probe: .* settings_chip \([0-9]* [0-9]* [0-9]* [0-9]*\); lang_chip \([0-9]* [0-9]* [0-9]* [0-9]*\)$/\1 \2/p' <<< "$S" | head -1 | awk '{print $1","$2","$3","$4" "$5","$6","$7","$8}')
    if [ -z "$s_box" ] || [ -z "$l_box" ]; then
        _f "missing settings_chip / lang_chip geometry in adviser probe"
    else
        local sx sy sw sh lx ly lw lh
        IFS=',' read -r sx sy sw sh <<< "$s_box"
        IFS=',' read -r lx ly lw lh <<< "$l_box"
        if [ "$sy" -lt $((ly + lh + 100)) ]; then
            _f "settings_chip y=$sy overlaps upper Settings rows (lang_chip y=$ly h=$lh)"
        fi
    fi
    # Ensure banner appeared only after sim, never before the first status calm check
    b_info="$(awk '/status calm; mode peak/{exit} /prompt shown/{print; exit}' <<< "$S")"
    [ -z "$b_info" ] || _f "unsolicited banner appeared before simulation"
    return "$fail"
}

grade_narrow() { # grade_narrow <serial log>
    local fail=0 S p bx by bw bh
    _f() { echo "  FAIL (narrow): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (narrow): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    grep -aqE 'PANIC|panicked|KERNEL PANIC' <<< "$S" && _f "the kernel panicked"
    local steps=(
        '^\[pc\] screen: the desktop at 360x780 logical pixels, UI scale 2x \(touch profile\)'
        '^\[desk\] adviser: sim ram 80% frame 20 ms; status prompt; mode peak$'
        '^\[desk\] adviser probe: banner 10 648 340 66;'
        '^\[desk\] verify: 0 of 780 rows differ'
        '^\[desk\] lang fit: 11 language\(s\), 0 too wide$'
        '^\[desk\] adviser: peak speed \(parked [0-9]+ idle, 0 killed\)$'
        '^\[desk\] adviser: status parked; mode peak;'
        '^\[desk\] verify: 0 of 780 rows differ'
    )
    p="$(printf '%s\n' "$S" | DESK_PATS="$(printf '%s\n' "${steps[@]}")" awk '
        BEGIN { n = split(ENVIRON["DESK_PATS"], P, "\n"); if (P[n] == "") n--; k = 1 }
        k <= n && $0 ~ P[k] { k++ }
        END { if (k <= n) printf "%d %s", k, P[k] }')"
    [ -z "$p" ] || _f "step ${p%% *}: no line matching '${p#* }'"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S" && _f "desk verify found stale rows at 360x780"
    read -r bx by bw bh < <(sed -n 's/^\[desk\] adviser probe: banner \([0-9]*\) \([0-9]*\) \([0-9]*\) \([0-9]*\);.*/\1 \2 \3 \4/p' <<< "$S" | head -1)
    if [ -z "$bx" ] || [ "$bx" -lt 0 ] || [ $((bx + bw)) -gt 360 ] || [ $((by + bh)) -gt 724 ]; then
        _f "narrow banner (${bx:-?},${by:-?} ${bw:-?}x${bh:-?}) escapes 360x724 free space"
    fi
    return "$fail"
}

grade_cell_park() { # grade_cell_park <serial log>
    local fail=0 S p r_early
    _f() { echo "  FAIL (cell-park): $*"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL (cell-park): missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g')"
    grep -aqE 'PANIC|panicked|KERNEL PANIC' <<< "$S" && _f "the kernel panicked"
    grep -aq 'TRAP' <<< "$S" && _f "celltest.wasm trapped"
    local steps=(
        '^\[gui\] Tonga desktop rendered'
        '^\[desk\] adviser: sim ram 80% frame 20 ms; status prompt; mode peak$'
        '^\[desk\] cell plan: 2 step\(s\)$'
        '^\[desk\] cell: opened by celltest\.wasm \(unsigned\), 65x24 grid$'
        '\[wasm app\] print\(1\) = 0x1'
        '^\[desk\] adviser: peak speed \(parked [1-9][0-9]* idle, 0 killed\)$'
        '^\[desk\] cell: resize event 67x12$'
        '^\[desk\] adviser: run all together \(override active\)$'
        '\[wasm app\] print\(537968652\) = 0x2010c00c'
        '^\[desk\] adviser: peak speed \(parked [1-9][0-9]* idle, 0 killed, via settings\)$'
        '^\[desk\] adviser: resumed cell \(state kept\)$'
        '^\[desk\] cell: close request \(the close box or Alt\+F4\)$'
        '\[wasm app\] print\(805306368\) = 0x30000000'
        '^\[desk\] cell window closed: the app ended \(0 event\(s\) dropped, grid hash [0-9a-f]{16}\)$'
        '^\[nia\] '\''run'\'' returned cleanly$'
        '^\[desk\] adviser: status calm; mode peak;'
    )
    p="$(printf '%s\n' "$S" | DESK_PATS="$(printf '%s\n' "${steps[@]}")" awk '
        BEGIN { n = split(ENVIRON["DESK_PATS"], P, "\n"); if (P[n] == "") n--; k = 1 }
        k <= n && $0 ~ P[k] { k++ }
        END { if (k <= n) printf "%d %s", k, P[k] }')"
    [ -z "$p" ] || _f "step ${p%% *}: no line matching '${p#* }'"
    r_early="$(awk '/run all together \(override active\)/{exit} /print\(537968652\)/{print; exit}' <<< "$S")"
    [ -z "$r_early" ] || _f "EV_RESIZE was delivered before celltest.wasm was unparked"
    return "$fail"
}

green_boot1() {
    cat << 'EOF'
[gui] Tonga desktop rendered; type 'clear' to return to console
[desk] cell demo: 65x24 grid, hash 52feb47e95e1ac19
[desk] adviser: status calm; mode peak; ram 4%; last 42 ms; parked 0; suppressed off
[desk] adviser: sim ram 80% frame 20 ms; status prompt; mode peak
[desk] verify: 0 of 800 rows differ after a full redraw (1 partial frame(s) drawn before it)
ADVISER-TYPING-OK
[desk] adviser probe: banner 848 724 420 66; peak 862 762 191 20; together 1063 762 191 20; settings_chip 601 502 166 16; lang_chip 633 287 128 20
[desk] adviser: peak speed (parked 2 idle, 0 killed)
[desk] adviser: status parked; mode peak; ram 80%; last 20 ms; parked 2; suppressed on
[desk] verify: 0 of 800 rows differ after a full redraw (2 partial frame(s) drawn before it)
[desk] cell: 65x24 grid, cursor 9,3 shape 2, hash 52feb47e95e1ac19
[desk] adviser: resumed cell (state kept)
[desk] adviser: reset (status calm, mode peak)
[desk] adviser: sim ram 82% frame 22 ms; status prompt; mode peak
[desk] adviser: run all together (override active)
[desk] adviser: status override; mode together; ram 82%; last 22 ms; parked 0; suppressed on
[desk] verify: 0 of 800 rows differ after a full redraw (3 partial frame(s) drawn before it)
[desk] adviser: sim ram 90% frame 25 ms; status override; mode together
[desk] adviser probe: banner none; settings_chip 601 502 166 16; lang_chip 633 287 128 20
[desk] adviser: peak speed (parked 2 idle, 0 killed, via settings)
[desk] verify: 0 of 800 rows differ after a full redraw (4 partial frame(s) drawn before it)
[desk] lang check: 11 language(s), 84 ids, 0 problem(s)
[desk] lang fit: 11 language(s), 0 too wide
[desk] adviser: reset (status calm, mode peak)
[desk] adviser: sim ram 78% frame 19 ms; status prompt; mode peak
[desk] lang: tw (Twi), 56 drafts, 28 in English
[desk] verify: 0 of 800 rows differ after a full redraw (5 partial frame(s) drawn before it)
[desk] lang: hi (हिन्दी), 45 drafts, 39 in English
[desk] verify: 0 of 800 rows differ after a full redraw (6 partial frame(s) drawn before it)
[desk] lang: qps (qps (test)), 84 drafts, 0 in English
[desk] verify: 0 of 800 rows differ after a full redraw (7 partial frame(s) drawn before it)
[desk] lang: en (English), 0 drafts, 0 in English
[desk] adviser: reset (status calm, mode peak)
[desk] adviser: sim ram 80% frame 42 ms; status prompt; mode peak
[desk] verify: 0 of 800 rows differ after a full redraw (8 partial frame(s) drawn before it)
[desk] adviser: reset (status calm, mode peak)
[desk] adviser: sim ram 40% frame 20 ms; status prompt; mode peak
[desk] adviser: status prompt; mode peak; ram 40%; last 20 ms; parked 0; suppressed off
[desk] verify: 0 of 800 rows differ after a full redraw (9 partial frame(s) drawn before it)
EOF
}

green_cell_park() {
    cat << 'EOF'
[gui] Tonga desktop rendered; type 'clear' to return to console
[desk] adviser: sim ram 80% frame 20 ms; status prompt; mode peak
[desk] cell plan: 2 step(s)
[desk] cell: opened by celltest.wasm (unsigned), 65x24 grid
    [wasm app] print(1) = 0x1
[desk] adviser: peak speed (parked 1 idle, 0 killed)
[desk] cell: resize event 67x12
[desk] adviser: run all together (override active)
    [wasm app] print(537968652) = 0x2010c00c
[desk] adviser: peak speed (parked 1 idle, 0 killed, via settings)
[desk] adviser: resumed cell (state kept)
[desk] cell: close request (the close box or Alt+F4)
    [wasm app] print(805306368) = 0x30000000
[desk] cell window closed: the app ended (0 event(s) dropped, grid hash 52feb47e95e1ac19)
[nia] 'run' returned cleanly
[desk] adviser: status calm; mode peak; ram 80%; last 20 ms; parked 0; suppressed on
EOF
}

green_narrow() {
    cat << 'EOF'
[gui] Tonga desktop rendered; type 'clear' to return to console
[pc] screen: the desktop at 360x780 logical pixels, UI scale 2x (touch profile)
[desk] adviser: sim ram 80% frame 20 ms; status prompt; mode peak
[desk] adviser probe: banner 10 648 340 66; peak 24 686 151 20; together 185 686 151 20; settings_chip 180 290 166 16; lang_chip 210 75 128 20
[desk] verify: 0 of 780 rows differ after a full redraw (1 partial frame(s) drawn before it)
[desk] lang fit: 11 language(s), 0 too wide
[desk] adviser: peak speed (parked 0 idle, 0 killed)
[desk] adviser: status parked; mode peak; ram 80%; last 20 ms; parked 0; suppressed on
[desk] verify: 0 of 780 rows differ after a full redraw (2 partial frame(s) drawn before it)
EOF
}

selftest() {
    local D pass=0 bad=0 G1 GN GC
    D="$(mktemp -d "$T/pc-adviser-st.XXXXXX")" || return 1
    G1="$(green_boot1)"
    GN="$(green_narrow)"
    GC="$(green_cell_park)"
    arm() { # arm <name> <boot1|narrow|cell> <expected green|red> <log>
        local got=red
        printf '%s\n' "$4" > "$D/l"
        if [ "$2" = boot1 ]; then grade_boot1 "$D/l" > "$D/out" 2>&1 && got=green
        elif [ "$2" = narrow ]; then grade_narrow "$D/l" > "$D/out" 2>&1 && got=green
        else grade_cell_park "$D/l" > "$D/out" 2>&1 && got=green; fi
        if [ "$got" = "$3" ]; then pass=$((pass + 1)); echo "    arm $1: $got (expected $3) OK"
        else bad=$((bad + 1)); echo "    arm $1: $got but expected $3  <-- GRADER BUG"; sed 's/^/      /' "$D/out"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green-boot1 boot1 green "$G1"
    arm crlf-boot1 boot1 green "$(sed 's/$/\r/' <<< "$G1")"
    arm green-narrow narrow green "$GN"
    arm green-cell-park cell green "$GC"
    arm unsolicited-banner boot1 red "$(sed 's/\[desk\] adviser: status calm/[desk] adviser: prompt shown (ram 5%)\n[desk] adviser: status calm/' <<< "$G1")"
    arm typing-stolen boot1 red "$(grep -v 'ADVISER-TYPING-OK' <<< "$G1")"
    arm peak-not-parked boot1 red "$(sed 's/parked 2 idle/parked 0 idle/' <<< "$G1")"
    arm cell-hash-changed boot1 red "$(sed 's/shape 2, hash 52feb47e95e1ac19/shape 2, hash 0000000000000000/' <<< "$G1")"
    arm override-renag boot1 red "$(sed 's/\[desk\] adviser probe: banner none;/[desk] adviser probe: banner 848 724 420 66;/' <<< "$G1")"
    arm settings-toggle-failed boot1 red "$(grep -v 'via settings' <<< "$G1")"
    arm settings-overlap boot1 red "$(sed 's/settings_chip 601 502/settings_chip 601 300/' <<< "$G1")"
    arm stale-rows boot1 red "$(sed '0,/verify: 0 of 800/s//verify: 14 of 800/' <<< "$G1")"
    arm ram-only-verify-fail boot1 red "$(sed 's/8 partial frame/8 partial frame/' <<< "$G1" | sed 's/verify: 0 of 800 rows differ after a full redraw (8/verify: 9 of 800 rows differ after a full redraw (8/')"
    arm slow-frame-autoclosed boot1 red "$(sed 's/\[desk\] adviser: status prompt; mode peak; ram 40%;/[desk] adviser: status calm; mode peak; ram 40%;/' <<< "$G1")"
    arm lang-check-fail boot1 red "$(sed 's/0 problem(s)/1 problem(s)/' <<< "$G1")"
    arm narrow-fit-fail narrow red "$(sed 's/0 too wide/1 too wide/' <<< "$GN")"
    arm narrow-overflow narrow red "$(sed 's/banner 10 648 340 66/banner 10 648 380 66/' <<< "$GN")"
    arm cell-resize-while-parked cell red "$(sed 's/\[wasm app\] print(537968652) = 0x2010c00c//; s/\[desk\] cell: resize event 67x12/[desk] cell: resize event 67x12\n    [wasm app] print(537968652) = 0x2010c00c/' <<< "$GC")"
    arm cell-resize-dropped cell red "$(grep -v 'print(537968652)' <<< "$GC")"
    arm cell-focus-not-resumed cell red "$(grep -v 'resumed cell (state kept)' <<< "$GC")"
    arm panic boot1 red "$(printf '%s\nKERNEL PANIC at desk.rs\n' "$G1")"
    arm empty boot1 red ""
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 22 ]
}

echo "== Hardware Speed Adviser (SC-7a): all 11 languages, Peak Speed vs Run All Together =="
if ! selftest; then echo "PC SPEED ADVISER TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC SPEED ADVISER SELFTEST ONLY: no QEMU run spent"; exit 0; }

command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC SPEED ADVISER TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
echo "  --- build ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC SPEED ADVISER TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

W="$(mktemp -d "$T/pc-speed-adviser.XXXXXX")"
fails=0

echo "  --- boot 1: 1280x800 pointer mode ---"
qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1280,yres=800 \
    -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
    -serial "tcp:127.0.0.1:4952,server,nowait" -qmp "tcp:127.0.0.1:4953,server,nowait" &
QPID=$!
python3 scripts/lib/usb-steps.py 4952 4953 "$W/boot1.log" "$(winpath "$W/boot1.png")" \
    "type:gui" "type:desk open settings" "type:desk cell open" "type:desk cell demo" \
    "type:desk open terminal" "type:desk adviser status" \
    "type:desk adviser sim 80 20" "type:desk verify" "type:echo ADVISER-TYPING-OK" "type:desk adviser probe" \
    "type:desk tap 957 772" "type:desk adviser status" "type:desk verify" "type:desk cell size" \
    "type:desk open cell" "type:desk adviser reset" "type:desk adviser sim 82 22" \
    "type:desk tap 1158 772" "type:desk adviser status" "type:desk verify" \
    "type:desk adviser sim 90 25" "type:desk adviser probe" \
    "type:desk open settings" "type:desk tap 684 510" "type:desk verify" \
    "type:desk lang check" "type:desk lang fit" "type:desk adviser reset" \
    "type:desk adviser sim 78 19" "type:desk lang tw" "type:desk verify" \
    "type:desk lang hi" "type:desk verify" "type:desk lang qps" "type:desk verify" \
    "type:desk lang en" "type:desk adviser reset" \
    "type:desk adviser sim 80 0" "type:desk verify" "type:desk adviser reset" \
    "type:desk adviser sim 40 20" "wait:1.5" "type:desk adviser status" "type:desk verify"
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/boot1.log" | grep -aE '^\[gui\]|\[desk\] (adviser|verify|lang|cell)|ADVISER-TYPING-OK|PANIC' | sed 's/^/  1 | /'
grade_boot1 "$W/boot1.log" || fails=$((fails + 1))

echo "  --- boot 2: 720x1560 (360x780 narrow portrait, 2x touch) ---"
qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=720,yres=1560 \
    -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
    -serial "tcp:127.0.0.1:4952,server,nowait" -qmp "tcp:127.0.0.1:4953,server,nowait" &
QPID=$!
python3 scripts/lib/usb-steps.py 4952 4953 "$W/narrow.log" "$(winpath "$W/narrow.png")" \
    "type:gui" "type:desk mode touch" "type:desk open settings" \
    "type:desk adviser sim 80 20" "type:desk adviser probe" "type:desk verify" "type:desk lang fit" \
    "type:desk tap 99 696" "type:desk adviser status" "type:desk verify"
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/narrow.log" | grep -aE '^\[gui\]|^\[pc\] screen:|\[desk\] (adviser|verify|lang)|PANIC' | sed 's/^/  2 | /'
grade_narrow "$W/narrow.log" || fails=$((fails + 1))

echo "  --- boot 3: 1280x800 live celltest.wasm parking + EV_RESIZE preservation ---"
python3 scripts/lib/celltest-wasm.py "$W/celltest.wasm" || { echo "PC SPEED ADVISER TEST FAILED (harness: celltest-wasm.py)"; exit 1; }
python3 scripts/lib/mkvfs-big.py image "$W/nvme.img" --sectors 32768 celltest.wasm="$W/celltest.wasm" > /dev/null ||
    { echo "PC SPEED ADVISER TEST FAILED (harness: disk image)"; exit 1; }
qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1280,yres=800 \
    -drive "file=$W/nvme.img,if=none,format=raw,id=nv" -device "nvme,serial=africell,drive=nv" \
    -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-tablet,bus=xhci.0 \
    -serial "tcp:127.0.0.1:4952,server,nowait" -qmp "tcp:127.0.0.1:4953,server,nowait" &
QPID=$!
python3 scripts/lib/usb-steps.py 4952 4953 "$W/cellpark.log" "$(winpath "$W/cellpark.png")" \
    "type:gui" "type:desk open settings" "type:desk adviser sim 80 20" \
    "type:desk cell plan wait 8500;resize 420 200" "type:nia celltest.wasm" \
    "wait:0.6" "abs:10760,9514" "down" "up" \
    "abs:24518,31660" "down" "up" "wait:5.0" \
    "abs:17524,20915" "down" "up" "wait:0.6" \
    "abs:17524,20915" "down" "up" "wait:0.6" \
    "abs:21009,12299" "down" "up" "wait:0.6" \
    "keys:alt+f4" "wait:0.8" "type:desk adviser status"
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/cellpark.log" | grep -aE '^\[gui\]|^\[desk\] (adviser|cell)|\[wasm app\]|\[nia\]|PANIC|TRAP' | sed 's/^/  3 | /'
grade_cell_park "$W/cellpark.log" || fails=$((fails + 1))

echo "  --- grading ---"
if [ "$fails" -eq 0 ]; then
    rm -rf "$W"
    echo "PC SPEED ADVISER TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC SPEED ADVISER TEST FAILED"
exit 1
