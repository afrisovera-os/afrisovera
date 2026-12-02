#!/usr/bin/env bash
# Verify W17-B Apple Silicon (`board-m1`) kernel build, M1 Pro board map,
# clean-room FDT + S5L UART + Apple AIC FIQ + Retina SimpleFB drivers,
# standard QEMU M1 DTB boot, and relocated 48-bit VA->PA `-device loader` boot.
set -uo pipefail

cd "$(dirname "$0")/.."
PY=python3
command -v "$PY" >/dev/null 2>&1 || PY=python

grade_outputs() {
    "$PY" - "$1" "$2" "$3" "$4" <<'PY'
import re, sys

std_log = open(sys.argv[1], "rb").read().decode("latin1")
reloc_log = open(sys.argv[2], "rb").read().decode("latin1")
pure_log = open(sys.argv[3], "rb").read().decode("latin1")
ovl_log = open(sys.argv[4], "rb").read().decode("latin1")

def fail(msg):
    print(f"BOARD-M1 TEST FAILED ({msg})")
    sys.exit(1)

def need(hay, label, *frags):
    for f in frags:
        if f not in hay:
            fail(f"{label}: missing {f!r}")

need(
    std_log,
    "standard M1 DTB boot",
    "board: apple-m1-pro (t6000)",
    "verdict          same machine",
    "s5l selftest: 4/4 PASS",
    "aic selftest: 4/4 PASS",
    "m1dt selftest: 6/6 PASS",
    "fiq selftest: 2/2 PASS",
    "simplefb selftest: 5/5 PASS",
    "simplefb: active 0x78000000 (640x480, stride 2560, x2r10g10b10)",
    "identity map: Normal-window self-test over every known board",
)
m_win = re.search(r"identity map: (\d+)/(\d+) window checks held", std_log)
if not m_win or int(m_win.group(1)) != int(m_win.group(2)) or int(m_win.group(1)) < 11:
    fail(f"std window check count failed: {m_win.group(0) if m_win else 'missing'}")
if "[FAIL]" in std_log:
    fail("standard M1 DTB boot printed [FAIL]")

need(
    reloc_log,
    "relocated 0x44200000 Image boot",
    "board: apple-m1-pro (t6000)",
    "verdict          same machine",
    "s5l selftest: 4/4 PASS",
    "aic selftest: 4/4 PASS",
    "m1dt selftest: 6/6 PASS",
    "fiq selftest: 2/2 PASS",
    "simplefb selftest: 5/5 PASS",
)
if "[FAIL]" in reloc_log:
    fail("relocated M1 DTB boot printed [FAIL]")
m = re.search(r"frame allocator: \d+ frames \(\d+ MiB\) from (0x[0-9a-fA-F]+)", reloc_log)
if not m:
    fail("relocated boot missing frame allocator base")
fbase = int(m.group(1), 16)
if fbase < 0x44200000:
    fail(f"relocated boot frame base {m.group(1)} < 0x44200000 (phys_kernel_end did not reflect relocation)")

need(
    pure_log,
    "Leg 3 pure S5L+AIC2 boot",
    "LEG3_ULCON=0x00000003",
    "LEG3_AIC2_GIC_LEAK=0x00000000",
)
m_utxh = re.search(r"LEG3_UTXH=(0x[0-9a-fA-F]+)", pure_log)
if not m_utxh or int(m_utxh.group(1), 16) == 0:
    fail(f"Leg 3 S5L UTXH stayed zero (UART_IS_S5L/TX broken): {m_utxh.group(0) if m_utxh else 'missing'}")
m_fb = re.search(r"LEG3_SIMPLEFB_NONZERO=(\d+)", pure_log)
if not m_fb or int(m_fb.group(1)) < 100:
    fail(f"Leg 3 SimpleFB pixels blank: {m_fb.group(0) if m_fb else 'missing'}")

need(
    ovl_log,
    "Leg 4 overlapping 0x40400000 Image boot",
    "board: apple-m1-pro (t6000)",
    "verdict          same machine",
    "fiq selftest: 2/2 PASS",
    "pmap: kernel@0x40200000",
    "uartinfo: part 0x011 (PL011)",
)
if "[FAIL]" in ovl_log or "PANIC" in ovl_log:
    fail("Leg 4 overlapping 0x40400000 boot reported [FAIL] or PANIC")
m_ovl = re.search(r"frame allocator: \d+ frames \(\d+ MiB\) from (0x[0-9a-fA-F]+)", ovl_log)
if not m_ovl or int(m_ovl.group(1), 16) < 0x41E00000:
    fail(f"Leg 4 frame base too low (overlap clamp broken): {m_ovl.group(1) if m_ovl else 'missing'}")

print(
    f"BOARD-M1 GRADER PASSED (std=ok, reloc={m.group(1)}, ovl={m_ovl.group(1)}, "
    f"pure_s5l_utxh={m_utxh.group(1)}, pure_fb_px={m_fb.group(1)})"
)
PY
}

