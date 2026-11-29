#!/usr/bin/env bash
# pc-mesh-sim (SC-1 / M-2): two-guest PC Sovereign Mesh over scripts/mesh-bridge.py across four NIC profiles:
#   1. virtio-net-pci (baseline two-node Noise XX + sealed HPKE bundle, F6 zero resent data segments)
#   2. e1000e (Intel 82574L: lse1000 DMA limits + frame counters advance carrying Noise + HPKE)
#   3. USB cdc-ncm (QEMU xHCI + usb-net ncm=on: NCM framing carries Noise XX with 0 bad blocks / stopped rx)
#   4. wifi-sim (--features pc,wifi-sim: joins AfriSim WPA2 over e1000 uplink, sends Noise + HPKE over Wi-Fi,
#      saves report to USB stick, and proves zero passphrases/SSIDs/BSSIDs/secrets in serial logs or report)
# Also runs NOSIMD_NEED_MESH=1 scripts/pc-nosimd-check.sh on mansa-pc.efi and mesh .rlib files.
#   scripts/pc-mesh-sim-test.sh              # selftest + No-SIMD check + four two-guest PC mesh profiles
#   scripts/pc-mesh-sim-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY=python3; command -v python3 > /dev/null || PY=python
PASS='sim-passphrase-1'

