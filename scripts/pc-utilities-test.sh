#!/usr/bin/env bash
# pc-utilities: Wave 17-D verification for AfriShot (PNG encoder), AfriRec (8x8 tile-RLE screen recorder),
# Kazi Task Notes (VFS reboot persistence), Picha (dira/img.rs image viewer/editor), and 1-click AfriSpot Hotspot.
#
#   scripts/pc-utilities-test.sh              # grader selftest + 2-boot QEMU live verification + PNG/VFS image audit
#   scripts/pc-utilities-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade() { # grade <boot1_log> <boot2_log>
    local fail=0 S1 S2 bf after_rec after_picha
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing boot 1 log"; return 1; }
    [ -r "$2" ] || { echo "  FAIL: missing boot 2 log"; return 1; }
    S1="$(clean "$1")"
    S2="$(clean "$2")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1"$'\n'"$S2" && _f "the kernel panicked"
    [ "$(grep -acE '^\[desk\] verify: 0 of 768 rows differ' <<< "$S1")" -ge 4 ] \
        || _f "desk verify did not pass cleanly 4 times"
    grep -aqE '^\[desk\] verify: [1-9][0-9]* of ' <<< "$S1" && _f "desk verify reported stale rows"

    grep -aqE '^\[shot\] saved shot1\.png \([0-9]+x[0-9]+, ([1-9][0-9]*) bytes\)$' <<< "$S1" \
        || _f "shot full did not save shot1.png"
    grep -aqE '^\[shot\] saved shotw\.png \([0-9]+x[0-9]+, ([1-9][0-9]*) bytes\)$' <<< "$S1" \
        || _f "shot win did not save shotw.png"

    grep -aqE '^\[record\] started \(' <<< "$S1" || _f "record start failed"
    grep -aqE '^\[record\] captured frame [1-9][0-9]*$' <<< "$S1" || _f "record frame did not capture frame >= 1"
    grep -aqE '^\[record\] stopped \(frames=[2-9]|^\[record\] stopped \(frames=[1-9][0-9]+' <<< "$S1" \
        || _f "record stop did not show >= 2 frames"
    grep -aqE '^\[record\] exported frame 0 to rec0\.png \([0-9]+x[0-9]+, [1-9][0-9]* bytes\)$' <<< "$S1" \
        || _f "record export 0 rec0.png failed"
    grep -aqE '^\[record\] cleared \(was_active=false, freed_pages=[1-9][0-9]*\)$' <<< "$S1" \
        || _f "record clear did not free allocated pages"

    grep -aqE '^\[kazi\] added #1 prio=true: Ship Wave 17$' <<< "$S1" || _f "kazi priority add failed"
    grep -aqE '^\[kazi\] added #2 prio=false: Test Picha$' <<< "$S1" || _f "kazi task #2 add failed"
    grep -aqE '^\[kazi\] toggled #2 done=true$' <<< "$S1" || _f "kazi toggle #2 failed"

    grep -aqE "^\[picha\] opened 'shot1\.png' \(" <<< "$S1" || _f "picha did not decode shot1.png"
    grep -aqE '^\[picha\] cropped to 80x60$' <<< "$S1" || _f "picha crop 80x60 failed"
    grep -aqE '^\[picha\] saved edited\.png \(80x60, [1-9][0-9]* bytes\)$' <<< "$S1" \
        || _f "picha save edited.png failed"
    grep -aqE '^\[picha\] closed \(freed_pages=[1-9][0-9]*\)$' <<< "$S1" \
        || _f "picha close did not free allocated pages"

    grep -aqE '^\[hotspot\] active=true$' <<< "$S1" || _f "hotspot on CLI failed"
    grep -aqE '^\[hotspot\] active=false$' <<< "$S1" || _f "hotspot off CLI failed"
    grep -aqE '^\[desk\] cloud: afrispot on$' <<< "$S1" || _f "1-click AfriSpot switch tap did not enable hotspot"
    grep -aqE '^\[desk\] cloud: afrispot off$' <<< "$S1" || _f "1-click AfriSpot switch tap did not disable hotspot"

    # Zero-leak frame pool check across AfriRec and Picha
    bf="$(grep -aE 'frames: PC frame pool .* [0-9]+ used,' <<< "$S1" | sed -n '1p' | sed -nE 's/.* ([0-9]+) used,.*/\1/p')"
    after_rec="$(grep -aE 'frames: PC frame pool .* [0-9]+ used,' <<< "$S1" | sed -n '2p' | sed -nE 's/.* ([0-9]+) used,.*/\1/p')"
    after_picha="$(grep -aE 'frames: PC frame pool .* [0-9]+ used,' <<< "$S1" | sed -n '3p' | sed -nE 's/.* ([0-9]+) used,.*/\1/p')"
    if [ -z "$bf" ] || [ -z "$after_rec" ] || [ -z "$after_picha" ]; then
        _f "missing frame pool count checks"
    elif [ "$after_rec" != "$bf" ] || [ "$after_picha" != "$bf" ]; then
        _f "frame leak detected (base=$bf after_rec=$after_rec after_picha=$after_picha)"
    fi

    grep -aqE '^HOST_PNG_VFS_CHECK_OK$' <<< "$S1" || _f "host VFS/PNG CRC/zlib check failed"

    # Boot 2 persistence & Picha roundtrip
    grep -aqE '^\[kazi\] #1 \[!\] Ship Wave 17$' <<< "$S2" || _f "kazi #1 did not persist across reboot"
    grep -aqE '^\[kazi\] #2 \[x\] Test Picha$' <<< "$S2" || _f "kazi #2 did not persist across reboot"
    grep -aqE "^\[picha\] opened 'edited\.png' \(80x60 -> 80x60," <<< "$S2" \
        || _f "picha could not reopen persisted edited.png on boot 2"
    grep -aqE '^df: [0-9]+/24 files, [1-9][0-9]* bytes used of ' <<< "$S2" || _f "boot 2 df check failed"
    return "$fail"
}

