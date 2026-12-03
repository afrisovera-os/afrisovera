#!/usr/bin/env bash
# pc-studio-nia: Wave 18-C Nia fast bytecode (`nia_bc`), C++/Zig bitops, and AfriSovera Studio IDE verification:
#   - `wasmbench` speed-up & exact checksums (`b1`, `b2`) under pre-decoded `nia_bc`
#   - `studio open`, Templates 1..3 (Hello Studio, Bitops clz/ctz/popcnt, Loop sum 1..1000), toolbar tap Build/Run
#   - 500 ms infinite-loop timeout budget containment (no UI freeze) + 0-leak frame reclaim on `studio close`
#   - Boot 2 persistent execution of Studio-built `hello_studio.wasm` via `nia hello_studio.wasm`
#
#   scripts/pc-studio-nia-test.sh              # grader selftest + 2-boot live QEMU verification
#   scripts/pc-studio-nia-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <boot1_log> <boot2_log>
    local fail=0 S1 S2 f_base f_post
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing boot 1 log"; return 1; }
    [ -r "$2" ] || { echo "  FAIL: missing boot 2 log"; return 1; }
    S1="$(clean "$1")"
    S2="$(clean "$2")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1"$'\n'"$S2" && _f "the kernel panicked"
    grep -aqE '^\[bench\] done$' <<< "$S1" || _f "wasmbench did not finish"
    [ "$(grep -acE '^\[wasm app\] print\(200017500\)' <<< "$S1")" -eq 6 ] || _f "wasmbench b1 checksum count != 6"
    [ "$(grep -acE '^\[wasm app\] print\(12502500\)' <<< "$S1")" -eq 6 ] || _f "wasmbench b2 checksum count != 6"
    [ "$(grep -acE '^\[bench\] b[12] ' <<< "$S1")" -eq 2 ] || _f "wasmbench b1/b2 summary lines missing"
    while read -r old new; do
        [ "$new" -le "$old" ] || _f "nia_bc slower than old interpreter ($old -> $new us)"
    done < <(grep -aE '^\[bench\] b[12] ' <<< "$S1" | sed -nE 's/.*old ([0-9]+) us, new ([0-9]+) us.*/\1 \2/p')

    grep -aqE '^\[studio\] opened ' <<< "$S1" || _f "studio open did not log"
    grep -aqE '^\[studio\] built hello_studio\.wasm \([1-9][0-9]* bytes, valid\)$' <<< "$S1" || _f "template 1 build failed"
    grep -aqE '^\[wasm app\] Hello from AfriSovera Studio!$' <<< "$S1" || _f "template 1 output missing"
    grep -aqE '^\[wasm app\] print\(2026\)' <<< "$S1" || _f "template 1 print(2026) missing"
    grep -aqE '^\[studio\] saved hello_studio\.wat \([1-9][0-9]* B\) and hello_studio\.wasm \([1-9][0-9]* B\)$' <<< "$S1" || _f "studio save hello_studio failed"

    grep -aqE '^\[studio\] built bitops_zig\.wasm \([1-9][0-9]* bytes, valid\)$' <<< "$S1" || _f "template 2 build failed"
    grep -aqE '^\[wasm app\] print\(42\)' <<< "$S1" || _f "template 2 bitops print(42) missing"

    grep -aqE '^\[studio\] built loop_fast\.wasm \([1-9][0-9]* bytes, valid\)$' <<< "$S1" || _f "template 3 build failed"
    grep -aqE '^\[wasm app\] print\(500500\)' <<< "$S1" || _f "template 3 loop sum print(500500) missing"

    [ "$(grep -acE '^\[studio\] run trap: studio run time budget exceeded$' <<< "$S1")" -ge 2 ] || _f "studio run did not enforce 500ms budget trap across loop/sleep"
    grep -aqE '^\[studio\] closed \(freed_pages=6\)$' <<< "$S1" || _f "studio close did not free 6 pages"

    [ "$(grep -acE '^\[desk\] verify: 0 of [0-9]+ rows differ' <<< "$S1")" -ge 4 ] || _f "expected >= 4 clean desk verify checks"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S1" && _f "desk verify reported stale rows"

    f_base="$(grep -aE '^TAG_F_BASE used=[0-9]+' <<< "$S1" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    f_post="$(grep -aE '^TAG_F_POST used=[0-9]+' <<< "$S1" | head -1 | sed -nE 's/.*used=([0-9]+).*/\1/p')"
    if [ -z "$f_base" ] || [ -z "$f_post" ]; then
        _f "missing frame pool baseline/post readings"
    elif [ "$f_base" != "$f_post" ]; then
        _f "frame leak detected across studio open/build/run/close ($f_base -> $f_post)"
    fi

    grep -aqE '^\[wasm app\] Hello from AfriSovera Studio!$' <<< "$S2" || _f "boot 2 saved hello_studio.wasm hello missing"
    grep -aqE '^\[wasm app\] print\(2026\)' <<< "$S2" || _f "boot 2 saved hello_studio.wasm print(2026) missing"
    grep -aqE "^\[nia\] 'run' returned cleanly$" <<< "$S2" || _f "boot 2 saved app did not return cleanly"
    return "$fail"
}