grade_pair() { # grade_pair <profile> <out_a> <out_b> <msg> <bridge_log> [report_file]
    "$PY" - "$@" <<'PY'
import re, sys

profile, fa, fb, msg, fbr = sys.argv[1:6]
frep = sys.argv[6] if len(sys.argv) > 6 else ""

def clean(path):
    raw = open(path, "rb").read().decode("utf-8", "replace")
    raw = raw.replace("\r", "")
    return re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", raw)

a = clean(fa)
b = clean(fb)
br = clean(fbr)
bad = []

def need(cond, what):
    if not cond:
        bad.append(what)

for side, txt in (("A", a), ("B", b)):
    if re.search(r"KERNEL PANIC|\[pc\] (EXCEPTION|PANIC)", txt):
        bad.append(f"{side}: kernel panic or exception")
    if "link FAILED" in txt:
        bad.append(f"{side}: printed 'link FAILED'")
    if "sim-passphrase-1" in txt:
        bad.append(f"{side}: Wi-Fi test passphrase leaked to serial log")

ida = re.search(r"\[mesh\] identity x25519 ([0-9a-f]{64})", a)
idb = re.search(r"\[mesh\] identity x25519 ([0-9a-f]{64})", b)
need(ida and idb, "identity x25519 line missing on A or B")

ua = re.search(r"link UP \(Noise XX initiator\) peer ([0-9a-f]{16}) SAS (\d{6})", a)
ub = re.search(r"link UP \(Noise XX responder\) peer ([0-9a-f]{16}) SAS (\d{6})", b)
need(ua, "A: no 'link UP (Noise XX initiator)'")
need(ub, "B: no 'link UP (Noise XX responder)'")
if ua and ub:
    need(ua.group(2) == ub.group(2), f"SAS mismatch: A={ua.group(2)} vs B={ub.group(2)}")
    if ida and idb:
        need(ua.group(1) == idb.group(1)[:16], "A did not learn B's identity key")
        need(ub.group(1) == ida.group(1)[:16], "B did not learn A's identity key")

need(re.search(r"bundle SEALED to [0-9a-f]{16} \(256 bytes, bucket 0\)", a), "A: no 'bundle SEALED ... 256 bytes, bucket 0'")
ob = re.search(r'bundle OPENED from ([0-9a-f]{16}) \(256 bytes sealed, type 1, created \d+\): "([^"]*)"', b)
need(ob, "B: no 'bundle OPENED'")
if ob:
    need(ob.group(2) == msg, f"B opened {ob.group(2)!r}, expected {msg!r}")
    if ida:
        need(ob.group(1) == ida.group(1)[:16], "B reports unexpected sender key")

need("peer CLOSED the link after the bundle" in a, "A: no REC_CLOSE from B")
need("send done: delivered" in a, "A: send done not confirmed")
need("listen done: bundle opened" in b, "B: listen done did not report bundle opened")

need(re.search(r"A->B TCP \d+->4401 flags 0x02", br), "bridge: no SYN from A to B:4401")
need(re.search(r"B->A TCP 4401->\d+ flags 0x12", br), "bridge: no SYN/ACK from B")
segs = re.findall(r"bridge: (A->B|B->A) TCP (\d+)->(\d+) flags 0x[0-9a-f]+ (\d+) byte\(s\) seq (\d+)", br)
need(segs, "bridge: no TCP segment lines with seq")
seen = {}
for s in segs:
    if int(s[3]) > 0:
        seen[s] = seen.get(s, 0) + 1
dups = [(k, n) for k, n in seen.items() if n > 1]
need(not dups, f"F6: {len(dups)} data segment(s) resent on the wire")

if profile == "e1000e":
    need(re.search(r"\[virtio\] slot \d+: virtio-net \(id=1\), emulated over the Intel NIC \(e1000\)", a),
         "A: e1000e not presented as emulated virtio-net")
    cnts = re.findall(r"^\s*frames sent (\d+), received (\d+)$", a, re.M)
    need(len(cnts) >= 2, f"A: expected two lse1000 counter readings, got {len(cnts)}")
    if len(cnts) >= 2:
        t1 = int(cnts[0][0]) + int(cnts[0][1])
        t2 = int(cnts[-1][0]) + int(cnts[-1][1])
        need(t1 > 0 and t2 > t1, f"A: e1000e counters did not advance across mesh traffic ({t1} -> {t2})")
    need(re.search(r"^\s*memory: all \d+ rings and buffers inside their limits", a, re.M),
         "A: lse1000 DMA limit check did not pass")
    need(re.search(r"^lsvirtio: slot \d+ \(emulated over e1000\) id 1 \(virtio-net\), [1-9]\d* frames in, [1-9]\d* out$", a, re.M),
         "A: lsvirtio did not report active e1000 frames")
elif profile == "cdcncm":
    need(re.search(r"^\[xhci\] port \d+: USB Ethernet adapter [0-9a-f:]+ \(CDC-NCM,", a, re.M),
         "A: USB adapter not enumerated as CDC-NCM")
    need(re.search(r"^\[virtio\] slot \d+: virtio-net \(id=1\), emulated over the USB Ethernet adapter \(CDC-NCM\)$", a, re.M),
         "A: CDC-NCM not presented as emulated virtio-net")
    need(re.search(r"^lsvirtio: slot \d+ \(emulated over usb-ncm\) id 1 \(virtio-net\), [1-9]\d* frames in, [1-9]\d* out$", a, re.M),
         "A: lsvirtio did not report active usb-ncm frames")
    need(re.search(r"^usbnettest: NCM [1-9]\d* block\(s\) in, most frames in one block \d+, [1-9]\d* block\(s\) out, bad blocks 0 \(last: none\), skipped entries 0, frames with no room \d+, receive buffers stopped 0$", a, re.M),
         "A: usbnettest did not report clean NCM blocks in/out with 0 bad blocks and 0 stopped rx")
elif profile == "wifisim":
    need(re.search(r"^\[virtio\] slot \d+: virtio-net \(id=1\), emulated over Wi-Fi \(the test image.s pretend radio\)$", a, re.M),
         "A: wifi-sim not active as virtio-net")
    need(re.search(r"^wifi connect: connected to 'AfriSim' \(WPA2-Personal\)$", a, re.M),
         "A: failed to join AfriSim WPA2-Personal")
    need(re.search(r"dropped: unprotected 0 bad MIC 0 replays 0 ", a),
         "A: wifi status reported unprotected, bad MIC, or replays")
    need(re.search(r"^report save: SAVED \\AFREPORT\\1\.TXT \(\d+ bytes\)", a, re.M),
         "A: report save did not write \\AFREPORT\\1.TXT")
    if not frep:
        bad.append("wifisim: missing extracted report file")
    else:
        rep = open(frep, "rb").read()
        for pat in (b"sim-passphrase-1", b"AfriSim"):
            if pat in rep:
                bad.append(f"wifisim report leaked {pat.decode('ascii', 'replace')}")

if bad:
    print(f"  [{profile}] FAIL:")
    for item in bad:
        print(f"    - {item}")
    sys.exit(1)
print(f"  [{profile}] OK (SAS {ua.group(2)}, {len(seen)} unique data seg(s), 0 resent)")
PY
}

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-mesh-sim-selftest.XXXXXX")" || return 1
    local IDA="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    local IDB="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    cat > "$D/a.ok" <<EOF