GOOD_B1='[gui] Tonga desktop rendered; type clear to return to console
frames: PC frame pool 0x3000000..0xb000000: 32768 frames (128 MiB), 1359 used, 31409 free
[desk] verify: 0 of 768 rows differ after a full redraw (0 partial frame(s) drawn before it)
[shot] saved shot1.png (256x192, 6420 bytes)
[shot] saved shotw.png (185x125, 4120 bytes)
[record] started (256x192 step=4, 256 pages, stream_cap=851968 bytes)
[record] captured frame 1
[record] stopped (frames=2, stream_bytes=2100, dropped=0)
[record] exported frame 0 to rec0.png (256x192, 5800 bytes)
[record] cleared (was_active=false, freed_pages=256)
frames: PC frame pool 0x3000000..0xb000000: 32768 frames (128 MiB), 1359 used, 31409 free
[kazi] added #1 prio=true: Ship Wave 17
[kazi] added #2 prio=false: Test Picha
[kazi] toggled #2 done=true
[desk] verify: 0 of 768 rows differ after a full redraw (2 partial frame(s) drawn before it)
[picha] opened '\''shot1.png'\'' (256x192 -> 256x192, pages=48)
[picha] cropped to 80x60
[desk] verify: 0 of 768 rows differ after a full redraw (3 partial frame(s) drawn before it)
[picha] saved edited.png (80x60, 2900 bytes)
[picha] closed (freed_pages=16)
frames: PC frame pool 0x3000000..0xb000000: 32768 frames (128 MiB), 1359 used, 31409 free
[hotspot] active=true
[hotspot] active=false
[desk] cloud: afrispot on
[desk] verify: 0 of 768 rows differ after a full redraw (4 partial frame(s) drawn before it)
[desk] cloud: afrispot off
HOST_PNG_VFS_CHECK_OK'

GOOD_B2='[vfs] VFS restored from disk: 6 files
[kazi] status: total=2 open=1 done=1 filter=all open_ui=false
[kazi] #1 [!] Ship Wave 17
[kazi] #2 [x] Test Picha
[picha] opened '\''edited.png'\'' (80x60 -> 80x60, pages=5)
[picha] closed (freed_pages=5)
df: 6/24 files, 35000 bytes used of 393216 (358216 free)'

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-utilities-selftest.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/b1.log"
        printf '%s\n' "$4" > "$D/b2.log"
        if grade "$D/b1.log" "$D/b2.log" > "$D/out.log" 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/out.log"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm green green "$GOOD_B1" "$GOOD_B2"
    arm panic-b2 red "$GOOD_B1" "$GOOD_B2"$'\n''KERNEL PANIC: test'
    arm verify-stale red "$(sed 's/verify: 0 of 768/verify: 2 of 768/' <<< "$GOOD_B1")" "$GOOD_B2"
    arm shot-zero red "$(sed 's/6420 bytes/0 bytes/' <<< "$GOOD_B1")" "$GOOD_B2"
    arm rec-leak red "$(awk '/frames: PC frame pool/{c++; if(c==2) sub(/1359 used/,"1615 used")}1' <<< "$GOOD_B1")" "$GOOD_B2"
    arm picha-leak red "$(awk '/frames: PC frame pool/{c++; if(c==3) sub(/1359 used/,"1375 used")}1' <<< "$GOOD_B1")" "$GOOD_B2"
    arm picha-zero-free red "$(sed 's/freed_pages=16/freed_pages=0/' <<< "$GOOD_B1")" "$GOOD_B2"
    arm kazi-no-persist red "$GOOD_B1" "$(grep -v 'Ship Wave 17' <<< "$GOOD_B2")"
    arm hotspot-cli-fail red "$(sed 's/active=true/active=false/' <<< "$GOOD_B1")" "$GOOD_B2"
    arm hotspot-tap-fail red "$(grep -v 'afrispot on' <<< "$GOOD_B1")" "$GOOD_B2"
    arm png-check-fail red "$(grep -v 'HOST_PNG_VFS_CHECK_OK' <<< "$GOOD_B1")" "$GOOD_B2"
    arm crop-mismatch red "$GOOD_B1" "$(sed 's/80x60 -> 80x60/64x48 -> 64x48/' <<< "$GOOD_B2")"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-utilities: Wave 17-D AfriShot, AfriRec, Kazi, Picha, AfriSpot =="
