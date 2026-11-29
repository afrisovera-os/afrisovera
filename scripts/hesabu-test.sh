#!/usr/bin/env bash
# hesabu (claude/nia-hesabu, H3 since claude/nia-hesabu-h3): Hesabu, the spreadsheet (native apps engineer, nia-apps
# office step O4), bundled, runs in the desk's cell window by the engineer's own keys. The disk holds big.csv, exactly
# 16,384 bytes (160 rows of 100 x's and one row of 62 y's), the most a VFS file holds. In one run:
# - it opens signed; 12, Tab, 30, Tab, =A1+B1, Enter are typed; Ctrl+S, s.csv, Enter saves;
# - Ctrl+O big.csv opens it in pieces (A6's file_size and file_read_at; the screenshot waits for the first pass's end
#   and 10 s more for the second); End, z, Enter takes the sheet past 16 KiB; Ctrl+S is refused with nothing written;
#   F10 then exports past 16 KiB, which A6's limit refuses (the step waits for that kernel line), nothing written;
# - Ctrl+Q, then n (do not save), returns;
# - a second run (H1b): 3, 1, 2 typed down column A, back to A1, Shift+Down twice, Ctrl+Up sorts; saved as o.csv;
# - a third run (H1b): A1 = 1, A2 = 2, B1 = =A1*10, Ctrl+C on B1, Down, Ctrl+V; saved as p.csv;
# - then s.csv, o.csv and p.csv are read, `ls -l` is taken, and those three and big.csv are removed, so the runs
#   below have file slots (24 in all) for f.csv, f.csv.fmt and f.html;
# - a fourth run (H2): 2.5, Enter, Up, F4 three times (2 places); saved as f.csv; Ctrl+Q;
# - a fifth run (H2): Ctrl+O f.csv (the format must come back from f.csv.fmt), then F10 exports f.html.
# Graded:
# - the open line (signed), the grant of exactly draw and file, a clean return, no TRAP, DENIED or panic;
# - s.csv holds "12,30,=A1+B1" as saved;
# - big.csv: file_size 16384, then file_read_at pieces adding up to 16,384 bytes once or twice (H3 reads twice, to
#   refuse a file that changes while it opens);
# - no save of big.csv or big.html reached the disk, `ls -l` still shows big.csv at 16384 and no big.html;
# - the screenshots after the refused save and the refused export differ from the one after big.csv opened;
# - o.csv holds 1, 2, 3 (sorted) and p.csv holds "1,=A1*10" and "2,=A2*10" (the reference moved on paste);
# - f.csv still holds 2.5 (a format changes what is shown, not the file), f.csv.fmt sits beside it, and f.html's
#   table, exported only after a reopen, shows 2.50 under the title f.csv: the format survived the reopen;
# - all five runs return cleanly.
# A file of 16,385 bytes cannot be on the VFS, so its refusal is in nia-apps' tests.json (H3), not here.
# Both kernels (on the PC through the pc-arch shim). Needs python3.
set -uo pipefail

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1
T="${TMPDIR:-/tmp}/hesabu"
rm -rf "$T"; mkdir -p "$T/shots"
IMG="$T/disk.img"
python3 - "$T" <<'PY' || { echo "HESABU TEST FAILED (files)"; exit 1; }
import sys
t = sys.argv[1]
rows = ('x' * 100 + '\r\n') * 160
open(t + '/big.csv', 'wb').write((rows + 'y' * 62 + '\r\n').encode())
PY
[ "$(wc -c < "$T/big.csv" | tr -d ' ')" = 16384 ] \
    || { echo "HESABU TEST FAILED (file sizes)"; exit 1; }
python3 scripts/lib/mkvfs-big.py image "$IMG" --sectors 32768 big.csv="$T/big.csv" > /dev/null \
    || { echo "HESABU TEST FAILED (disk image)"; exit 1; }
FAILS=0
fail() { echo "  FAIL: $1"; FAILS=$((FAILS + 1)); }