GOOD1='[bench] Nia speed: old = scan interpreter, new = fast
[bench] b1 loop+if+block: old 300000 us, new 90000 us, 3.3x
[wasm app] print(200017500)
[wasm app] print(200017500)
[wasm app] print(200017500)
[wasm app] print(200017500)
[wasm app] print(200017500)
[wasm app] print(200017500)
[bench] b2 calls: old 180000 us, new 50000 us, 3.6x
[wasm app] print(12502500)
[wasm app] print(12502500)
[wasm app] print(12502500)
[wasm app] print(12502500)
[wasm app] print(12502500)
[wasm app] print(12502500)
[bench] done
TAG_F_BASE used=1300
[studio] opened (420 B source)
[desk] verify: 0 of 800 rows differ after a full redraw (1 partial frame(s) drawn before it)
[studio] built hello_studio.wasm (180 bytes, valid)
[wasm app] Hello from AfriSovera Studio!
[wasm app] print(2026) = 0x7ea
[studio] run ok (210 us)
[desk] verify: 0 of 800 rows differ after a full redraw (2 partial frame(s) drawn before it)
[studio] saved hello_studio.wat (420 B) and hello_studio.wasm (180 B)
[studio] template 2 (bitops_zig)
[studio] built bitops_zig.wasm (110 bytes, valid)
[wasm app] print(42) = 0x2a
[studio] run ok (40 us)
[studio] template 3 (loop_fast)
[studio] built loop_fast.wasm (120 bytes, valid)
[wasm app] print(500500) = 0x7a314
[studio] run ok (480 us)
[desk] verify: 0 of 800 rows differ after a full redraw (3 partial frame(s) drawn before it)
[studio] run trap: studio run time budget exceeded
[studio] run trap: studio run time budget exceeded
[desk] verify: 0 of 800 rows differ after a full redraw (4 partial frame(s) drawn before it)
[studio] closed (freed_pages=6)
TAG_F_POST used=1300'

GOOD2="[wasm app] Hello from AfriSovera Studio!
[wasm app] print(2026) = 0x7ea
[nia] 'run' returned cleanly"

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-studio-nia-st.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/s1.log"
        printf '%s\n' "$4" > "$D/s2.log"
        if grade "$D/s1.log" "$D/s2.log" > "$D/out.log" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/out.log"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD1" "$GOOD2"
    arm panic red "$GOOD1"$'\n''KERNEL PANIC: boom' "$GOOD2"
    arm bench-missing red "$(grep -v '^\[bench\] b1 ' <<< "$GOOD1")" "$GOOD2"
    arm bench-slower red "$(sed 's/new 90000 us/new 400000 us/' <<< "$GOOD1")" "$GOOD2"
    arm bitops-missing red "$(grep -v 'print(42)' <<< "$GOOD1")" "$GOOD2"
    arm loop-missing red "$(grep -v 'print(500500)' <<< "$GOOD1")" "$GOOD2"
    arm budget-missing red "$(grep -v 'budget exceeded' <<< "$GOOD1")" "$GOOD2"
    arm leak-detected red "$(sed 's/TAG_F_POST used=1300/TAG_F_POST used=1306/' <<< "$GOOD1")" "$GOOD2"
    arm boot2-missing red "$GOOD1" "[nia] 'run' returned cleanly"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-studio-nia: Wave 18-C Nia fast bytecode + bitops + AfriSovera Studio IDE =="