selftest || { echo "PC UTILITIES TEST FAILED (grader selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC UTILITIES SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC UTILITIES TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-utilities.XXXXXX")"
IMG="$W/disk.img"
printf 'boot-seed\n' > "$W/seed.txt"
$PY scripts/lib/mkvfs-big.py image "$IMG" --sectors 2048 seed.txt="$W/seed.txt" || {
    rm -rf "$W"; echo "PC UTILITIES TEST FAILED (mkvfs-big)"; exit 1
}

PORT="${UTL_PORT:-6410}"
QPORT=$((PORT + 1))

run_boot() {
    local phase="$1" out="$2"
    PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1024,yres=768 \
        -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
        -serial "tcp:127.0.0.1:$PORT,server,nowait" -qmp "tcp:127.0.0.1:$QPORT,server,nowait" &
    QPID=$!
    $PY -u - "$PORT" "$phase" > "$out" 2>&1 << 'PYEOF'
import re, socket, sys, time

port = int(sys.argv[1])
phase = sys.argv[2]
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

def cmd(c, wait_p=True):
    s.sendall((c + "\n").encode())
    if wait_p:
        res = read_until(PROMPT)
        sys.stdout.buffer.write(res)
        sys.stdout.buffer.flush()
        return res
    return b""

sys.stdout.buffer.write(read_until(PROMPT, timeout=90))
if phase == "boot1":
    for c in [
        "gui",
        "desk verify",
        "shot shot1.png",
        "desk open settings",
        "shot win shotw.png",
        "frame",
        "record start",
        "desk open about",
        "record frame",
        "record stop",
        "record status",
        "record export 0 rec0.png",
        "record clear",
        "frame",
        "tasks add ! Ship Wave 17",
        "tasks add Test Picha",
        "tasks toggle 2",
        "tasks open",
        "desk verify",
        "tasks close",
        "picha open shot1.png",
        "picha brush 2 40 30 5",
        "picha box 3 10 10 40 30",
        "picha redact 20 20 32 32",
        "picha flip h",
        "picha invert",
        "picha crop 4 4 80 60",
        "desk verify",
        "picha save edited.png",
        "picha close",
        "frame",
        "hotspot on",
        "hotspot status",
        "hotspot off",
        "desk open settings",
        "desk cloud open",
    ]:
        cmd(c)
    probe = cmd("desk cloud probe").decode(errors="replace")
    m = re.search(r"back (-?\d+) (-?\d+) (\d+) (\d+)", probe)
    if not m:
        raise RuntimeError(f"missing back box in cloud probe: {probe}")
    bx, by = int(m.group(1)), int(m.group(2))
    tab3_x, tab3_y = bx + 42, by + 33
    spot_x, spot_y = bx + 54, by + 105
    cmd(f"desk tap {tab3_x} {tab3_y}")
    cmd(f"desk tap {spot_x} {spot_y}")
    cmd("desk verify")
    cmd(f"desk tap {spot_x} {spot_y}")
    cmd("desk cloud close")
    cmd("sync")
    cmd("df")
else:
    for c in [
        "tasks status",
        "picha open edited.png",
        "picha status",
        "picha close",
        "df",
        "mem",
    ]:
        cmd(c)
s.close()
PYEOF
    local rc=$?
    kill "$QPID" 2> /dev/null
    wait "$QPID" 2> /dev/null
    return "$rc"
}