[mesh] identity x25519 $IDA
[mesh] link UP (Noise XX initiator) peer ${IDB:0:16} SAS 123456
[mesh] bundle SEALED to ${IDB:0:16} (256 bytes, bucket 0), sent as a BUNDLE record
[mesh] peer CLOSED the link after the bundle
[mesh] send done: delivered
EOF
    cat > "$D/b.ok" <<EOF
[mesh] identity x25519 $IDB
[mesh] link UP (Noise XX responder) peer ${IDA:0:16} SAS 123456
[mesh] bundle OPENED from ${IDA:0:16} (256 bytes sealed, type 1, created 1794225600): "Habari-PC"
[mesh] listen done: bundle opened
EOF
    cat > "$D/br.ok" <<'EOF'
[  0.100s] bridge: A->B TCP 41001->4401 flags 0x02 0 byte(s) seq 100
[  0.101s] bridge: B->A TCP 4401->41001 flags 0x12 0 byte(s) seq 200
[  0.102s] bridge: A->B TCP 41001->4401 flags 0x18 34 byte(s) seq 101
[  0.105s] bridge: B->A TCP 4401->41001 flags 0x18 50 byte(s) seq 201
EOF
    cat > "$D/a.e1000" <<EOF
[virtio] slot 0: virtio-net (id=1), emulated over the Intel NIC (e1000)
  frames sent 2, received 2
  memory: all 42 rings and buffers inside their limits (rings 16-byte aligned, buffers 8-byte aligned in one 4 KiB page)
$(cat "$D/a.ok")
  frames sent 10, received 9
  memory: all 42 rings and buffers inside their limits (rings 16-byte aligned, buffers 8-byte aligned in one 4 KiB page)
lsvirtio: slot 0 (emulated over e1000) id 1 (virtio-net), 9 frames in, 10 out
EOF
    cat > "$D/a.ncm" <<EOF
[xhci] port 5: USB Ethernet adapter 0525:a4a1 (CDC-NCM, full speed), slot 1, MAC 52:54:00:12:34:56
[virtio] slot 0: virtio-net (id=1), emulated over the USB Ethernet adapter (CDC-NCM)
$(cat "$D/a.ok")
lsvirtio: slot 0 (emulated over usb-ncm) id 1 (virtio-net), 9 frames in, 10 out
usbnettest: NCM 8 block(s) in, most frames in one block 1, 10 block(s) out, bad blocks 0 (last: none), skipped entries 0, frames with no room 0, receive buffers stopped 0
EOF
    cat > "$D/a.wifi" <<EOF
