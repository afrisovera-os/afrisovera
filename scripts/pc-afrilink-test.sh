#!/usr/bin/env bash
# pc-afrilink: end-to-end Wave 12A SC-11a verification on the PC kernel.
#
# Verifies:
#   - scripts/pc-afrilink-test.sh --selftest (grader sanity check, green + red arms)
#   - scripts/afrilink-peer.py --selftest (offline PPPoE/CHAP/MSS/DHCPv6 IA_PD check)
#   - Boot 1 (3-NIC QEMU + 16 MiB NVMe + scripts/afrilink-peer.py):
#       * eth0 (virtio-pci): Primary PPPoE (PADI/PADO/PADR/PADS, LCP MRU=1492, CHAP MD5 wiped,
#         IPCP 203.0.113.10, TCP SYN MSS clamped 1460->1452 with valid RFC 1624 checksum)
#       * eth1 (e1000e): Backup Starlink LEO (4s boot lease -> 300s 100.64.5.10 CGNAT lease +
#         DHCPv6 /56 IA_PD + /32 route to 192.168.100.1 dishy reachable even while eth0 active)
#       * Live < 2 s automatic failover (eth0 -> eth1) when Primary probes stop
#       * Live 15 s Starlink LEO handover held by 18 s State::Handover grace (0 spurious failovers)
#       * Live automatic failback (eth1 -> eth0) when Primary recovers
#       * Concurrent S3 demuxtest + afrihost max tick gap <= 50000 us + live masked report send
#       * Zero PPPoE secret / IMSI / ICCID / IMEI / APN leak in serial log AND received report
#   - Boot 2 (2x USB net adapters on qemu-xhci + QMP hot-unplug):
#       * Multi-slot USB NIC enumeration, DHCP/ping, clean xhci::forget() teardown on unplug
#       * afrilink mbim selftest + afrilink selftest PASS ("not yet tried on real hardware")
set -u
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

