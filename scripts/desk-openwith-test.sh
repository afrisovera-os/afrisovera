#!/usr/bin/env bash
# Files' Open and the Hati and Hesabu tiles (OPEN_WITH_PLAN.md step 3; the architect's verdict, 22 Nov 2026).
#
# A disk holds a.md, a name with a carriage return in it, b.csv and its sidecar b.csv.fmt, c.xyz, noext, a left-over
# sidecar lone.csv.fmt (its file gone), d.csv marked damaged (its checksum wrong) and a name that is not UTF-8. On the
# ARM kernel with that disk, `gui`, Files open, and the suite grades:
#   `desk files`: b.csv.fmt is not listed, lone.csv.fmt is listed as left over, and the slot count counts the hidden
#     file too ("L listed, N of 24 files used": N is L plus one);
#   Enter (pressed once the shell waits: `desk later 300 key enter`) on c.xyz, noext, d.csv, the non-UTF-8 name and
#     the carriage-return name (reached with the Down key from a.md) says each one's line on Files' status line and
#     starts nothing; `desk select b.csv.fmt` is refused (not listed); Open while a command runs says the shell is
#     busy;
#   Enter on a.md starts Hati (`[desk] files: open a.md with hati.wasm`, Hati's cell window opens signed), and on b.csv
#     starts Hesabu; the Hati and Hesabu tiles start their apps; each app runs exactly twice and nothing else opens;
#   Delete twice on b.csv deletes it and b.csv.fmt in the same action (the first press only asks); Delete twice on
#     lone.csv.fmt deletes it; the carriage-return name (never opened) can be deleted, shown escaped as e\x0D.md;
#     the last listing has none of the three; `desk verify` finds 0 rows; no panic, no TRAP.
#   Names reach the console only under the test rig (the architect, 22 Nov): this suite is a debug ARM build, and a
#   PC walk gets fw_cfg opt/afrisovera/names-serial.
#   scripts/desk-openwith-test.sh              # grader selftest, then the boot
#   scripts/desk-openwith-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

CLOSE=(":1c" "~0.8" "~3.5" ":1c" "@cell window closed" "~1")
STEPS=("gui" "desk mode pointer" "desk open files" "desk files"
       "desk select c.xyz" "desk later 300 key enter" "~1"
       "desk select noext" "desk later 300 key enter" "~1"
       "desk select b.csv.fmt"
       "desk select d.csv" "desk later 300 key enter" "~1"
       "desk select ?" "desk later 300 key enter" "~1"
       "desk select a.md" "desk later 300 key down" "~1" "desk later 300 key enter" "~1"
       "desk select a.md" "desk open-file"
       "desk select a.md" "desk later 300 key enter" "@opened by hati.wasm" "~3" "!hati-open" "${CLOSE[@]}"
       "desk open files" "desk select b.csv" "desk later 300 key enter" "@opened by hesabu.wasm" "~3" "!hesabu-open"
       "${CLOSE[@]}"
       "&desk later 500 tile hati.wasm" "@opened by hati.wasm" "~2" "${CLOSE[@]}"
       "&desk later 500 tile hesabu.wasm" "@opened by hesabu.wasm" "~2" "${CLOSE[@]}"
       "desk open files" "desk select b.csv" "desk later 300 key delete" "~1" "desk later 300 key delete" "~1"
       "desk files"
       "desk select lone.csv.fmt" "!left-over" "desk later 300 key delete" "~1" "desk later 300 key delete" "~1"
       "desk select a.md" "desk later 300 key down" "~1" "desk later 300 key delete" "~1" "desk later 300 key delete" "~1"
       "desk files" "desk verify" "!files-end")