hex() { printf '%s' "$1" | od -An -tx1 | tr -d ' \n'; }
qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -serial tcp:127.0.0.1:5186,server,nowait \
    -qmp tcp:127.0.0.1:5187,server,nowait -kernel "$BIN" &
Q=$!
python3 scripts/lib/cell-keys.py 5186 5187 "$T/shots" \
    "gui" "desk mode pointer" "&nia hesabu.wasm" "@opened by hesabu.wasm" "~2" \
    ":$(hex 12)" ":09" ":$(hex 30)" ":09" ":$(hex =A1+B1)" ":0d" "~1" "!edit" \
    ":13" "~0.5" ":$(hex s.csv)" ":0d" "~1.5" "!saved" \
    ":0f" "~0.5" ":$(hex big.csv)" ":0d" "+file_read_at('big.csv', 16384) -> 0 bytes" "~10" "!big" \
    ":1b5b46" "~0.5" ":7a" ":0d" "~1.5" ":13" "~3" "!oversave" ":1b5b32317e" "+refused: past 16384 bytes" "~2" "!overexport" \
    ":11" "~0.5" ":6e" "=" \
    "&nia hesabu.wasm" "@opened by hesabu.wasm" "~2" \
    ":33" ":0d" ":31" ":0d" ":32" ":0d" "~0.5" ":1b5b41" ":1b5b41" ":1b5b41" \
    ":1b5b313b3242" ":1b5b313b3242" "~0.3" ":1b5b313b3541" "~1" "!sorted" \
    ":13" "~0.5" ":$(hex o.csv)" ":0d" "~1.5" ":11" "=" \
    "&nia hesabu.wasm" "@opened by hesabu.wasm" "~2" \
    ":31" ":0d" ":32" ":0d" "~0.3" ":1b5b41" ":1b5b41" ":1b5b43" ":$(hex =A1*10)" ":0d" "~0.3" \
    ":1b5b41" ":03" "~0.3" ":1b5b42" ":16" "~1" "!pasted" \
    ":13" "~0.5" ":$(hex p.csv)" ":0d" "~1.5" ":11" "=" \
    "cat s.csv" "cat o.csv" "cat p.csv" "ls -l" \
    "rm s.csv" "rm o.csv" "rm p.csv" "rm big.csv" \
    "&nia hesabu.wasm" "@opened by hesabu.wasm" "~2" \
    ":$(hex 2.5)" ":0d" "~0.3" ":1b5b41" ":1b4f53" ":1b4f53" ":1b4f53" "~1" "!formatted" \
    ":13" "~0.5" ":$(hex f.csv)" ":0d" "~1.5" ":11" "=" \
    "&nia hesabu.wasm" "@opened by hesabu.wasm" "~2" \
    ":0f" "~0.5" ":$(hex f.csv)" ":0d" "~2" "!reopened" ":1b5b32317e" "~1.5" "!exported" ":11" "=" \
    "cat f.csv" "cat f.html" "ls" > "$T/out.txt" 2>&1