grade1() { # grade1 <serial1> <peerlog> <report_txt>
    local fail=0 S1 P R GAP
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log (boot 1)"; return 1; }
    S1="$(clean "$1")"
    P="$(cat "$2" 2> /dev/null)"
    R="$(cat "$3" 2> /dev/null)"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S1" && _f "kernel panicked in boot 1"
    grep -aqE '^\[afrinet\] nics=3 ' <<< "$S1" || _f "expected 3 enumerated NICs in boot 1"
    grep -aqE '^\[afrilink\] eth0 pppoe: session=0x[0-9a-f]+ mru=1492 mss=1452 ip=203\.0\.113\.10 ' <<< "$S1" \
        || _f "PPPoE session did not establish on eth0"
    grep -aqE '^\[afrilink\] eth1 lease: 100\.64\.5\.10 .* lease=300s cgnat=true transitions=[2-9][0-9]* dish_route=true' <<< "$S1" \
        || _f "Starlink 5s->300s CGNAT transition with dish_route=true missing"
    grep -aqE '^\[afrilink\] eth1 dhcpv6-pd: /56 delegated' <<< "$S1" \
        || _f "Starlink DHCPv6 IA_PD /56 delegation missing"
    local f_ms
    f_ms="$(grep -aoE '^\[afrilink\] failover: eth0 -> eth1 \([0-9]+ ms, profile=starlink, wan 100\.64\.5\.10, cgnat=true\)' <<< "$S1" | grep -oE '\([0-9]+ ms' | grep -oE '[0-9]+' | head -1)"
    if [ -z "$f_ms" ]; then
        _f "failover eth0 -> eth1 (starlink) missing"
    elif [ "$f_ms" -ge 2000 ]; then
        _f "failover latency was ${f_ms} ms (must be < 2000 ms)"
    else
        echo "  graded: failover latency ${f_ms} ms (< 2000 ms)"
    fi
    grep -aqE '^\[afrilink\] eth1 starlink: State::Handover entered \(18000ms LEO grace\)' <<< "$S1" \
        || _f "Starlink 18s LEO handover grace never entered"
    grep -aqE '^\[afrilink\] eth1 starlink: State::Handover recovered \(survived=[1-9][0-9]*\)' <<< "$S1" \
        || _f "Starlink 18s LEO handover grace did not recover cleanly"
    grep -aqE '^\[afrilink\] failback: eth1 -> eth0 \([0-9]+ ms, profile=pppoe, wan 203\.0\.113\.10\)' <<< "$S1" \
        || _f "automatic failback eth1 -> eth0 missing"
    grep -aqF 'PPPoE CHAP MD5 verified OK' <<< "$P" || _f "peer did not verify CHAP MD5"
    grep -aqF 'PPPoE verified clamped TCP SYN MSS=1452' <<< "$P" || _f "peer did not verify PPPoE TCP SYN MSS=1452 clamp"
    grep -aqF 'LAN s1_pppoe verified OK (ECHO-PPPOE:FIBER-PPPOE-OK)' <<< "$P" || _f "LAN -> PPPoE Primary TCP failed"
    grep -aqF 'LAN s1_dishy verified OK (DISHY-TELEMETRY-OK)' <<< "$P" || _f "LAN -> Starlink 192.168.100.1 dish telemetry failed"
    grep -aqF 'LAN s2_starlink verified OK (ECHO-STARLINK:STARLINK-FAILOVER-OK)' <<< "$P" || _f "LAN -> Starlink failover TCP failed"
    grep -aqF 'LAN s3_handover verified OK (ECHO-STARLINK:HANDOVER-SURVIVED)' <<< "$P" || _f "LAN -> Starlink post-handover TCP failed"
    grep -aqF 'LAN s4_failback verified OK (ECHO-PPPOE:FAILBACK-PPPOE-OK)' <<< "$P" || _f "LAN -> PPPoE failback TCP failed"
    grep -aqE 'wiped=true' <<< "$S1" || _f "PPPoE credentials were not marked wiped=true"
    local demux_cnt
    demux_cnt="$(grep -acE '^\[afrinet\] demuxtest: PASS .* open=0 ring_ok=true' <<< "$S1")"
    [ "$demux_cnt" -ge 3 ] || _f "expected >= 3 demuxtest PASSes (PPPoE + failover + failback), got $demux_cnt"
    GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
    if [ -z "$GAP" ]; then
        _f "missing '[afrihost] max tick gap: <N> us'"
    elif [ "$GAP" -gt 50000 ]; then
        _f "max tick gap was $GAP us (over 50000 us)"
    else
        echo "  graded: max tick gap ${GAP} us (<= 50000 us)"
    fi
    [ -n "$R" ] && grep -q 'AFRISOVERA FIELD REPORT' <<< "$R" || _f "masked field report was not received"
    for leak in ChapSecret991 fiber-user IMSI= ICCID= IMEI=; do
        grep -qF "$leak" <<< "$S1" && _f "secret/privacy leak '$leak' in serial log"
        grep -qF "$leak" <<< "$R" && _f "secret/privacy leak '$leak' in field report"
    done
    grep -qF "bad interface 'BadUser99'" <<< "$S1" && _f "bad interface echoed raw user argument in serial log"
    for leak in TestApn99 BadUser99 BadSec99 EthUser77 EthSec77; do
        grep -qF "$leak" <<< "$R" && _f "secret/privacy leak '$leak' in field report"
    done
    grep -qE 'afrisovera> afrilink mbim \*+' <<< "$R" || _f "masked afrilink mbim command missing from field report"
    grep -qE 'afrisovera> afrilink pppoe \*+' <<< "$R" || _f "masked mistyped afrilink pppoe command missing from field report"
    grep -qE 'afrisovera> afrilink pppoe eth7 \*+' <<< "$R" || _f "masked afrilink pppoe eth7 command missing from field report"
    return "$fail"
}

grade2() { # grade2 <serial2>
    local fail=0 S2
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log (boot 2)"; return 1; }
    S2="$(clean "$1")"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S2" && _f "kernel panicked in boot 2"
    grep -aqE '^\[afrinet\] nics=2 ' <<< "$S2" || _f "boot 2 did not enumerate 2 USB network interfaces"
    grep -aqE 'eth0: usb-.* unit=0 ' <<< "$S2" || _f "boot 2 missing USB unit 0"
    grep -aqE 'eth1: usb-.* unit=1 ' <<< "$S2" || _f "boot 2 missing USB unit 1"
    grep -aqE 'memory: all [0-9]+ controller structures inside their xHCI limits' <<< "$S2" || _f "usbaddr failed or reported structures crossing an xHCI limit"
    grep -aqE '\[xhci\] port [0-9]+: device unplugged' <<< "$S2" || _f "boot 2 did not log USB hot-unplug teardown"
    grep -aqE 'eth1: usb-.* link=down' <<< "$S2" || _f "boot 2 did not transition unplugged USB eth1 to link=down"
    grep -aqE '^\[afrilink\] mbim selftest: PASS .*not yet tried on real hardware' <<< "$S2" || _f "mbim selftest failed or missing hardware status"
    grep -aqE '^\[afrilink\] selftest: PASS .*mask=ok' <<< "$S2" || _f "afrilink selftest failed or missing mask=ok"
    return "$fail"
}

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-afrilink-selftest.XXXXXX")" || return 1
    cat > "$D/s1" << 'EOF'