if [ "${1:-}" = "--selftest" ]; then
    T="$(mktemp -d "${TMPDIR:-/tmp}/board-m1-selftest.XXXXXX")"
    trap 'rm -rf "$T"' EXIT
    GOOD_STD="$T/good-std.out"
    GOOD_REL="$T/good-rel.out"
    GOOD_PURE="$T/good-pure.out"
    GOOD_OVL="$T/good-ovl.out"
    cat > "$GOOD_STD" <<'EOF'
board: apple-m1-pro (t6000)
verdict          same machine
simplefb: active 0x78000000 (640x480, stride 2560, x2r10g10b10)
s5l selftest: 4/4 PASS (8N1 init, TX, RX, bounded timeout)
aic selftest: 4/4 PASS (AICv1 INFO/WHOAMI/EVENT+SW_CLR & AIC2 0x4800/0xC000, fiq_ticks=0, ext=0)
m1dt selftest: 6/6 PASS (apple,j314s multi-ranges + disabled-skip + aic2 + s5l + 16GiB@1TiB)
fiq selftest: 2/2 PASS (fiq_ticks=18, el0_fiq_preempts=18)
simplefb selftest: 5/5 PASS (x2r10g10b10 Retina + dc cvac present_rows)
identity map: Normal-window self-test over every known board
identity map: 14/14 window checks held
EOF
    cat > "$GOOD_REL" <<'EOF'
[mansa] frame allocator: 200000 frames (781 MiB) from 0x45000000 (RAM top 0x78000000, tree)
board: apple-m1-pro (t6000)
verdict          same machine
s5l selftest: 4/4 PASS
aic selftest: 4/4 PASS
m1dt selftest: 6/6 PASS
fiq selftest: 2/2 PASS
simplefb selftest: 5/5 PASS
EOF
    cat > "$GOOD_PURE" <<'EOF'
LEG3_ULCON=0x00000003
LEG3_UTXH=0x0000000a
LEG3_AIC2_GIC_LEAK=0x00000000
LEG3_SIMPLEFB_NONZERO=12400
EOF
    cat > "$GOOD_OVL" <<'EOF'
