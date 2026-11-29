#!/usr/bin/env bash
# pc-private-console (security-model.md section 12, the private console; SECURITY_PRIVATE_CONSOLE_PLAN.md with the
# architect's verdict of 22 Nov 2026): a private run's own text reaches the screen, and never `report` or a wire to
# another machine. A Nia app opened with a file (A8, `openwith b.csv ow1.wasm`) is private for its whole run; its
# four prints (5 3 3 3) and three file-call lines (which name the picked file, 7 lines in all) are private, while
# the kernel's "[nia] ow1.wasm was opened with a file; its run is private", DENIED and TRAP stay ordinary prints.
#
# The PC test-apps kernel through the pc-arch shim, with an e1000e (report), a USB serial cable (QEMU's usb-serial
# on a file) and the VFS disk holding scripts/lib/openwith-wasm.py's apps. Two boots:
#   1  no test rig: `openwith b.csv ow1.wasm`, `nia ow1.wasm`, `report 10.0.2.2:<port>` to the real
#      tools/report-receiver.py. COM1 has the kernel's private line and NONE of the app's lines; the USB serial
#      cable has the kernel's line and none of the app's lines; the report has none of the app's lines, and says
#      "7 console lines from ow1.wasm left out: its run is private".
#   2  the test rig (fw_cfg opt/afrisovera/test-grants): the same run; COM1 now has the prints 5 3 3 3 and the
#      file calls (the rig's serial may carry private text; the USB serial cable still has none).
# The control (scripts: the private writer made an ordinary print) must fail boot 1.
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

echo "== PC private console (a private run's text: screen only, never report or a cable) =="
command -v qemu-system-x86_64 > /dev/null || for d in "/c/Program Files/qemu" /usr/local/bin /usr/bin; do
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC PRIVATE CONSOLE TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }

echo "  --- build (test-apps PC kernel) ---"
export CARGO_TARGET_DIR="$PWD/target/test-apps"
cargo build -p mansa-kernel --bin mansa-pc --features pc,test-apps --target x86_64-unknown-uefi 2>&1 | tail -2
export PC_EFI="$CARGO_TARGET_DIR/x86_64-unknown-uefi/debug/mansa-pc.efi"
[ -r "$PC_EFI" ] || { echo "PC PRIVATE CONSOLE TEST FAILED (harness: $PC_EFI was not built)"; exit 1; }
export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

W="$(mktemp -d "$T/pc-private-console.XXXXXX")"
python3 scripts/lib/openwith-wasm.py "$W/m" > /dev/null || { echo "PC PRIVATE CONSOLE TEST FAILED (generator)"; exit 1; }
printf 'BAD!NOTWASM!' > "$W/bad.wasm"
python3 scripts/lib/mkvfs-big.py image "$W/disk.img" --sectors 32768 ow1.wasm="$W/m/ow1.wasm" ow2.wasm="$W/bad.wasm" > /dev/null ||
    { echo "PC PRIVATE CONSOLE TEST FAILED (disk image)"; exit 1; }
fail=0
_f() { echo "  FAIL: $*"; fail=1; }

# boot <name> <rig: yes|no> <commands...>
boot() {
    local name="$1" rig="$2"
    shift 2
    local extra=()
    [ "$rig" = yes ] && extra=(-fw_cfg name=opt/afrisovera/test-grants,string=1)
    cp "$W/disk.img" "$W/$name.img"
    : > "$W/$name.usbser"
    qemu-system-aarch64 -M virt -m 256M -display none \
        -netdev user,id=n0 -device e1000e,netdev=n0 \
        -drive "if=none,id=d0,format=raw,file=$W/$name.img" -device virtio-blk-device,drive=d0 \
        -device qemu-xhci,id=xhci -chardev "file,id=us,path=$W/$name.usbser" -device usb-serial,chardev=us,bus=xhci.0 \
        "${extra[@]}" \
        -serial "tcp:127.0.0.1:5262,server,nowait" -qmp "tcp:127.0.0.1:5263,server,nowait" 2> "$W/$name.qemu" &
    local q=$!
    AFRISH_BOOT_GRACE="${AFRISH_BOOT_GRACE:-10}" python3 scripts/shell-demo.py 5262 5263 "$W/$name.png" "$@" > "$W/$name.log" 2>&1
    kill "$q" 2> /dev/null
    wait "$q" 2> /dev/null
    tr -d '\r' < "$W/$name.log" | grep -aE '\[wasm app\]|^\[nia\] (ow1|ow2\.wasm|TRAP|DENIED|parse error)|^\[report\]|^report:|PANIC|EXCEPTION' | sed "s/^/  $name| /"
}
prints() { grep -aoE '\[wasm app\] print\(-?[0-9]+\)' | grep -oE '[-]?[0-9]+' | tr '\n' ' ' | sed 's/ $//'; }
PRIV='[nia] ow1.wasm was opened with a file; its run is private'