[afrinet] nics=3 s3_open=0 rx_demux_armed=true passes=1
[afrilink] eth0 pppoe: session=0x11a0 mru=1492 mss=1452 ip=203.0.113.10 dns=203.0.113.53
[afrilink] eth1 lease: 100.64.5.10 gw=100.64.5.1 dns=1.1.1.1 lease=300s cgnat=true transitions=2 dish_route=true
[afrilink] eth1 dhcpv6-pd: /56 delegated
[afrilink] failover: eth0 -> eth1 (1502 ms, profile=starlink, wan 100.64.5.10, cgnat=true)
[afrilink] eth1 starlink: State::Handover entered (18000ms LEO grace)
[afrilink] eth1 starlink: State::Handover recovered (survived=1)
[afrilink] failback: eth1 -> eth0 (2050 ms, profile=pppoe, wan 203.0.113.10)
  eth0: role=primary profile=pppoe state=up ip=203.0.113.10 gw=203.0.113.1 mtu=1492 cgnat=false lease=0s trans=0 dish_route=false v6pd=/0 pppoe=established sess=0x11a0 mss_tx=4 wiped=true probes=10/10 handovers=0
[afrinet] demuxtest: PASS (dialed=2/2 rx_ok=2 open=0 ring_ok=true avail=64 used=64 rec=64 frames=10->10)
[afrinet] demuxtest: PASS (dialed=2/2 rx_ok=2 open=0 ring_ok=true avail=64 used=64 rec=64 frames=10->10)
[afrinet] demuxtest: PASS (dialed=4/4 rx_ok=4 open=0 ring_ok=true avail=64 used=64 rec=64 frames=10->10)
[afrihost] max tick gap: 12000 us
EOF
    cat > "$D/p" << 'EOF'
PPPoE CHAP MD5 verified OK
PPPoE verified clamped TCP SYN MSS=1452 from 203.0.113.10
LAN s1_pppoe verified OK (ECHO-PPPOE:FIBER-PPPOE-OK)
LAN s1_dishy verified OK (DISHY-TELEMETRY-OK)
LAN s2_starlink verified OK (ECHO-STARLINK:STARLINK-FAILOVER-OK)
LAN s3_handover verified OK (ECHO-STARLINK:HANDOVER-SURVIVED)
LAN s4_failback verified OK (ECHO-PPPOE:FAILBACK-PPPOE-OK)
EOF
    cat > "$D/r" << 'EOF'
AFRISOVERA FIELD REPORT 1
afrisovera> afrilink pppoe eth0 *******
afrisovera> afrilink mbim *********
afrisovera> afrilink pppoe ******************
afrisovera> afrilink pppoe eth7 *************************
EOF
    cat > "$D/s2" << 'EOF'
[afrinet] nics=2 s3_open=0 rx_demux_armed=false passes=0
  eth0: usb-ecm unit=0 zone=wan ip=10.0.2.15 MAC=52:54:00:12:34:56 link=up rx=3 tx=3
  eth1: usb-ecm unit=1 zone=wan ip=192.168.50.1 MAC=52:54:00:12:34:57 link=up rx=0 tx=0
memory: all 76 controller structures inside their xHCI limits (contexts in one 4 KiB page, rings and buffers in one 64 KiB block)
afrisovera> [xhci] port 6: device unplugged
  eth1: usb-ecm unit=1 zone=wan ip=192.168.50.1 MAC=52:54:00:12:34:57 link=down rx=0 tx=0