[mansa] frame allocator: 253440 frames (990 MiB) from 0x42200000 (RAM top 0x80000000, tree)
board: apple-m1-pro (t6000)
verdict          same machine
fiq selftest: 2/2 PASS (fiq_ticks=17, el0_fiq_preempts=17)
uartinfo: part 0x011 (PL011)
pmap: kernel@0x40200000, heap 0/1048576, 253440 frames, wasm 64KiB, 7 MMIO devices
EOF
    grade_outputs "$GOOD_STD" "$GOOD_REL" "$GOOD_PURE" "$GOOD_OVL" \
        || { echo "BOARD-M1 SELFTEST FAILED (positive)"; exit 1; }

    BAD="$T/bad.out"
    for pat in "s5l selftest: 4/4 PASS" "aic selftest: 4/4 PASS" "m1dt selftest: 6/6 PASS" "fiq selftest: 2/2 PASS" "simplefb selftest: 5/5 PASS" "same machine"; do
        "$PY" -c "import sys; s=open(sys.argv[1]).read().replace(sys.argv[2], 'REMOVED'); open(sys.argv[3],'w').write(s)" "$GOOD_STD" "$pat" "$BAD"
        if grade_outputs "$BAD" "$GOOD_REL" "$GOOD_PURE" "$GOOD_OVL" >/dev/null 2>&1; then
            echo "BOARD-M1 SELFTEST FAILED (fail-red missed removal of $pat)"
            exit 1
        fi
    done
    "$PY" -c "import sys; s=open(sys.argv[1]).read().replace('0x45000000', '0x41200000'); open(sys.argv[2],'w').write(s)" "$GOOD_REL" "$BAD"
    if grade_outputs "$GOOD_STD" "$BAD" "$GOOD_PURE" "$GOOD_OVL" >/dev/null 2>&1; then
        echo "BOARD-M1 SELFTEST FAILED (fail-red missed un-relocated frame base)"
        exit 1
    fi
    "$PY" -c "import sys; s=open(sys.argv[1]).read().replace('14/14 window checks held', '10/11 window checks held'); open(sys.argv[2],'w').write(s)" "$GOOD_STD" "$BAD"
    if grade_outputs "$BAD" "$GOOD_REL" "$GOOD_PURE" "$GOOD_OVL" >/dev/null 2>&1; then
        echo "BOARD-M1 SELFTEST FAILED (fail-red missed partial window check pass)"
        exit 1
    fi
    for sub in "LEG3_UTXH=0x0000000a|LEG3_UTXH=0x00000000" "LEG3_AIC2_GIC_LEAK=0x00000000|LEG3_AIC2_GIC_LEAK=0x40000000" "LEG3_SIMPLEFB_NONZERO=12400|LEG3_SIMPLEFB_NONZERO=0"; do
        old="${sub%|*}"; new="${sub#*|}"
        "$PY" -c "import sys; s=open(sys.argv[1]).read().replace(sys.argv[2], sys.argv[3]); open(sys.argv[4],'w').write(s)" "$GOOD_PURE" "$old" "$new" "$BAD"
        if grade_outputs "$GOOD_STD" "$GOOD_REL" "$BAD" "$GOOD_OVL" >/dev/null 2>&1; then
            echo "BOARD-M1 SELFTEST FAILED (fail-red missed Leg 3 check $old -> $new)"
            exit 1
        fi
    done
    "$PY" -c "import sys; s=open(sys.argv[1]).read().replace('0x42200000', '0x40600000'); open(sys.argv[2],'w').write(s)" "$GOOD_OVL" "$BAD"
    if grade_outputs "$GOOD_STD" "$GOOD_REL" "$GOOD_PURE" "$BAD" >/dev/null 2>&1; then
        echo "BOARD-M1 SELFTEST FAILED (fail-red missed Leg 4 overlapping clamp regression)"
        exit 1
    fi
    echo "BOARD-M1 SELFTEST PASSED (positive + 12 fail-red controls)"
    exit 0
fi

bash scripts/make-mac-m1n1.sh build/mac-m1 \
    || { echo "BOARD-M1 TEST FAILED (package build)"; exit 1; }

ELF="target/aarch64-unknown-none/release/mansa-kernel"
IMG="build/mac-m1/mansa-m1.Image"
W="$(mktemp -d "${TMPDIR:-/tmp}/board-m1.XXXXXX")"
trap 'rm -rf "$W"' EXIT

DTB="$W/m1.dtb"
DTB_PURE="$W/m1-pure.dtb"
TRAMP="$W/tramp.bin"
TRAMP_PURE="$W/tramp-pure.bin"
TRAMP_OVL="$W/tramp-ovl.bin"

"$PY" - "$DTB" "$TRAMP" "$DTB_PURE" "$TRAMP_PURE" "$TRAMP_OVL" <<'PY'
import struct, sys

def pad4(b):
    r = len(b) % 4
    return b + (b"\x00" * (4 - r) if r else b"")

class FdtBuilder:
    def __init__(self):
        self.struct = bytearray()
        self.strings = bytearray()
        self.str_off = {}

    def intern(self, name):
        b = name.encode("ascii") + b"\x00"
        if b not in self.str_off:
            self.str_off[b] = len(self.strings)
            self.strings.extend(b)
        return self.str_off[b]

    def begin(self, name):
        self.struct.extend(struct.pack(">I", 1))
        self.struct.extend(pad4(name.encode("ascii") + b"\x00"))

    def end(self):
        self.struct.extend(struct.pack(">I", 2))

    def prop(self, name, val):
        off = self.intern(name)
        self.struct.extend(struct.pack(">III", 3, len(val), off))
        self.struct.extend(pad4(val))

    def finish(self):
        self.struct.extend(struct.pack(">I", 9))
        rsv = b"\x00" * 16
        off_mem_rsvmap = 40
        off_struct = off_mem_rsvmap + len(rsv)
        sz_struct = len(self.struct)
        off_strings = off_struct + sz_struct
        sz_strings = len(self.strings)
        totalsize = off_strings + sz_strings
        hdr = struct.pack(
            ">IIIIIIIIII",
            0xD00DFEED, totalsize, off_struct, off_strings,
            off_mem_rsvmap, 17, 16, 0, sz_strings, sz_struct
        )
        return hdr + rsv + bytes(self.struct) + bytes(self.strings)