echo "  --- boot 1: desktop utilities + AFRIVFS sync ---"
run_boot boot1 "$W/boot1.log" || {
    clean "$W/boot1.log" | tail -30
    rm -rf "$W"; echo "PC UTILITIES TEST FAILED (boot 1)"; exit 1
}

echo "  --- host check: verify VFS PNG CRC-32, zlib, dimensions, tasks.txt ---"
$PY - "$IMG" >> "$W/boot1.log" << 'PYCHK'
import struct, sys, zlib

SECTOR, SLOTS, NAME_LEN = 512, 24, 24
EXT_FIRST, EXT_PER = 128, 31
data = open(sys.argv[1], "rb").read()
assert data[:8] == b"AFRIVFS1", f"bad magic {data[:8]!r}"
sb_flag = data[12]
files = {}
for i in range(SLOTS):
    m = data[(1 + 2 * i) * SECTOR:(2 + 2 * i) * SECTOR]
    if m[0] != 1:
        continue
    nlen, dlen, _mtime, true_len = struct.unpack_from("<IIII", m, 1 + NAME_LEN)
    name = m[1:1 + nlen].decode("utf-8", "replace")
    raw = bytearray(data[(2 + 2 * i) * SECTOR:(2 + 2 * i) * SECTOR + min(dlen, 512)])
    if sb_flag == 2 and true_len > 512:
        ext_start = (EXT_FIRST + EXT_PER * i) * SECTOR
        raw.extend(data[ext_start:ext_start + (true_len - 512)])
    files[name] = bytes(raw[:true_len if (sb_flag == 2 and true_len > 0) else dlen])

def verify_png(name, want_dims=None):
    assert name in files, f"missing {name} in VFS: {list(files)}"
    b = files[name]
    assert 64 <= len(b) <= 16384, f"{name} size {len(b)} invalid"
    assert b[:8] == b"\x89PNG\r\n\x1a\n", f"{name} bad PNG sig"
    pos = 8
    idat = bytearray()
    dims = None
    seen_iend = False
    while pos < len(b):
        clen = struct.unpack_from(">I", b, pos)[0]
        ctype = b[pos + 4:pos + 8]
        cbody = b[pos + 8:pos + 8 + clen]
        got_crc = struct.unpack_from(">I", b, pos + 8 + clen)[0]
        calc_crc = zlib.crc32(ctype + cbody) & 0xFFFFFFFF
        assert got_crc == calc_crc, f"{name} {ctype} CRC mismatch"
        if ctype == b"IHDR":
            w, h, bd, ct, comp, filt, inter = struct.unpack(">IIBBBBB", cbody)
            assert (bd, ct, comp, filt, inter) == (8, 2, 0, 0, 0)
            dims = (w, h)
        elif ctype == b"IDAT":
            idat.extend(cbody)
        elif ctype == b"IEND":
            seen_iend = True
        pos += 12 + clen
    assert seen_iend and dims is not None
    raw_px = zlib.decompress(bytes(idat))
    assert len(raw_px) == dims[1] * (1 + dims[0] * 3), f"{name} bad decompressed len"
    if want_dims is not None:
        assert dims == want_dims, f"{name} dims {dims} != {want_dims}"
    print(f"verified {name}: {dims[0]}x{dims[1]} ({len(b)} B)")

verify_png("shot1.png")
verify_png("shotw.png")
verify_png("rec0.png")
verify_png("edited.png", want_dims=(80, 60))
assert "tasks.txt" in files, "tasks.txt missing from VFS"
t = files["tasks.txt"].decode()
assert "[!] Ship Wave 17" in t and "[x] Test Picha" in t, f"unexpected tasks.txt: {t!r}"
print("HOST_PNG_VFS_CHECK_OK")
PYCHK

echo "  --- boot 2: cold reboot persistence check ---"
run_boot boot2 "$W/boot2.log" || {
    clean "$W/boot2.log" | tail -30
    rm -rf "$W"; echo "PC UTILITIES TEST FAILED (boot 2)"; exit 1
}

clean "$W/boot1.log" | grep -aE '^frames:|^\[shot\]|^\[record\]|^\[kazi\]|^\[picha\]|^\[hotspot\]|^\[desk\] (verify|cloud: afrispot)|^HOST_PNG_VFS_CHECK_OK|PANIC' | sed 's/^/  | /'
clean "$W/boot2.log" | grep -aE '^\[kazi\]|^\[picha\]|^vfscheck:|PANIC' | sed 's/^/  | /'

if grade "$W/boot1.log" "$W/boot2.log"; then
    rm -rf "$W"
    echo "PC UTILITIES TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC UTILITIES TEST FAILED"
exit 1