# --- 1: no rig, with the report receiver
mkdir -p "$W/reports"
python3 tools/report-receiver.py --bind 127.0.0.1 --port 0 --once --timeout 120 --out "$W/reports" > "$W/receiver.log" 2>&1 &
RPID=$!
PORT=""
for _ in $(seq 1 40); do
    PORT="$(sed -n 's/.*listening on port \([0-9][0-9]*\)$/\1/p' "$W/receiver.log" 2> /dev/null | head -1)"
    [ -n "$PORT" ] && break
    sleep 0.25
done
[ -n "$PORT" ] || { kill "$RPID" 2> /dev/null; echo "PC PRIVATE CONSOLE TEST FAILED (harness: the receiver never listened)"; exit 1; }
boot plain no "openwith b.csv ow1.wasm" "nia ow1.wasm" "report 10.0.2.2:$PORT"
for _ in $(seq 1 20); do kill -0 "$RPID" 2> /dev/null || break; sleep 0.5; done
kill "$RPID" 2> /dev/null
wait "$RPID" 2> /dev/null
L="$(tr -d '\r' < "$W/plain.log")"
U="$(tr -d '\r' < "$W/plain.usbser")"
R="$(cat "$W"/reports/* 2> /dev/null)"
grep -aqF "$PRIV" <<< "$L" || _f "plain: the run was not marked private on COM1 (the kernel's own line is missing)"
[ -z "$(prints <<< "$L")" ] || _f "plain: COM1 carried the private run's prints [$(prints <<< "$L")] with no test rig"
grep -aqF "[wasm app]" <<< "$L" && _f "plain: COM1 carried a private run's line with no test rig"
grep -aqF "$PRIV" <<< "$U" || _f "plain: the USB serial cable did not carry the kernel's own line (is the cable working?)"
[ -z "$(prints <<< "$U")" ] || _f "plain: the USB serial cable carried the private run's prints [$(prints <<< "$U")]"
grep -aqF "[wasm app]" <<< "$U" && _f "plain: the USB serial cable carried a private run's line"
[ -n "$R" ] || _f "plain: no report reached the receiver"
[ -z "$(prints <<< "$R")" ] || _f "plain: the report carried the private run's prints [$(prints <<< "$R")]"
grep -aqF "[wasm app]" <<< "$R" && _f "plain: the report carried a private run's line"
grep -aqxF "7 console lines from ow1.wasm left out: its run is private" <<< "$R" ||
    _f "plain: the report has no count line for ow1.wasm (got: $(grep -a 'left out: its run' <<< "$R" | head -2))"
grep -aqF "$PRIV" <<< "$R" || _f "plain: the report lost the kernel's own line about the run"
grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$L" && _f "plain: the kernel faulted"
grep -a 'left out: its run' <<< "$R" | sed 's/^/  report| /'

# --- 2: the test rig: COM1 may carry private text
boot rig yes "openwith b.csv ow1.wasm" "nia ow1.wasm"
L="$(tr -d '\r' < "$W/rig.log")"
grep -aqF "$PRIV" <<< "$L" || _f "rig: the run was not marked private"
[ "$(prints <<< "$L")" = "5 3 3 3" ] || _f "rig: COM1 under the test rig printed [$(prints <<< "$L")], not [5 3 3 3]"
grep -aqF "file_write('b.csv'" <<< "$L" || _f "rig: COM1 under the test rig missed the file-call line"
[ -z "$(prints <<< "$(tr -d '\r' < "$W/rig.usbser")")" ] || _f "rig: the USB serial cable carried the private prints"
grep -aqF "[wasm app]" <<< "$(tr -d '\r' < "$W/rig.usbser")" && _f "rig: the USB serial cable carried a private run's line"
grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$L" && _f "rig: the kernel faulted"

# --- 3: parse error after openwith must clear OPENED_RUN and APP_PRIVATE
boot parseerr no "openwith b.csv ow2.wasm" "nia ow2.wasm" "nia ow1.wasm"
L="$(tr -d '\r' < "$W/parseerr.log")"
grep -aqF "[nia] ow2.wasm was opened with a file; its run is private" <<< "$L" ||
    _f "parseerr: ow2.wasm was not marked private before parse error"
grep -aqF "[nia] parse error:" <<< "$L" || _f "parseerr: missing parse error line for ow2.wasm"
grep -aqF "[wasm app] print(" <<< "$L" ||
    _f "parseerr: subsequent non-private run missed COM1 output (APP_PRIVATE leaked past parse error)"
grep -aqF "[nia] DENIED:" <<< "$L" ||
    _f "parseerr: subsequent run was not denied file access (OPENED_RUN leaked past parse error)"
grep -aqE 'KERNEL PANIC|^\[pc\] (EXCEPTION|PANIC)' <<< "$L" && _f "parseerr: the kernel faulted"

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC PRIVATE CONSOLE TEST PASSED"
    exit 0
fi
echo "  (logs kept in $W)"
echo "PC PRIVATE CONSOLE TEST FAILED"
exit 1