grade() { # grade <serial log>
    local fail=0 S n first last listed used
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log"; return 1; }
    S="$(tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//' | tr -d '\000-\010\013-\037\177' | sed 's/[[:space:]]*$//')"
    has() { grep -aqxF "$1" <<< "$S" || _f "no line: $1"; }
    count() { grep -acxF "$1" <<< "$S"; }
    grep -aqE 'PANIC|panicked|\[nia\] TRAP' <<< "$S" && _f "the kernel panicked, faulted or an app trapped"
    # the listings: the first (everything there) and the last (after the deletes)
    # (the kernel counts the listed names itself: the line of names stops at 128 bytes)
    first="$(grep -aE '^\[desk\] files: .*; [0-9]+ listed, [0-9]+ of 24 files used$' <<< "$S" | head -1)"
    last="$(grep -aE '^\[desk\] files: .*; [0-9]+ listed, [0-9]+ of 24 files used$' <<< "$S" | tail -1)"
    n="$(grep -acE '^\[desk\] files: .*; [0-9]+ listed, [0-9]+ of 24 files used$' <<< "$S")"
    [ "$n" -eq 3 ] || _f "$n Files listing(s), not 3"
    if [ -n "$first" ]; then
        grep -aqE '(:| )b\.csv( |;)' <<< "$first" || _f "the first listing has no b.csv: $first"
        grep -aqF 'b.csv.fmt' <<< "$first" && _f "the first listing shows the sidecar b.csv.fmt: $first"
        grep -aqF ' lone.csv.fmt(left-over)' <<< "$first" || _f "lone.csv.fmt is not listed as left over: $first"
        listed="$(sed -E 's/.*; ([0-9]+) listed, .*/\1/' <<< "$first")"
        used="$(sed -E 's/.* ([0-9]+) of 24 files used$/\1/' <<< "$first")"
        [ "$used" -eq $((listed + 1)) ] || _f "the slot count is $used, not the $listed listed files plus the hidden one"
    fi
    if [ -n "$last" ]; then
        grep -aqE '(:| )b\.csv( |;)' <<< "$last" && _f "b.csv is still listed after its delete: $last"
        grep -aqF 'lone.csv.fmt' <<< "$last" && _f "lone.csv.fmt is still listed after its delete: $last"
        listed="$(sed -E 's/.*; ([0-9]+) listed, .*/\1/' <<< "$last")"
        used="$(sed -E 's/.* ([0-9]+) of 24 files used$/\1/' <<< "$last")"
        [ "$used" -eq "$listed" ] || _f "after the deletes the slot count is $used, not the $listed listed files"
    fi
    # the refusals, each on Files' status line, nothing started
    has "[desk] files: No app opens .xyz files yet"
    has "[desk] files: No app opens this file: it has no .md, .csv or .txt ending"
    has "desk: 'b.csv.fmt' is not listed (a sidecar of a file that is there)"
    has "[desk] files: d.csv was damaged by a power cut; not opened"
    n="$(count "[desk] files: This file's name cannot be opened")"
    [ "$n" -eq 2 ] || _f "$n refusal(s) of a name that cannot be opened, not 2 (not UTF-8; a carriage return)"
    has "[desk] files: Not opened: the shell is busy"
    # the opens: exactly the two by Files and the two by the tiles
    has "[desk] files: open a.md with hati.wasm"
    has "[desk] files: open b.csv with hesabu.wasm"
    n="$(grep -acE '^\[desk\] files: open ' <<< "$S")"
    [ "$n" -eq 2 ] || _f "Files opened $n file(s), not 2"
    has "[desk] circle: start hati.wasm"
    has "[desk] circle: start hesabu.wasm"
    for app in hati hesabu; do
        n="$(grep -acE "^\[desk\] cell: opened by $app\.wasm \(signed\), [0-9]+x[0-9]+ grid$" <<< "$S")"
        [ "$n" -eq 2 ] || _f "$app's cell window opened signed $n time(s), not 2"
    done
    n="$(grep -acE '^\[desk\] cell: opened by ' <<< "$S")"
    [ "$n" -eq 4 ] || _f "$n app window(s) opened, not 4"
    # the deletes: a first press asks, the second deletes the file and its sidecar together
    has "[desk] files: Press Delete again to delete b.csv"
    has "[desk] files: deleted b.csv"
    has "[desk] files: deleted b.csv.fmt with it"
    has "[desk] files: Deleted b.csv"
    has "[desk] files: Press Delete again to delete lone.csv.fmt"
    has "[desk] files: deleted lone.csv.fmt"
    has "[desk] files: Press Delete again to delete e\x0D.md"
    has "[desk] files: Deleted e\x0D.md"
    grep -aqE '^\[desk\] verify: 0 of [0-9]+ rows differ after a full redraw' <<< "$S" || _f "desk verify did not find 0 rows"
    return "$fail"
}