[virtio] slot 0: virtio-net (id=1), emulated over Wi-Fi (the test image's pretend radio)
wifi connect: connected to 'AfriSim' (WPA2-Personal)
  frames in 20 out 12 (send failures 0); dropped: unprotected 0 bad MIC 0 replays 0 not ours 0 malformed 0 queue full 0
$(cat "$D/a.ok")
report save: SAVED \AFREPORT\1.TXT (900 bytes), read back the same; 1000 KiB free on the stick
EOF
    printf 'AFRISOVERA FIELD REPORT 1\n== latest console ==\n== end of report ==\n' > "$D/rep.ok"
    printf 'AFRISOVERA FIELD REPORT 1\nsim-passphrase-1\n== end of report ==\n' > "$D/rep.leak"

    arm() { # arm <name> <want: green|red> <args...>
        local name="$1" want="$2" got
        shift 2
        if grade_pair "$@" > "$D/log" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$want" ]; then pass=$((pass + 1)); echo "    arm $name: $got OK"
        else bad=$((bad + 1)); echo "    arm $name: $got (wanted $want) FAIL"; cat "$D/log"; fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm virtio-green green virtio "$D/a.ok" "$D/b.ok" "Habari-PC" "$D/br.ok"
    arm e1000e-green green e1000e "$D/a.e1000" "$D/b.ok" "Habari-PC" "$D/br.ok"
    arm cdcncm-green green cdcncm "$D/a.ncm" "$D/b.ok" "Habari-PC" "$D/br.ok"
    arm wifisim-green green wifisim "$D/a.wifi" "$D/b.ok" "Habari-PC" "$D/br.ok" "$D/rep.ok"
    sed 's/SAS 123456/SAS 654321/' "$D/b.ok" > "$D/b.sas"
    arm sas-mismatch red virtio "$D/a.ok" "$D/b.sas" "Habari-PC" "$D/br.ok"
    printf '%s\n[  0.106s] bridge: A->B TCP 41001->4401 flags 0x18 34 byte(s) seq 101\n' "$(cat "$D/br.ok")" > "$D/br.dup"
    arm f6-dup red virtio "$D/a.ok" "$D/b.ok" "Habari-PC" "$D/br.dup"
    sed 's/frames sent 10, received 9/frames sent 2, received 2/' "$D/a.e1000" > "$D/a.e1000stuck"
    arm e1000e-stuck red e1000e "$D/a.e1000stuck" "$D/b.ok" "Habari-PC" "$D/br.ok"
    sed 's/bad blocks 0/bad blocks 1/' "$D/a.ncm" > "$D/a.ncmbad"
    arm cdcncm-badblock red cdcncm "$D/a.ncmbad" "$D/b.ok" "Habari-PC" "$D/br.ok"
    printf '%s\nsim-passphrase-1\n' "$(cat "$D/a.wifi")" > "$D/a.wifileak"
    arm wifi-serial-leak red wifisim "$D/a.wifileak" "$D/b.ok" "Habari-PC" "$D/br.ok" "$D/rep.ok"
    arm wifi-report-leak red wifisim "$D/a.wifi" "$D/b.ok" "Habari-PC" "$D/br.ok" "$D/rep.leak"
    rm -rf "$D"
    "$PY" -I scripts/mesh-bridge.py --selftest || bad=$((bad + 1))
    "$PY" scripts/lib/wifi-report-privacy.py --selftest || bad=$((bad + 1))
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-mesh-sim: two-guest PC Sovereign Mesh across virtio-net-pci, e1000e, cdc-ncm, wifi-sim =="
if ! selftest; then echo "PC-MESH-SIM TEST FAILED (grader selftest)"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC-MESH-SIM SELFTEST ONLY; no measurement taken"; exit 0; }

for d in "${QEMU_DIR:-}" "/c/Program Files/qemu" "$HOME/qemu/bin" /usr/local/bin /usr/bin; do
    [ -n "$d" ] || continue
    { [ -x "$d/qemu-system-x86_64" ] || [ -x "$d/qemu-system-x86_64.exe" ]; } && { PATH="$d:$PATH"; break; }
done
command -v qemu-system-x86_64 > /dev/null || { echo "PC-MESH-SIM TEST FAILED (harness: qemu-system-x86_64 not on PATH)"; exit 1; }
qemu-system-x86_64 -device usb-net,help 2> /dev/null | grep -q 'ncm-badparams' ||
    { echo "PC-MESH-SIM TEST FAILED (harness: QEMU usb-net lacks NCM mode from scripts/ci/qemu-usbnet-ncm.patch)"; exit 1; }
winpath() { if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

echo "  --- build normal PC kernel + No-SIMD check ---"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
[ -r "$PC_EFI" ] || { echo "PC-MESH-SIM TEST FAILED (harness: $PC_EFI not built)"; exit 1; }
NOSIMD_NEED_MESH=1 scripts/pc-nosimd-check.sh "$PC_EFI" "$PWD/target/x86_64-unknown-uefi/debug/deps" ||
    { echo "PC-MESH-SIM TEST FAILED (SIMD or cpuid found in PC mesh build)"; exit 1; }

echo "  --- build wifi-sim PC image ---"
SIMDIR="$PWD/target/wifi-sim"
CARGO_TARGET_DIR="$SIMDIR" cargo build --release -p mansa-kernel --bin mansa-pc --features pc,wifi-sim --target x86_64-unknown-uefi 2>&1 | tail -2
SIM_EFI="$SIMDIR/x86_64-unknown-uefi/release/mansa-pc.efi"
[ -r "$SIM_EFI" ] || { echo "PC-MESH-SIM TEST FAILED (harness: $SIM_EFI not built)"; exit 1; }
for m in AfriSim-wpa3 "$PASS"; do
    if grep -qaF -e "$m" "$PC_EFI"; then echo "PC-MESH-SIM TEST FAILED: normal image contains '$m'"; exit 1; fi
    grep -qaF -e "$m" "$SIM_EFI" || { echo "PC-MESH-SIM TEST FAILED: wifi-sim image lacks '$m'"; exit 1; }
done

REALQ="$(command -v qemu-system-x86_64)"
QDIR="$(dirname "$REALQ")"
OVMF=""
for f in "$QDIR/../share/qemu/edk2-x86_64-code.fd" "$QDIR/share/edk2-x86_64-code.fd" \
         /usr/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
    if [ -r "$f" ]; then OVMF="$f"; break; fi
done
[ -n "$OVMF" ] || { echo "PC-MESH-SIM TEST FAILED (harness: no x86-64 UEFI firmware found)"; exit 1; }

W="$(mktemp -d "$T/pc-mesh-sim.XXXXXX")"
mkdir -p "$W/stickA/EFI/BOOT" "$W/stickB/EFI/BOOT"
cp "$PC_EFI" "$W/stickB/EFI/BOOT/BOOTX64.EFI"

drive_pair() { # drive_pair <port_a> <port_b> <out_a> <out_b> <msg> <prep_json> <post_json>
    "$PY" -u - "$@" <<'PY'
import json, select, socket, sys, time

pa, pb = int(sys.argv[1]), int(sys.argv[2])
fa, fb, msg = sys.argv[3], sys.argv[4], sys.argv[5]
prep_a = json.loads(sys.argv[6])
post_a = json.loads(sys.argv[7])
PROMPT = b"afrisovera>"

def connect_ser(port, ceiling=90.0):
    end = time.time() + ceiling
    last = None
    while time.time() < end:
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=10)
            s.settimeout(0.2)
            return s
        except OSError as e:
            last = e
            time.sleep(0.05)
    raise SystemExit(f"drive_pair: port {port} never accepted ({last})")

def wait_boot_both(sa, sb, la, lb, ceiling=90.0):
    end = time.time() + ceiling
    ra, rb = False, False
    while time.time() < end and not (ra and rb):
        rlist = []
        if not ra: rlist.append(sa)
        if not rb: rlist.append(sb)
        r, _, _ = select.select(rlist, [], [], 0.2)
        for s, buf in ((sa, la), (sb, lb)):
            if s in r:
                try:
                    chunk = s.recv(4096)
                except OSError:
                    chunk = b""
                if chunk:
                    buf.extend(chunk)
        ra = PROMPT in la
        rb = PROMPT in lb
    return ra, rb

def wait_marker(sock, buf, start, marker, quiet=45.0, ceiling=120.0):
    t0 = time.time()
    hard = t0 + ceiling
    idle = t0 + quiet
    while time.time() < min(idle, hard):
        r, _, _ = select.select([sock], [], [], 0.2)
        if sock in r:
            try:
                chunk = sock.recv(4096)
            except OSError:
                break
            if not chunk:
                break
            buf.extend(chunk)
            idle = time.time() + quiet
            if marker == PROMPT:
                tail = buf[start:].rstrip()
                if tail.endswith(PROMPT) and len(tail) > len(PROMPT):
                    return True
            elif marker in buf[start:]:
                return True
    return False

def run_cmd(sock, buf, cmd):
    if cmd.startswith(":"):
        payload = cmd[1:].encode().decode("unicode_escape").encode("latin1")
        start = len(buf)
        sock.sendall(payload)
        if b"wifi connect " in payload:
            wait_marker(sock, buf, start, b"passphrase for ", quiet=30.0, ceiling=60.0)
        else:
            wait_marker(sock, buf, start, PROMPT, quiet=30.0, ceiling=90.0)
    else:
        start = len(buf)
        sock.sendall((cmd + "\r").encode())
        wait_marker(sock, buf, start, PROMPT, quiet=30.0, ceiling=90.0)

sa = connect_ser(pa)
sb = connect_ser(pb)
la, lb = bytearray(), bytearray()
try:
    wait_boot_both(sa, sb, la, lb)
    run_cmd(sb, lb, "mesh id")
    for c in prep_a:
        run_cmd(sa, la, c)

    b_listen_start = len(lb)
    sb.sendall(b"mesh listen 4401 90\r")
    wait_marker(sb, lb, b_listen_start, b"[net] TCP LISTEN", quiet=15.0, ceiling=30.0)

    a_send_start = len(la)
    sa.sendall(f"mesh send 10.0.2.2:4401 {msg}\r".encode())

    done_a, done_b = False, False
    hard = time.time() + 120.0
    while time.time() < hard and not (done_a and done_b):
        rlist = []
        if not done_a: rlist.append(sa)
        if not done_b: rlist.append(sb)
        r, _, _ = select.select(rlist, [], [], 0.2)
        if sa in r:
            chunk = sa.recv(4096)
            if chunk: la.extend(chunk)
        if sb in r:
            chunk = sb.recv(4096)
            if chunk: lb.extend(chunk)
        done_a = b"mesh send " in la[a_send_start:] and la[a_send_start:].rstrip().endswith(PROMPT)
        done_b = b"mesh listen " in lb[b_listen_start:] and lb[b_listen_start:].rstrip().endswith(PROMPT)

    for c in post_a:
        run_cmd(sa, la, c)
    time.sleep(0.5)
    for s, buf in ((sa, la), (sb, lb)):
        s.settimeout(0.2)
        try:
            while True:
                c = s.recv(4096)
                if not c: break
                buf.extend(c)
        except OSError:
            pass
finally:
    open(fa, "wb").write(la)
    open(fb, "wb").write(lb)
    sa.close()
    sb.close()
PY
}

run_profile() { # run_profile <profile> <msg> <usb_a: 0|1> <deva> <devb> <prep_json> <post_json>
    local prof="$1" msg="$2" usb_a="$3" deva="$4" devb="$5" prep_json="$6" post_json="$7"
    local P="$W/$prof"
    mkdir -p "$P"
    local portfile="$P/ports" ready="$P/ready" brlog="$P/bridge.log" outa="$P/a.log" outb="$P/b.log"
    rm -f "$portfile" "$ready" "$brlog" "$outa" "$outb"

    $PY -u scripts/mesh-bridge.py "$portfile" "$ready" 220 > "$brlog" 2>&1 &
    local br=$!
    for _ in $(seq 1 40); do [ -s "$portfile" ] && break; sleep 0.25; done
    local pa pb
    read -r pa pb < "$portfile" || true
    [ -n "${pb:-}" ] || { kill "$br" 2> /dev/null; echo "  [$prof] bridge never bound ports"; return 1; }

    local -a drv_a=()
    if [ "$usb_a" = "1" ]; then
        $PY scripts/lib/fat32img.py make "$P/stickA.img" "$SIM_EFI"
        drv_a=(-device qemu-xhci,id=xhci -drive "if=none,id=stk,format=raw,file=$(winpath "$P/stickA.img")" -device usb-storage,bus=xhci.0,drive=stk)
    else
        cp "$PC_EFI" "$W/stickA/EFI/BOOT/BOOTX64.EFI"
        drv_a=(-drive "format=raw,file=fat:rw:$(winpath "$W/stickA")")
    fi

    # shellcheck disable=SC2086
    "$REALQ" -M q35 -cpu max -m 256M -display none \
        -drive "if=pflash,format=raw,readonly=on,file=$(winpath "$OVMF")" \
        "${drv_a[@]}" -netdev "socket,id=n0,connect=127.0.0.1:$pa" $deva \
        -serial "tcp:127.0.0.1:5810,server,nowait" -qmp "tcp:127.0.0.1:5811,server,nowait" 2> "$P/qa.err" &
    local qa=$!
    sleep 0.5
    # shellcheck disable=SC2086
    "$REALQ" -M q35 -cpu max -m 256M -display none \
        -drive "if=pflash,format=raw,readonly=on,file=$(winpath "$OVMF")" \
        -drive "format=raw,file=fat:rw:$(winpath "$W/stickB")" \
        -netdev "socket,id=n0,connect=127.0.0.1:$pb" $devb \
        -serial "tcp:127.0.0.1:5812,server,nowait" -qmp "tcp:127.0.0.1:5813,server,nowait" 2> "$P/qb.err" &
    local qb=$!

    drive_pair 5810 5812 "$outa" "$outb" "$msg" "$prep_json" "$post_json"
    kill "$qa" "$qb" 2> /dev/null || true
    wait "$qa" "$qb" 2> /dev/null || true
    kill "$br" 2> /dev/null || true
    wait "$br" 2> /dev/null || true

    local rep=""
    if [ "$usb_a" = "1" ]; then
        mkdir -p "$P/fromstick" "$P/repdir"
        $PY scripts/lib/fat32img.py extract "$P/stickA.img" "$P/fromstick" > /dev/null 2>&1 || true
        if [ -r "$P/fromstick/AFREPORT/1.TXT" ]; then
            rep="$P/fromstick/AFREPORT/1.TXT"
            cp "$rep" "$P/repdir/1.txt"
            $PY scripts/lib/wifi-report-privacy.py "$P/repdir" | sed "s/^/  [$prof] /"
            [ "${PIPESTATUS[0]}" -eq 0 ] || return 1
        fi
    fi
    grade_pair "$prof" "$outa" "$outb" "$msg" "$brlog" "$rep"
}

fail=0
echo "  --- profile 1/4: virtio-net-pci ---"
M1="Habari-virtio-$$"
run_profile virtio "$M1" 0 "-device virtio-net-pci,netdev=n0" "-device virtio-net-pci,netdev=n0" \
    '["mesh id"]' '[]' || fail=1

echo "  --- profile 2/4: e1000e ---"
M2="Habari-e1000e-$$"
run_profile e1000e "$M2" 0 "-device e1000e,netdev=n0" "-device e1000e,netdev=n0" \
    '["lse1000","mesh id"]' '["lse1000","lsvirtio"]' || fail=1

echo "  --- profile 3/4: usb cdc-ncm ---"
M3="Habari-cdcncm-$$"
run_profile cdcncm "$M3" 0 "-device qemu-xhci,id=xhci -device usb-net,netdev=n0,ncm=on,bus=xhci.0" "-device virtio-net-pci,netdev=n0" \
    '["mesh id"]' '["lsvirtio","usbnettest"]' || fail=1

echo "  --- profile 4/4: wifi-sim (AfriSim WPA2 over e1000 uplink + report privacy) ---"
M4="Habari-wifisim-$$"
WPREP="$(printf '["wifi scan",":wifi connect AfriSim\\r",":%s\\r","wifi status","mesh id"]' "$PASS")"
run_profile wifisim "$M4" 1 "-device e1000e,netdev=n0" "-device virtio-net-pci,netdev=n0" \
    "$WPREP" '["report save","wifi disconnect"]' || fail=1

if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC-MESH-SIM TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC-MESH-SIM TEST FAILED"
exit 1
