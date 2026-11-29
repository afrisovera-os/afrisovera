#!/usr/bin/env bash
# pc-text3: AFR-0001 7.6 call 69 cell_put_text, PC kernel (DIRA_CELLTEXT_PLAN.md).
#
# Boot 1 has the test rig's fw_cfg flag, the desk shown. `texttest3` spawns the ring-3 program `text3` with a CELL
# handle titled "texttest3 (test)". Graded: cell_open 0, then every call's answer in order (rows of Yoruba, Hausa,
# Ge'ez, Devanagari, CJK and ZWJ emoji; a 41-byte cluster as the box; the malformed buffers E_INVAL and E_FAULT; a wide
# cell cut by cell_put; a row's pool filled to 1,024 bytes exactly, then the box; a wide pair stopped at the row's end;
# roles across a cluster); the desk's one box line; Ctrl+\ ends it (exit 7); 2 clusters boxed; frames back; desk
# verify 0 rows differ; a screenshot of the window. Boot 2 has no flag: `texttest3` is refused.
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"
echo "== pc-text3: cell_put_text (call 69), PC kernel =="
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC TEXT3 TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-text3.XXXXXX")"

boot() { # boot <log> <extra qemu args...> -- <steps...>
    local log="$1"; shift
    local q=()
    while [ "$1" != "--" ]; do q+=("$1"); shift; done
    shift
    qemu-system-aarch64 -M virt -m 256M -display none "${q[@]}" \
        -serial "tcp:127.0.0.1:6072,server,nowait" -qmp "tcp:127.0.0.1:6073,server,nowait" &
    local qpid=$!
    timeout "$LIMIT" $PY -u scripts/lib/cell-keys.py 6072 6073 "$W" "$@" > "$log" 2>&1
    kill "$qpid" 2> /dev/null
    wait "$qpid" 2> /dev/null
}
LIMIT=200 boot "$W/rig.log" -fw_cfg name=opt/afrisovera/test-grants,string=1 -- \
    "gui" "desk mode pointer" \
    "&texttest3" "@opened by texttest3 (test)" "~3" "!text" ":1c" "=" \
    "desk verify" "mem"
LIMIT=70 boot "$W/plain.log" -- "texttest3" "mem"

fail=0
_f() { echo "  FAIL: $1"; fail=1; }
clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }
S="$(clean "$W/rig.log")"
grep -aE '^\[P0\]|^\[text3\]|^\[desk\] (cell|verify)' <<< "$S" | sed 's/^/  | /' | head -60
grep -aqE 'KERNEL PANIC|panicked' <<< "$S" && _f "the kernel panicked"
# text3's numbers only: from the line its window opens on (the rig boot's `gui` runs other ring-3 programs first)
SQ="$(sed -n '/^\[desk\] cell: opened by texttest3 (test)/,$p' <<< "$S" | grep -aoE '^\[P0\] 0x[0-9a-f]+$' | cut -d' ' -f2 | tr '\n' ' ' | sed 's/ $//')"
WANT='^0x0 0x[1-9a-f][0-9a-f]* 0x8 0x9 0x7 0x7 0x8 0x4 0x2 0xfffffffffffffffb 0xfffffffffffffffb 0xfffffffffffffffb 0xfffffffffffffffb 0xfffffffffffffffc 0xfffffffffffffffb 0x2 0x1 0x38 0x4 0x2 0x2 0x3 0x2 0x0 0xfffffffffffffffb 0x30000000$'
grep -qE "$WANT" <<< "$SQ" || _f "text3 printed [$SQ]"
grep -aqF "[desk] cell: opened by texttest3 (test) (signed)" <<< "$S" || _f "the window was not opened with the kernel's title"
grep -aqF "[desk] cell: 1 cluster(s) shown as the box (longer than 32 bytes, or the row's 1024 bytes full)" <<< "$S" \
    || _f "the desk did not say, once, that a cluster was shown as the box"
[ "$(grep -acF 'shown as the box' <<< "$S")" -eq 1 ] || _f "the box line was said more than once for one window"
grep -aqE '^\[P0\] exit 7$' <<< "$S" || _f "the close request did not end the program (exit 7)"
grep -aqE '^\[text3\] 1 ended; boxed 2; frames in use ([0-9]+) before and \1 after \(ok\)' <<< "$S" \
    || _f "not 2 clusters boxed, or frames not all back"
grep -aqE '^\[desk\] verify: 0 of [0-9]+ rows differ' <<< "$S" || _f "desk verify found rows that differ"
grep -aq "heap:" <<< "$S" || _f "the shell stopped answering (boot 1)"
P="$(clean "$W/plain.log")"
grep -aqF "[text3] refused: only the test rig" <<< "$P" || _f "boot 2: texttest3 ran without the test rig's flag"
grep -aq "heap:" <<< "$P" || _f "the shell stopped answering (boot 2)"
[ -s "$W/text.png" ] || _f "no screenshot of the window"

if [ "$fail" -eq 0 ]; then
    echo "  screenshot: $W/text.png"
    echo "PC TEXT3 TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC TEXT3 TEST FAILED"
exit 1