GREEN="afrisovera> desk files
[desk] files: a.md e.md b.csv c.xyz noext lone.csv.fmt(left-over) d.csv ?; 8 listed, 9 of 24 files used
afrisovera> desk select c.xyz
[desk] files: selected c.xyz
[desk] later: key 13
[desk] files: No app opens .xyz files yet
[desk] files: No app opens this file: it has no .md, .csv or .txt ending
afrisovera> desk select b.csv.fmt
desk: 'b.csv.fmt' is not listed (a sidecar of a file that is there)
[desk] files: d.csv was damaged by a power cut; not opened
[desk] files: This file's name cannot be opened
[desk] files: This file's name cannot be opened
afrisovera> desk open-file
[desk] files: Not opened: the shell is busy
[desk] files: open a.md with hati.wasm
nia hati.wasm
[desk] cell: opened by hati.wasm (signed), 65x24 grid
[desk] cell window closed: the app ended (0 event(s) dropped, grid hash 0123456789abcdef)
[desk] files: open b.csv with hesabu.wasm
nia hesabu.wasm
[desk] cell: opened by hesabu.wasm (signed), 65x24 grid
[desk] cell window closed: the app ended (0 event(s) dropped, grid hash 0123456789abcdef)
[desk] circle: start hati.wasm
[desk] cell: opened by hati.wasm (signed), 65x24 grid
[desk] circle: start hesabu.wasm
[desk] cell: opened by hesabu.wasm (signed), 65x24 grid
[desk] files: Press Delete again to delete b.csv
[desk] files: deleted b.csv
[desk] files: deleted b.csv.fmt with it
[desk] files: Deleted b.csv
[desk] files: a.md e.md c.xyz noext lone.csv.fmt(left-over) d.csv ?; 7 listed, 7 of 24 files used
[desk] files: Press Delete again to delete lone.csv.fmt
[desk] files: deleted lone.csv.fmt
[desk] files: Deleted lone.csv.fmt
[desk] files: Press Delete again to delete e\x0D.md
[desk] files: deleted e.md
[desk] files: Deleted e\x0D.md
[desk] files: a.md e.md c.xyz noext d.csv ?; 6 listed, 6 of 24 files used
[desk] verify: 0 of 480 rows differ after a full redraw (30 partial frame(s) drawn before it)"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/desk-openwith-selftest.XXXXXX")" || return 1
    case_() { # case_ <name> <expected green|red> <log>
        local got
        printf '%s\n' "$3" > "$D/l"
        if grade "$D/l" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$D/log"; fi
    }
    one() { awk -v t="$1" 'index($0, t) && !d {d=1; next} 1' <<< "$GREEN"; } # GREEN without the first line holding $1
    echo "  --- grader selftest (no QEMU) ---"
    case_ green green "$GREEN"
    case_ crlf green "$(sed 's/$/\r/' <<< "$GREEN")"
    case_ empty red ""
    case_ panic red "$(printf '%s\nKERNEL PANIC at desk.rs\n' "$GREEN")"
    case_ trap red "$(printf '%s\n[nia] TRAP in hesabu.wasm\n' "$GREEN")"
    case_ sidecar-listed red "$(sed '0,/ b.csv c.xyz/s/ b.csv c.xyz/ b.csv b.csv.fmt c.xyz/' <<< "$GREEN")"
    case_ left-over-hidden red "$(sed '0,/ lone.csv.fmt(left-over)/s/ lone.csv.fmt(left-over)//' <<< "$GREEN")"
    case_ count-without-hidden red "$(sed '0,/9 of 24/s/9 of 24/8 of 24/' <<< "$GREEN")"
    case_ xyz-guessed red "$(sed 's/No app opens .xyz files yet/open c.xyz with hati.wasm/' <<< "$GREEN")"
    case_ no-ending-quiet red "$(one 'it has no .md')"
    case_ sidecar-selected red "$(sed "s/desk: 'b.csv.fmt' is not listed.*/[desk] files: selected b.csv.fmt/" <<< "$GREEN")"
    case_ damaged-opened red "$(sed 's/d.csv was damaged by a power cut; not opened/open d.csv with hesabu.wasm/' <<< "$GREEN")"
    case_ cr-name-opened red "$(one "name cannot be opened")"
    case_ busy-opened red "$(sed 's/Not opened: the shell is busy/open a.md with hati.wasm/' <<< "$GREEN")"
    case_ hati-not-started red "$(one 'opened by hati.wasm')"
    case_ hesabu-tile-missing red "$(one 'circle: start hesabu.wasm')"
    case_ unsigned red "$(sed '0,/hesabu.wasm (signed)/s/hesabu.wasm (signed)/hesabu.wasm (unsigned)/' <<< "$GREEN")"
    case_ delete-no-ask red "$(one 'Press Delete again to delete b.csv')"
    case_ sidecar-kept red "$(one 'deleted b.csv.fmt with it')"
    case_ still-listed red "$(sed 's/a.md e.md c.xyz noext d.csv ?; 6 listed, 6 of 24/a.md e.md b.csv c.xyz noext d.csv ?; 7 listed, 7 of 24/' <<< "$GREEN")"
    case_ orphan-kept red "$(sed 's/a.md e.md c.xyz noext d.csv ?; 6 listed, 6 of 24/a.md e.md c.xyz noext lone.csv.fmt(left-over) d.csv ?; 7 listed, 7 of 24/' <<< "$GREEN")"
    case_ cr-name-kept red "$(one 'Deleted e')"
    case_ stale-rows red "$(sed 's/verify: 0 of 480/verify: 5 of 480/' <<< "$GREEN")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 23 ]
}