f = FdtBuilder()
f.begin("")
f.prop("#address-cells", struct.pack(">I", 2))
f.prop("#size-cells", struct.pack(">I", 2))
f.prop("model", b"Apple MacBook Pro (M1 Pro, J314s)\x00")
f.prop("compatible", b"apple,j314s\x00apple,t6000\x00apple,arm-platform\x00")

f.begin("memory@40000000")
f.prop("device_type", b"memory\x00")
f.prop("reg", struct.pack(">QQ", 0x40000000, 0x38000000))
f.end()

f.begin("pl011@9000000")
f.prop("compatible", b"arm,pl011\x00arm,primecell\x00")
f.prop("reg", struct.pack(">QQ", 0x09000000, 0x1000))
f.end()

f.begin("intc@8000000")
f.prop("compatible", b"arm,cortex-a15-gic\x00")
f.prop("reg", struct.pack(">QQQQ", 0x08000000, 0x10000, 0x08010000, 0x10000))
f.end()

f.begin("chosen")
f.prop("#address-cells", struct.pack(">I", 2))
f.prop("#size-cells", struct.pack(">I", 2))
f.begin("framebuffer@78000000")
f.prop("compatible", b"simple-framebuffer\x00")
f.prop("reg", struct.pack(">QQ", 0x78000000, 640 * 480 * 4))
f.prop("width", struct.pack(">I", 640))
f.prop("height", struct.pack(">I", 480))
f.prop("stride", struct.pack(">I", 640 * 4))
f.prop("format", b"x2r10g10b10\x00")
f.end()
f.end()

f.end()
open(sys.argv[1], "wb").write(f.finish())

# AArch64 PC trampoline placed at 0x4410_0000 for relocated boot:
tramp = struct.pack("<IIIIQQ", 0x58000080, 0x580000A1, 0xD61F0020, 0xD503201F, 0x44000000, 0x44200000)
open(sys.argv[2], "wb").write(tramp)

# Leg 3 DTB: pure Apple S5L UART (0x7900_0000) + Apple AIC2 (0x7901_0000) via /soc ranges, NO PL011, NO GIC.
p = FdtBuilder()
p.begin("")
p.prop("#address-cells", struct.pack(">I", 2))
p.prop("#size-cells", struct.pack(">I", 2))
p.prop("model", b"Apple MacBook Pro (M1 Pro, J314s)\x00")
p.prop("compatible", b"apple,j314s\x00apple,t6000\x00apple,arm-platform\x00")

p.begin("memory@40000000")
p.prop("device_type", b"memory\x00")
p.prop("reg", struct.pack(">QQ", 0x40000000, 0x38000000))
p.end()

p.begin("soc")
p.prop("#address-cells", struct.pack(">I", 2))
p.prop("#size-cells", struct.pack(">I", 2))
p.prop("ranges", struct.pack(">QQQ", 0x0, 0x79000000, 0x20000))

p.begin("serial@0")
p.prop("compatible", b"apple,s5l-uart\x00")
p.prop("reg", struct.pack(">QQ", 0x0, 0x4000))
p.end()

p.begin("aic@10000")
p.prop("compatible", b"apple,aic2\x00")
p.prop("reg", struct.pack(">QQ", 0x10000, 0x10000))
p.end()
p.end()

p.begin("chosen")
p.prop("#address-cells", struct.pack(">I", 2))
p.prop("#size-cells", struct.pack(">I", 2))
p.begin("framebuffer@78000000")
p.prop("compatible", b"simple-framebuffer\x00")
p.prop("reg", struct.pack(">QQ", 0x78000000, 640 * 480 * 4))
p.prop("width", struct.pack(">I", 640))
p.prop("height", struct.pack(">I", 480))
p.prop("stride", struct.pack(">I", 640 * 4))
p.prop("format", b"x2r10g10b10\x00")
p.end()
p.end()

p.end()
open(sys.argv[3], "wb").write(p.finish())