[afrilink] mbim selftest: PASS (IPS0 L2 synthesis, NTH16/NDP16 loop guard, Basic Connect CIDs, not yet tried on real hardware)
[afrilink] selftest: PASS (failover<2s starlink=5s->300s_cgnat dish=192.168.100.1 handover=18s pppoe=1492/1452 mbim=ips0 mask=ok)
EOF

    check_arm() {
        local name="$1" exp="$2" got
        shift 2
        if "$@" > "$D/glog" 2>&1; then got=green; else got=red; fi
        if [ "$got" = "$exp" ]; then
            pass=$((pass + 1)); echo "    arm $name: $got (expected $exp) OK"
        else
            bad=$((bad + 1)); echo "    arm $name: $got (expected $exp) GRADER BUG"; cat "$D/glog"
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    check_arm green1 green grade1 "$D/s1" "$D/p" "$D/r"
    check_arm green2 green grade2 "$D/s2"
    sed 's/1502 ms/2500 ms/' "$D/s1" > "$D/s1_slow"
    check_arm slow-failover red grade1 "$D/s1_slow" "$D/p" "$D/r"
    printf '%s\nChapSecret991\n' "$(cat "$D/r")" > "$D/r_leak"
    check_arm secret-leak red grade1 "$D/s1" "$D/p" "$D/r_leak"
    grep -v 'dialed=2/2' "$D/s1" > "$D/s1_nodemux2"
    check_arm missing-failover-demux red grade1 "$D/s1_nodemux2" "$D/p" "$D/r"
    sed 's/inside their xHCI limits/cross an xHCI limit/' "$D/s2" > "$D/s2_usbaddr"
    check_arm usbaddr-cross red grade2 "$D/s2_usbaddr"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-afrilink: Multi-WAN <2s failover, Starlink LEO, PPPoE MSS=1452, MBIM/USB =="
selftest || { echo "PC AFRILINK TEST FAILED (grader selftest)"; exit 1; }
[ "${1:-}" = "--selftest" ] && { echo "PC AFRILINK SELFTEST ONLY"; exit 0; }
$PY scripts/afrilink-peer.py --selftest || { echo "PC AFRILINK TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrilink.XXXXXX")"
BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"; rm -rf "$W"
    echo "PC AFRILINK TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrilink01,drive=d0"

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6360,server,nowait" -qmp "tcp:127.0.0.1:6361,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6360 6361 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25; rm -f "$IMG"; rm -rf "$W"
    echo "PC AFRILINK TEST FAILED (vfsformat v1 gave no code)"; exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6360,server,nowait" -qmp "tcp:127.0.0.1:6361,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6360 6361 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- boot 1: 3-NIC Multi-WAN (PPPoE Primary + Starlink Backup + LAN) ---"
PHASES="$W/phases"
mkdir -p "$PHASES"
PORTFILE="$W/wire.port"
DONEFILE="$W/peer.done"
FAILFILE="$W/peer.fail"
PEERLOG="$W/peer.log"

$PY -u scripts/afrilink-peer.py "$PORTFILE" "$PHASES" "$DONEFILE" "$FAILFILE" > "$PEERLOG" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do [ -s "$PORTFILE" ] && break; sleep 0.1; done
read -r W0_PORT W1_PORT LAN_PORT < "$PORTFILE" 2> /dev/null || true
if [ -z "${W0_PORT:-}" ] || [ -z "${W1_PORT:-}" ] || [ -z "${LAN_PORT:-}" ]; then
    kill "$PEER_PID" 2> /dev/null; rm -f "$IMG"; rm -rf "$W"
    echo "PC AFRILINK TEST FAILED (harness: wire peer never bound ports)"; exit 1
fi

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -fw_cfg name=opt/afrisovera/pppoe-test-auth,string=fiber-user:ChapSecret991 \
    $NVME \
    -netdev "socket,id=n0,connect=127.0.0.1:$W0_PORT" -device virtio-net-device,netdev=n0,mac=52:54:00:12:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$W1_PORT" -device e1000e,netdev=n1,mac=52:54:00:12:00:02 \
    -netdev "socket,id=n2,connect=127.0.0.1:$LAN_PORT" -device rtl8139,netdev=n2,mac=52:54:00:12:00:03 \
    -serial "tcp:127.0.0.1:6362,server,nowait" -qmp "tcp:127.0.0.1:6363,server,nowait" &
QPID=$!

timeout 260 $PY - "$PHASES" "$DONEFILE" "$FAILFILE" > "$W/boot1.log" 2>&1 << 'PYDRV'
import importlib.util, os, socket, sys, time

phases, donefile, failfile = sys.argv[1:4]
spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

def drain_to(sock, buf, target, timeout=60):
    deadline = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            end = idx + len(target)
            out = bytes(buf[:end])
            del buf[:end]
            return out
        left = deadline - time.time()
        if left <= 0:
            raise TimeoutError(f"timed out waiting for {target!r}; tail={bytes(buf[-200:])!r}")
        sock.settimeout(left)
        chunk = sock.recv(4096)
        if not chunk:
            raise EOFError(f"serial closed waiting for {target!r}; tail={bytes(buf[-200:])!r}")
        buf.extend(chunk)

s = sd.connect_serial(6362, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()

def run_cmd(cmd, timeout=45):
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, timeout=timeout)
    print(out.decode(errors="replace"), end="", flush=True)
    return out

def pump_until(check_fn, max_s=30):
    s.sendall(f"afrinet pump {int(max_s * 1000)}\n".encode())
    acc = bytearray()
    end = time.time() + max_s + 5
    ok = False
    while time.time() < end:
        if os.path.exists(failfile):
            s.sendall(b"\x03")
            raise RuntimeError(open(failfile).read().strip())
        if check_fn(acc):
            ok = True
            s.sendall(b"\x03")
            break
        s.settimeout(0.15)
        try:
            chunk = s.recv(4096)
            if chunk:
                acc.extend(chunk)
                print(chunk.decode(errors="replace"), end="", flush=True)
        except socket.timeout:
            pass
    if sd.PROMPT not in acc:
        buf.extend(acc)
        tail = drain_to(s, buf, sd.PROMPT, timeout=15)
        print(tail.decode(errors="replace"), end="", flush=True)
        acc.extend(tail)
    else:
        idx = acc.rfind(sd.PROMPT) + len(sd.PROMPT)
        buf.extend(acc[idx:])
    if not ok:
        raise RuntimeError(f"pump_until timed out after {max_s}s")
    return bytes(acc)

def mk(name):
    with open(os.path.join(phases, name), "w") as f:
        f.write("1\n")

run_cmd("afrihostseed", 30)
run_cmd("afrinet status", 20)
run_cmd("afrinet ip eth2 192.168.50.1 255.255.255.0", 20)
run_cmd("afrinet zone eth2 lan", 20)
run_cmd("afrilink pppoe eth0 primary", 20)
run_cmd("afrilink profile eth1 backup starlink", 20)
run_cmd("afrilink dhcp eth1 v6pd", 20)
run_cmd("afrilink probe eth1", 20)
run_cmd("afriwall enable", 20)
run_cmd("afrinet sqm enable 64 1024", 20)
run_cmd("afrinet forward on", 20)
run_cmd("afrilink failover 2000", 20)

# Stage 1: bring up PPPoE + Starlink 4s->300s CGNAT + /56 PD, then run LAN->PPPoE & LAN->192.168.100.1 dishy
pump_until(lambda a: os.path.exists(os.path.join(phases, "pppoe.ok"))
    and os.path.exists(os.path.join(phases, "starlink_cgnat.ok"))
    and os.path.exists(os.path.join(phases, "starlink_v6pd.ok")), 25)
run_cmd("afrilink probe eth0", 20)

mk("s1_pppoe.go")
pump_until(lambda a: os.path.exists(os.path.join(phases, "s1_pppoe.done")), 15)
mk("s1_dishy.go")
pump_until(lambda a: os.path.exists(os.path.join(phases, "s1_dishy.done")), 15)
run_cmd("afrinet demuxtest 198.51.100.2 8080 2", 30)

# Stage 2: kill Primary WAN (eth0) -> < 2s failover to Backup Starlink (eth1) + verify LAN->Starlink TCP & host demuxtest
mk("drop_wan0")
pump_until(lambda a: b"[afrilink] failover: eth0 -> eth1" in a, 12)
mk("s2_starlink.go")
pump_until(lambda a: os.path.exists(os.path.join(phases, "s2_starlink.done")), 15)
run_cmd("afrinet demuxtest 198.51.100.2 8080 2", 30)

# Stage 3: 15 s Starlink LEO handover blackhole while active -> survives in State::Handover without dropping route
mk("drop_wan1")
pump_until(lambda a: b"State::Handover entered" in a, 10)
run_cmd("afrinet pump 13500", 25)
os.remove(os.path.join(phases, "drop_wan1"))
pump_until(lambda a: b"State::Handover recovered" in a, 10)
mk("s3_handover.go")
pump_until(lambda a: os.path.exists(os.path.join(phases, "s3_handover.done")), 15)

# Stage 4: recover Primary WAN (eth0) -> automatic failback + verify LAN->PPPoE TCP
os.remove(os.path.join(phases, "drop_wan0"))
pump_until(lambda a: b"[afrilink] failback: eth1 -> eth0" in a, 15)
mk("s4_failback.go")
pump_until(lambda a: os.path.exists(os.path.join(phases, "s4_failback.done")), 15)

# Stage 5: S3 demuxtest + tick gap check + live masked report check
run_cmd("afrinet demuxtest 198.51.100.2 8080 4", 30)
run_cmd("afrilink status", 20)
run_cmd("afrinet status", 20)
s.sendall(b"afrihost\n")
ah_acc = bytearray()
ah_end = time.time() + 25
while time.time() < ah_end:
    s.settimeout(0.2)
    try:
        ch = s.recv(4096)
        if ch:
            ah_acc.extend(ch)
            print(ch.decode(errors="replace"), end="", flush=True)
            if b"[afri-httpd] listening :80" in ah_acc and b"[afri-dns] listening udp:53" in ah_acc:
                break
    except socket.timeout:
        pass
time.sleep(1.2)
s.sendall(b"\x03")
ah_tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(ah_tail.decode(errors="replace"), end="", flush=True)
run_cmd("afrinet forward off", 20)
run_cmd("afrinet sqm disable", 20)
run_cmd("afriwall disable", 20)
run_cmd("afrilink mbim TestApn99", 20)
run_cmd("afrilink pppoe BadUser99 BadSec99", 20)
run_cmd("afrilink pppoe eth7 backup EthUser77 EthSec77", 20)
run_cmd("afrilink disable", 20)
mk("report.go")
run_cmd("report 10.0.2.2:7700", 30)
with open(donefile, "w") as f:
    f.write("done\n")
s.close()
PYDRV

kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
kill "$PEER_PID" 2> /dev/null; wait "$PEER_PID" 2> /dev/null
PEER_RC=$?

echo "  --- boot 2: multi-slot USB net (2x usb-net on qemu-xhci) + hot-unplug + MBIM/AfriLink selftest ---"
PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -device qemu-xhci,id=xh0 \
    -netdev user,id=u0 -device usb-net,netdev=u0,mac=52:54:00:12:34:56,id=un0 \
    -netdev user,id=u1 -device usb-net,netdev=u1,mac=52:54:00:12:34:57,id=un1 \
    -serial "tcp:127.0.0.1:6364,server,nowait" -qmp "tcp:127.0.0.1:6365,server,nowait" &
QPID=$!

timeout 120 $PY - > "$W/boot2.log" 2>&1 << 'PYUSB'
import importlib.util, json, os, socket, time

spec = importlib.util.spec_from_file_location("shell_demo", os.path.join("scripts", "shell-demo.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

deadline = time.time() + 30
while True:
    try:
        q = socket.create_connection(("127.0.0.1", 6365), timeout=30)
        break
    except (ConnectionRefusedError, OSError):
        if time.time() >= deadline:
            raise
        time.sleep(0.1)
q.settimeout(5)
q.recv(4096)
q.sendall(b'{"execute":"qmp_capabilities"}\n')
q.recv(4096)

s = sd.connect_serial(6364, ceiling=90)
buf = bytearray()
def drain(target, timeout=60):
    end = time.time() + timeout
    while True:
        idx = buf.find(target)
        if idx >= 0:
            out = bytes(buf[:idx + len(target)])
            del buf[:idx + len(target)]
            return out
        s.settimeout(max(0.1, end - time.time()))
        ch = s.recv(4096)
        if not ch:
            raise EOFError("serial closed")
        buf.extend(ch)

drain(sd.PROMPT, 90)
def cmd(c, timeout=30):
    s.sendall(c.encode() + b"\n")
    o = drain(sd.PROMPT, timeout)
    print(o.decode(errors="replace"), end="", flush=True)
    return o

cmd("afrinet status", 20)
cmd("usbaddr", 20)
cmd("net dhcp", 30)
cmd("net ping", 20)
cmd("afrilink mbim selftest", 20)
cmd("afrilink selftest", 20)
# Hot-unplug second USB NIC un1 via QMP
q.sendall(b'{"execute":"device_del","arguments":{"id":"un1"}}\n')
time.sleep(1.5)
cmd("afrinet status", 20)
q.close()
s.close()
PYUSB

kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- peer output (rc=$PEER_RC) ---"
sed 's/^/  | /' "$PEERLOG" | tail -30

fail=0
grade1 "$W/boot1.log" "$PEERLOG" "$PHASES/report.txt" || fail=1
grade2 "$W/boot2.log" || fail=1

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRILINK TEST PASSED"
    exit 0
fi
echo "  failures kept logs in $W"
echo "PC AFRILINK TEST FAILED"
exit 1