echo "== Files' Open and the Hati and Hesabu tiles: one table, a reason for every refusal, sidecars with their file =="
if ! selftest; then echo "DESK OPENWITH TEST FAILED (grader selftest): no QEMU run spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "DESK OPENWITH SELFTEST ONLY: no measurement taken"; exit 0; }

W="$(mktemp -d "$T/desk-openwith.XXXXXX")"
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }
BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
[ -r "$BIN" ] || { echo "DESK OPENWITH TEST FAILED (harness: $BIN was not built)"; exit 1; }

# the disk: slot order is the list's order; slot 1's name gets a carriage return, slot 7 (d.csv) a wrong checksum
# (damaged), slot 8's name a byte that is not UTF-8
mkdir -p "$W/m" "$W/shots"
printf '# Hello\n\nA page.\n' > "$W/m/a.md"
printf 'x\n' > "$W/m/x"
printf '1,2\n3,4\n' > "$W/m/b.csv"
IMG="$W/disk.img"
$PY scripts/lib/mkvfs-big.py image "$IMG" --sectors 2048 a.md="$W/m/a.md" eQ.md="$W/m/x" b.csv="$W/m/b.csv" \
    b.csv.fmt="$W/m/x" c.xyz="$W/m/x" noext="$W/m/x" lone.csv.fmt="$W/m/x" d.csv="$W/m/b.csv" gQ.md="$W/m/x" > /dev/null ||
    { echo "DESK OPENWITH TEST FAILED (harness: no disk image)"; exit 1; }
$PY - "$IMG" << 'PY'
import sys
f = open(sys.argv[1], "r+b")
f.seek((1 + 2 * 1) * 512 + 1 + 1); f.write(b"\r")            # eQ.md: e<CR>.md
f.seek((1 + 2 * 7) * 512 + 41); f.write(b"\0\0\0\0\xC1")       # d.csv: a checksum mark with a wrong checksum
f.seek((1 + 2 * 8) * 512 + 1 + 1); f.write(b"\xff")           # gQ.md: g<FF>.md, not UTF-8
PY
qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -fw_cfg name=opt/afrisovera/names-serial,string=1 \
    -serial tcp:127.0.0.1:6126,server,nowait \
    -qmp tcp:127.0.0.1:6127,server,nowait -kernel "$BIN" &
QPID=$!
. "$(dirname "$0")/lib/afrish-boot.sh"
afrish_wait_boot
$PY scripts/lib/cell-keys.py 6126 6127 "$(winpath "$W/shots")" "${STEPS[@]}" > "$W/serial.log" 2>&1
kill "$QPID" 2> /dev/null
wait "$QPID" 2> /dev/null
tr -d '\r' < "$W/serial.log" | grep -aE '^\[vfs\]|^\[desk\] (files|circle|cell|later|verify)|^desk: |afrisovera> (nia|desk files|desk select)|panic|PANIC|TRAP' |
    sed 's/^/  | /' | head -120
[ -n "${DESK_SHOT_DIR:-}" ] && cp "$W"/shots/*.png "$DESK_SHOT_DIR/" 2> /dev/null

echo "  --- grading ---"
if grade "$W/serial.log"; then
    echo "  screenshots: $W/shots"
    echo "DESK OPENWITH TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "DESK OPENWITH TEST FAILED"
exit 1