# Leg 4 overlapping relocation trampoline at 0x4410_0000: x0 = 0x4400_0000, branch to 0x4040_0000.
tramp_ovl = struct.pack("<IIIIQQ", 0x58000080, 0x580000A1, 0xD61F0020, 0xD503201F, 0x44000000, 0x40400000)
open(sys.argv[5], "wb").write(tramp_ovl)

# Leg 3 AArch64 trampoline at 0x4410_0000 (verified via clang + llvm-objdump):
# Initializes RAM scratchpads 0x7900_0000 (S5L UTRSTAT=4, UFSTAT=0, UTXH=0) and 0x7901_0000
# (AIC_INFO=256, AIC2+0x100=0), loads DTB=0x4400_0000 -> x0, branches to 0x4420_0000.
tramp_pure = struct.pack(
    "<IIIIIIIIIIIIIIIIQQQQ",
    0x58000201, 0x52800002, 0xB9000022, 0x52800082,
    0xB9001022, 0x52800002, 0xB9001822, 0xB9002022,
    0x58000141, 0x52802002, 0xB9000422, 0x52800002,
    0xB9010022, 0x580000E0, 0x58000103, 0xD61F0060,
    0x79000000, 0x79010000, 0x44000000, 0x44200000,
)
open(sys.argv[4], "wb").write(tramp_pure)
PY

. "$(dirname "$0")/lib/afrish-boot.sh"

# Leg 1: Standard boot via ARM64 Image loader (-kernel "$IMG" passes live DTB in x0).
qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -smp 1 -m 1G \
    -dtb "$DTB" -device ramfb -display none \
    -serial tcp:127.0.0.1:4862,server,nowait \
    -qmp tcp:127.0.0.1:4863,server,nowait -kernel "$IMG" &
QPID=$!
afrish_wait_boot 4862 4863
OUT_STD="${TMPDIR:-/tmp}/board-m1-std.out"
"$PY" scripts/shell-demo.py 4862 4863 "$W/std.png" \
    "echo warmup" "board" "board machine" "simplefb" \
    "s5l selftest" "aic selftest" "m1dt selftest" "fiq selftest" "simplefb selftest" "pmap test" > "$OUT_STD" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

# Leg 2: Relocated raw Image boot at 0x4420_0000 (not 0x4020_0000) via `-device loader`.
qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -smp 1 -m 1G \
    -device ramfb -display none \
    -serial tcp:127.0.0.1:4864,server,nowait \
    -qmp tcp:127.0.0.1:4865,server,nowait \
    -device loader,file="$TRAMP",addr=0x44100000,force-raw=on \
    -device loader,addr=0x44100000,cpu-num=0 \
    -device loader,file="$DTB",addr=0x44000000,force-raw=on \
    -device loader,file="$IMG",addr=0x44200000,force-raw=on &
QPID=$!
afrish_wait_boot 4864 4865
OUT_REL="${TMPDIR:-/tmp}/board-m1-reloc.out"
"$PY" scripts/shell-demo.py 4864 4865 "$W/reloc.png" \
    "echo warmup" "board" "board machine" \
    "s5l selftest" "aic selftest" "m1dt selftest" "fiq selftest" "simplefb selftest" > "$OUT_REL" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

# Leg 3: Pure Apple S5L UART + AIC2 boot (no PL011, no GIC in DTB), graded via QMP pmemsave.
qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -smp 1 -m 1G \
    -device ramfb -display none \
    -serial tcp:127.0.0.1:4866,server,nowait \
    -qmp tcp:127.0.0.1:4867,server,nowait \
    -device loader,file="$TRAMP_PURE",addr=0x44100000,force-raw=on \
    -device loader,addr=0x44100000,cpu-num=0 \
    -device loader,file="$DTB_PURE",addr=0x44000000,force-raw=on \
    -device loader,file="$IMG",addr=0x44200000,force-raw=on &
QPID=$!
OUT_PURE="${TMPDIR:-/tmp}/board-m1-pure.out"
"$PY" - "$W" "$OUT_PURE" <<'PY'
import json, os, socket, struct, sys, time

work, out_path = sys.argv[1], sys.argv[2]
sock = None
for _ in range(100):
    try:
        sock = socket.create_connection(("127.0.0.1", 4867), timeout=2.0)
        break
    except OSError:
        time.sleep(0.05)
if sock is None:
    open(out_path, "w").write("LEG3_ERROR=qmp_connect_failed\n")
    sys.exit(0)