pkill -f "tcp:127.0.0.1:5186," 2> /dev/null; kill "$Q" 2> /dev/null; wait "$Q" 2> /dev/null
tr -d '\r' < "$T/out.txt" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//' > "$T/clean.txt"
grep -aE "^afrisovera> |^\[nia\]|^\[desk\] cell|\[wasm app\] file|csv|TRAP|DENIED" "$T/clean.txt" | sed 's/^/  /' | head -60
grep -aq "KERNEL PANIC\|panicked" "$T/clean.txt" && fail "kernel panic"
grep -aq "DENIED\|TRAP" "$T/clean.txt" && fail "$(grep -a 'DENIED\|TRAP' "$T/clean.txt" | head -1)"
seg() { awk -v c="afrisovera> $1" 'index($0, c) == 1 && length($0) == length(c) {on=1; next} on && index($0, "afrisovera>") {exit} on' "$T/clean.txt"; }
S="$(seg "nia hesabu.wasm")"
grep -aqE '^\[desk\] cell: opened by hesabu\.wasm \(signed\), [0-9]+x[0-9]+ grid$' <<< "$S" || fail "Hesabu's window did not open signed"
grep -aqxF "[nia] permissions granted: draw, file" <<< "$S" || fail "Hesabu is not granted exactly draw and file"
grep -aqxF "[nia] 'run' returned cleanly" <<< "$S" || fail "Hesabu did not return cleanly on Ctrl+Q, n"
grep -aqE "\[wasm app\] file_(write|commit)\('s\.csv', [0-9]+ bytes\) -> ok" <<< "$S" || fail "s.csv was not saved"
grep -aqF "[wasm app] file_size('big.csv') -> 16384" <<< "$S" || fail "big.csv's size was not asked (file_size 16384)"
R="$(grep -aoE "\[wasm app\] file_read_at\('big\.csv', [0-9]+\) -> [0-9]+ bytes" <<< "$S" | sed -E 's/.* -> ([0-9]+) bytes/\1/' | awk '{t += $1} END {print t + 0}')"
{ [ "$R" = 16384 ] || [ "$R" = 32768 ]; } || fail "big.csv was not read whole in pieces (file_read_at gave $R bytes, not 16384 once or twice: H3 reads twice to catch a file that changes while it opens)"
grep -aqE "\('big\.(csv|html)', [0-9]+ bytes\) -> ok" <<< "$S" && fail "a save or export past 16 KiB reached the disk"
seg "cat s.csv" | grep -aqxF "12,30,=A1+B1" || fail "s.csv does not hold 12,30,=A1+B1"
O="$(seg "cat o.csv" | grep -av '^[[:space:]]*$' | tr '\n' ' ')"
[ "$O" = "1 2 3 " ] || fail "Ctrl+Up did not sort 3, 1, 2 into 1, 2, 3 (o.csv: $O)"
P="$(seg "cat p.csv" | grep -av '^[[:space:]]*$' | tr '\n' ' ')"
[ "$P" = "1,=A1*10 2,=A2*10 " ] || fail "the pasted formula's reference did not move to A2 (p.csv: $P)"
[ "$(grep -acxF "[nia] 'run' returned cleanly" "$T/clean.txt")" -ge 5 ] || fail "not all five Hesabu runs returned cleanly"
seg "cat f.csv" | grep -aqxF "2.5" || fail "the format changed the file (f.csv must still hold 2.5)"
seg "cat f.html" | grep -aqF '<td class="n">2.50</td>' || fail "the export after the reopen does not show 2.50 (the format did not survive the reopen)"
seg "cat f.html" | grep -aqF "<title>f.csv</title>" || fail "the export is not f.csv's table"
F="$(seg "ls")"
grep -aqE "^32[[:space:]]+f\.csv\.fmt$" <<< "$F" || fail "no 32-byte f.csv.fmt beside the sheet (the column format was not kept)"
grep -aqE "[[:space:]]f\.html$" <<< "$F" || fail "F10 wrote no f.html"
[ -s "$T/shots/formatted.png" ] && [ -s "$T/shots/reopened.png" ] && [ -s "$T/shots/exported.png" ] || fail "no screenshot of the format, the reopen or the export"
L="$(seg "ls -l")"
grep -aqE "(^|[^0-9])16384[^0-9].*big\.csv|big\.csv.*[^0-9]16384([^0-9]|$)" <<< "$L" || fail "big.csv is not 16384 bytes after the refused save"
grep -aqF "big.html" <<< "$L" && fail "the refused export left a big.html"
for p in edit saved big oversave overexport; do [ -s "$T/shots/$p.png" ] || fail "no screenshot $p.png"; done
for pair in "saved big" "big oversave" "big overexport"; do
    set -- $pair
    d="$(python3 scripts/lib/png-same.py "$T/shots/$1.png" "$T/shots/$2.png")"
    echo "  $1 against $2: $d"
    case "$d" in differ:*) ;; *) fail "no refusal line on the screen between $1 and $2 ($d)";; esac
done
[ "$FAILS" -eq 0 ] || { echo "HESABU TEST FAILED ($FAILS check(s))"; exit 1; }
echo "HESABU TEST PASSED"