selftest || { echo "PC STUDIO NIA TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC STUDIO NIA SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC STUDIO NIA TEST FAILED ($PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-studio-nia.XXXXXX")"
IMG="$W/disk.img"
printf 'studio-seed\n' > "$W/seed.txt"
$PY scripts/lib/mkvfs-big.py image "$IMG" --sectors 4096 seed.txt="$W/seed.txt" || {
    rm -rf "$W"; echo "PC STUDIO NIA TEST FAILED (mkvfs-big)"; exit 1
}
PORT="${STD_PORT:-6450}"

boot_qemu() {
    PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1280,yres=800 \
        -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
        -device qemu-xhci -device usb-mouse \
        -fw_cfg name=opt/afrisovera/names-serial,string=1 \
        -serial "tcp:127.0.0.1:$PORT,server,nowait" &
    QPID=$!
}

boot_qemu
$PY -u - "$PORT" > "$W/boot1.log" 2>&1 << 'PYEOF'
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

def read_until(needle, timeout=90):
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

def cmd(c, timeout=90):
    s.sendall((c + "\n").encode())
    res = read_until(PROMPT, timeout=timeout)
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
cmd("wasmbench", timeout=180)
cmd("gui")
cmd("screen ui 1.5")
frames_used("TAG_F_BASE")
cmd("studio open")
cmd("desk verify")

# Tap [Build] and [Run] toolbar buttons directly inside studio_box() at 1.5x (W=853, H=533, sw=44)
W_LOG = 853
SW = 44
pw = max(260, min(540, W_LOG - SW - 20))
pad = max(6, min(20, (W_LOG - SW - pw) // 2))
sx = SW + pad
sy = 14
rx = sx + 94
rem = max(120, pw - 106)
bw = max(36, (rem - 8) // 3)
cmd(f"desk tap {rx + bw // 2} {sy + 34}")
cmd(f"desk tap {rx + bw + 4 + bw // 2} {sy + 34}")
cmd("desk verify")

cmd("studio save hello_studio")
cmd("studio tpl 2")
cmd("studio build")
cmd("studio run")
cmd("studio tpl 3")
cmd("studio build")
cmd("studio run")
cmd("desk verify")

cmd("studio clear")
cmd("studio line (module (perm print) (fn run (loop (br 0))))")
cmd("studio build")
cmd("studio run")
cmd("desk verify")

cmd("studio clear")
cmd("studio line (module (perm time) (fn run (drop (call $sleep_ms (i32.const 2000)))))")
cmd("studio build")
cmd("studio run")
cmd("desk verify")

cmd("studio close")
frames_used("TAG_F_POST")
cmd("sync")
cmd("poweroff")
s.close()
PYEOF
PYRC=$?
kill "$QPID" 2> /dev/null || true
wait "$QPID" 2> /dev/null || true

if [ "$PYRC" -ne 0 ]; then
    echo "  boot 1 harness error pyrc=$PYRC (logs in $W)"
    echo "PC STUDIO NIA TEST FAILED"
    exit 1
fi

PORT2=$((PORT + 1))
PORT="$PORT2" boot_qemu
$PY -u - "$PORT2" > "$W/boot2.log" 2>&1 << 'PYEOF'
import socket, sys, time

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

def read_until(needle, timeout=90):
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
cmd("nia hello_studio.wasm")
cmd("poweroff")
s.close()
PYEOF
PYRC2=$?
kill "$QPID" 2> /dev/null || true
wait "$QPID" 2> /dev/null || true

grep -aE '^\[bench\]|^\[studio\]|^\[wasm app\]|^\[desk\]|^TAG_F_|PANIC|panicked' "$W/boot1.log" | sed 's/^/  1| /'
grep -aE '^\[nia\]|^\[wasm app\]|PANIC|panicked' "$W/boot2.log" | sed 's/^/  2| /'
if [ "$PYRC2" -ne 0 ]; then
    echo "  boot 2 harness error pyrc=$PYRC2 (logs in $W)"
    echo "PC STUDIO NIA TEST FAILED"
    exit 1
fi

echo "  --- grading ---"
if grade "$W/boot1.log" "$W/boot2.log"; then
    rm -rf "$W"
    echo "PC STUDIO NIA TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC STUDIO NIA TEST FAILED"
exit 1