f = sock.makefile("r", encoding="utf-8", errors="replace")
f.readline()  # QMP greeting

def qmp(cmd):
    sock.sendall((json.dumps(cmd) + "\r\n").encode())
    while True:
        line = f.readline()
        if not line:
            return {}
        obj = json.loads(line)
        if "return" in obj or "error" in obj:
            return obj

qmp({"execute": "qmp_capabilities"})

def read_mem(addr, size, tag):
    p = os.path.join(work, f"mem_{tag}.bin")
    qmp({"execute": "pmemsave", "arguments": {"val": addr, "size": size, "filename": p}})
    for _ in range(40):
        if os.path.exists(p) and os.path.getsize(p) >= size:
            break
        time.sleep(0.02)
    return open(p, "rb").read() if os.path.exists(p) else b""

ulcon, utxh, aic_leak, fb_nz = 0, 0, 0xFFFFFFFF, 0
deadline = time.time() + 15.0
while time.time() < deadline:
    uart_mem = read_mem(0x79000000, 0x30, "uart")
    if len(uart_mem) >= 0x24:
        ulcon = struct.unpack("<I", uart_mem[0x00:0x04])[0]
        utxh = struct.unpack("<I", uart_mem[0x20:0x24])[0]
    fb_mem = read_mem(0x78000000, 640 * 480 * 4, "fb")
    if len(fb_mem) >= 640 * 480 * 4:
        fb_nz = sum(1 for i in range(0, len(fb_mem), 16) if fb_mem[i:i+4] != b"\x00\x00\x00\x00")
    if ulcon == 3 and utxh != 0 and fb_nz > 100:
        break
    time.sleep(0.1)

# Allow process::run_demo() + shell::run() startup to finish, then verify AIC2+0x100 was never touched by gic::enable().
time.sleep(1.0)
aic_mem = read_mem(0x79010000, 0x120, "aic")
if len(aic_mem) >= 0x104:
    aic_leak = struct.unpack("<I", aic_mem[0x100:0x104])[0]
uart_mem = read_mem(0x79000000, 0x30, "uart2")
if len(uart_mem) >= 0x24:
    ulcon = struct.unpack("<I", uart_mem[0x00:0x04])[0]
    utxh = struct.unpack("<I", uart_mem[0x20:0x24])[0]
sock.close()

with open(out_path, "w") as out:
    out.write(f"LEG3_ULCON={ulcon:#010x}\n")
    out.write(f"LEG3_UTXH={utxh:#010x}\n")
    out.write(f"LEG3_AIC2_GIC_LEAK={aic_leak:#010x}\n")
    out.write(f"LEG3_SIMPLEFB_NONZERO={fb_nz}\n")
PY
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

# Leg 4: Overlapping relocated Image boot at 0x4040_0000 (mid-[va_base, va_span_end)).
qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -smp 1 -m 1G \
    -device ramfb -display none \
    -serial tcp:127.0.0.1:4868,server,nowait \
    -qmp tcp:127.0.0.1:4869,server,nowait \
    -device loader,file="$TRAMP_OVL",addr=0x44100000,force-raw=on \
    -device loader,addr=0x44100000,cpu-num=0 \
    -device loader,file="$DTB",addr=0x44000000,force-raw=on \
    -device loader,file="$IMG",addr=0x40400000,force-raw=on &
QPID=$!
afrish_wait_boot 4868 4869
OUT_OVL="${TMPDIR:-/tmp}/board-m1-ovl.out"
"$PY" scripts/shell-demo.py 4868 4869 "$W/ovl.png" \
    "echo warmup" "board" "board machine" "fiq selftest" "uartinfo" "uartflags" "pmap" > "$OUT_OVL" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

grep -aE "frame allocator:|board:|verdict|selftest:|simplefb:|identity map:|checks held|\[FAIL\]|LEG3_|pmap:|uartinfo:" "$OUT_STD" "$OUT_REL" "$OUT_PURE" "$OUT_OVL" | sed 's/^/  /'

if grade_outputs "$OUT_STD" "$OUT_REL" "$OUT_PURE" "$OUT_OVL"; then
    echo "BOARD-M1 TEST PASSED  (M1 Pro Legs 1-4: QEMU DTB, relocated 0x44200000, pure S5L+AIC2, & overlapping 0x40400000)"
    exit 0
else
    echo "BOARD-M1 TEST FAILED (see output above)"
    exit 1
fi
