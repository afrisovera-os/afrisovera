#!/usr/bin/env bash
# pc-afrispot: end-to-end Wave 12B SC-11b AfriSpot Sovereign Router verification on the PC kernel.
#
# Verifies:
#   - scripts/pc-afrispot-test.sh --selftest (grader sanity check, green + red arms)
#   - scripts/afrispot-peer.py --selftest (offline DHCPv4/VLAN/QinQ/DHCPv6 IA_PD/RA verification)
#   - Deterministic reproducible build of kernel/src/pc/afri-dhcpd-x86_64.bin via scripts/build-afrispot.sh
#   - Boot 0: 16 MiB NVMe formatted with AFRIVFS2 (v1())
#   - Boot 1 (2-NIC QEMU + 16 MiB NVMe + PC_CPU=max + scripts/afrispot-peer.py):
#       * eth0 (virtio-pci WAN via AfriLink starlink DHCPv4 + DHCPv6 /56 IA_PD), eth1 (e1000e LAN/VLAN trunk)
#       * afrispot selftest PASS (non-DFS 1/6/11, SrvConn.local_ip, Guest VLAN 20, IoT VLAN 30, QinQ drop, report masking)
#       * afrispot ap TestSpot 52 refused (non-DFS 2.4 GHz 1/6/11 only)
#       * afrispot ap TestSpot 6 fails closed cleanly to wired/VLAN router without iwm hardware
#       * afrispot serve: ring-3 afri-dhcpd (Grant::LanDhcpRa ONLY) verifies E_PERM on WAN tcp_dial/dns_a/tcp_listen/udp:53,
#         issues DHCPv4 leases + SLAAC /64 RAs derived from AfriLink /56 PD on LAN (0/1), Guest (20), IoT (30)
#       * LAN -> WAN SNAT + LAN -> 192.168.50.1:80 HTTP & :53 DNS while AfriLink WAN is active (SrvConn.local_ip)
#       * Guest VLAN 20 WAN-only egress + strict LAN/IoT/admin isolation + QinQ drop
#       * IoT VLAN 30 Offline default isolation + AllowlistCidrs selective WAN pass while blocking LAN & Guest
#       * clean Ctrl+C exit (0/0/0 sockets, frames0 == frames1, max tick gap <= 50000 us)
#       * masked field report check (no passphrase/SSID leak) & afrispot disable wiping AP keys
#   - Boot 2 (normal binary, no test-grants): afrihostseed refused cleanly & no wifi-sim strings in normal image
#   - Boot 3 (--features pc,wifi-sim, PC_CPU=max): wifi-sim WPA2-CCMP AP 4-way handshake + CCMP + drbg::wipe selftest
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
    grep -aqE '^\[afrispot\] selftest: PASS ' <<< "$S1" || _f "afrispot selftest failed or missing"
    grep -aqE '^\[afrispot\] ap channel 52 refused: only non-DFS 2\.4 GHz channels 1, 6, 11 are permitted$' <<< "$S1" \
        || _f "non-DFS channel 52 refusal missing"
    grep -aqE '^\[afrispot\] ap .* failed closed to wired/VLAN router: ' <<< "$S1" \
        || _f "AP fail-closed to wired/VLAN router diagnostic missing"
    grep -aqF '[afri-dhcpd] capability isolation verified E_PERM' <<< "$S1" \
        || _f "afri-dhcpd capability isolation E_PERM check missing"
    grep -aqF '[afri-dhcpd] listening udp:67 (Grant::LanDhcpRa)' <<< "$S1" \
        || _f "afri-dhcpd failed to bind udp:67"
    grep -aqF '[afrispot] cloud host active: true' <<< "$S1" \
        || _f "AFRIHOST_ACTIVE was not true during afrispot serve"
    grep -aqE '^\[desk\] cloud: .* host off;' <<< "$S1" \
        || _f "AFRIHOST_ACTIVE did not return to false after afrispot serve stopped"
    grep -aqE '^\[afri-dhcpd\] ack vlan=1 ip=192\.168\.50\.' <<< "$S1" || _f "LAN DHCPACK log missing"
    grep -aqE '^\[afri-dhcpd\] ack vlan=20 ip=192\.168\.60\.' <<< "$S1" || _f "Guest VLAN 20 DHCPACK log missing"
    grep -aqE '^\[afri-dhcpd\] ack vlan=30 ip=192\.168\.70\.' <<< "$S1" || _f "IoT VLAN 30 DHCPACK log missing"
    grep -aqF '[afri-dhcpd] ra vlan=1 /64 advertised' <<< "$S1" || _f "LAN SLAAC RA /64 missing"
    grep -aqF '[afri-dhcpd] ra vlan=20 /64 advertised' <<< "$S1" || _f "Guest VLAN 20 SLAAC RA /64 missing"
    grep -aqF '[afri-dhcpd] ra vlan=30 /64 advertised' <<< "$S1" || _f "IoT VLAN 30 SLAAC RA /64 missing"
    grep -aqE '^\[afrispot\] 3 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" \
        || _f "afrispot serve leaked sockets or frames on exit"
    grep -aqE '^\[afrispot\] 1 ended; sockets open 0/0/0; frames in use ([0-9]+) before and \1 after \(ok\)$' <<< "$S1" \
        || _f "afrispot run leaked sockets or frames on exit"
    grep -aqF '[afrispot] disabled (AP keys wiped)' <<< "$S1" || _f "afrispot disable wipe line missing"

    GAP="$(grep -aoE '^\[afrihost\] max tick gap: [0-9]+ us$' <<< "$S1" | grep -oE '[0-9]+' | head -1)"
    if [ -z "$GAP" ]; then
        _f "missing '[afrihost] max tick gap: <N> us'"
    elif [ "$GAP" -gt 50000 ]; then
        _f "max tick gap was $GAP us (over 50000 us)"
    else
        echo "  graded: max tick gap ${GAP} us (<= 50000 us)"
    fi

    grep -aqF 'DHCPv4 + SLAAC /64 RA verified across LAN(0), Guest(20), and IoT(30)' <<< "$P" \
        || _f "peer did not verify DHCPv4 + SLAAC /64 RA across all 3 VLANs"
    grep -aqF 'LAN SNAT + LAN HTTP :80 (local_ip=192.168.50.1) + LAN DNS :53 verified OK' <<< "$P" \
        || _f "peer did not verify LAN SNAT or SrvConn.local_ip HTTP/DNS"
    grep -aqF 'Guest VLAN 20 WAN-only NAT + LAN/IoT/admin isolation + QinQ drop verified OK' <<< "$P" \
        || _f "peer did not verify Guest VLAN 20 isolation or QinQ drop"
    grep -aqF 'Guest VLAN 20 BCP38 + LAN_ARP_CACHE anti-poisoning verified OK' <<< "$P" \
        || _f "peer did not verify Guest VLAN 20 BCP38 or LAN_ARP_CACHE anti-poisoning"
    grep -aqF 'IoT VLAN 30 default Offline isolation verified OK' <<< "$P" \
        || _f "peer did not verify IoT VLAN 30 Offline default"
    grep -aqF 'IoT VLAN 30 allowlist pass + LAN/Guest/non-allowlist isolation verified OK' <<< "$P" \
        || _f "peer did not verify IoT VLAN 30 allowlist"

    [ -n "$R" ] && grep -q 'AFRISOVERA FIELD REPORT' <<< "$R" || _f "masked field report was not received"
    for leak in SpotSecret42; do
        grep -qF "$leak" <<< "$S1" && _f "secret leak '$leak' in serial log"
        grep -qF "$leak" <<< "$R" && _f "secret leak '$leak' in field report"
    done
    grep -qF "TestSpot" <<< "$R" && _f "hotspot SSID leaked unmasked in field report"
    grep -qE 'afrisovera> afrispot ap \*+' <<< "$R" || _f "masked afrispot ap command missing from field report"
    return "$fail"
}

grade2() { # grade2 <serial2> <serial3_sim>
    local fail=0 S2 S3
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing serial log (boot 2)"; return 1; }
    [ -r "$2" ] || { echo "  FAIL: missing serial log (boot 3 sim)"; return 1; }
    S2="$(clean "$1")"
    S3="$(clean "$2")"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S2" && _f "kernel panicked in boot 2"
    grep -aqF '[afrihost] seed refused' <<< "$S2" || _f "boot 2: afrihostseed was not refused without test-grants"
    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S3" && _f "kernel panicked in boot 3 (wifi-sim)"
    grep -aqE '^\[afrispot\] selftest: PASS .*mask=ok\)$' <<< "$S3" || _f "boot 3 wifi-sim AP handshake selftest failed"
    return "$fail"
}

selftest() {
    local D pass=0 bad=0
    D="$(mktemp -d "$T/pc-afrispot-selftest.XXXXXX")" || return 1
    cat > "$D/s1" << 'EOF'
[afrispot] selftest: PASS (step=init non_dfs=1,6,11 vlan20_guest=wan_only vlan30_iot=offline qinq=drop local_ip=ok mask=ok)
[afrispot] ap channel 52 refused: only non-DFS 2.4 GHz channels 1, 6, 11 are permitted
[afrispot] ap '********' failed closed to wired/VLAN router: no Intel Wi-Fi (iwm) device (not yet tried on real hardware)
[afri-dhcpd] capability isolation verified E_PERM
[afri-dhcpd] listening udp:67 (Grant::LanDhcpRa)
[afrispot] cloud host active: true
[afri-dhcpd] ra vlan=1 /64 advertised
[afri-dhcpd] ra vlan=20 /64 advertised
[afri-dhcpd] ra vlan=30 /64 advertised
[afri-dhcpd] ack vlan=1 ip=192.168.50.100
[afri-dhcpd] ack vlan=20 ip=192.168.60.100
[afri-dhcpd] ack vlan=30 ip=192.168.70.100
[afrispot] 3 ended; sockets open 0/0/0; frames in use 42 before and 42 after (ok)
[afrihost] max tick gap: 9000 us
[desk] cloud: panel closed; mode off; ai off; peers 0; host off; wall off; link off
[afrispot] 1 ended; sockets open 0/0/0; frames in use 42 before and 42 after (ok)
[afrispot] disabled (AP keys wiped)
EOF
    cat > "$D/p" << 'EOF'
DHCPv4 + SLAAC /64 RA verified across LAN(0), Guest(20), and IoT(30)
LAN SNAT + LAN HTTP :80 (local_ip=192.168.50.1) + LAN DNS :53 verified OK
Guest VLAN 20 WAN-only NAT + LAN/IoT/admin isolation + QinQ drop verified OK
Guest VLAN 20 BCP38 + LAN_ARP_CACHE anti-poisoning verified OK
IoT VLAN 30 default Offline isolation verified OK
IoT VLAN 30 allowlist pass + LAN/Guest/non-allowlist isolation verified OK
EOF
    cat > "$D/r" << 'EOF'
AFRISOVERA FIELD REPORT 1
afrisovera> afrispot ap **********
[afrispot] ap '********' failed closed to wired/VLAN router: no Intel Wi-Fi (iwm) device
EOF
    cat > "$D/s2" << 'EOF'
[afrihost] seed refused: requires fw_cfg opt/afrisovera/test-grants
EOF
    cat > "$D/s3" << 'EOF'
[afrispot] selftest: PASS (step=init non_dfs=1,6,11 vlan20_guest=wan_only vlan30_iot=offline qinq=drop local_ip=ok mask=ok)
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
    check_arm green2 green grade2 "$D/s2" "$D/s3"
    grep -v 'Guest VLAN 20 WAN-only NAT' "$D/p" > "$D/p_noguest"
    check_arm guest-missing red grade1 "$D/s1" "$D/p_noguest" "$D/r"
    grep -v 'BCP38 + LAN_ARP_CACHE' "$D/p" > "$D/p_nospoof"
    check_arm spoof-missing red grade1 "$D/s1" "$D/p_nospoof" "$D/r"
    printf '%s\nTestSpot\n' "$(cat "$D/r")" > "$D/r_leak"
    check_arm ssid-leak red grade1 "$D/s1" "$D/p" "$D/r_leak"
    sed 's/channel 52 refused/channel 52 accepted/' "$D/s1" > "$D/s1_dfs"
    check_arm dfs-accepted red grade1 "$D/s1_dfs" "$D/p" "$D/r"
    sed 's/seed refused/seeded/' "$D/s2" > "$D/s2_fail"
    check_arm no-grants-fail red grade2 "$D/s2_fail" "$D/s3"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-afrispot: AfriSpot Router, 802.1Q Guest/IoT VLANs, Ring-3 afri-dhcpd, iwm SoftAP =="
selftest || { echo "PC AFRISPOT TEST FAILED (grader selftest)"; exit 1; }
[ "${1:-}" = "--selftest" ] && { echo "PC AFRISPOT SELFTEST ONLY"; exit 0; }
$PY scripts/afrispot-peer.py --selftest || { echo "PC AFRISPOT TEST FAILED (peer selftest)"; exit 1; }

W="$(mktemp -d "$T/pc-afrispot.XXXXXX")"
if ! bash scripts/build-afrispot.sh "$W/bins"; then
    rm -rf "$W"
    echo "PC AFRISPOT TEST FAILED (build-afrispot)"
    exit 1
fi
if ! cmp -s "$W/bins/afri-dhcpd-x86_64.bin" "kernel/src/pc/afri-dhcpd-x86_64.bin"; then
    echo "  FAIL: kernel/src/pc/afri-dhcpd-x86_64.bin differs from freshly built $W/bins/afri-dhcpd-x86_64.bin"
    sha256sum "$W/bins/afri-dhcpd-x86_64.bin" "kernel/src/pc/afri-dhcpd-x86_64.bin" || true
    echo "  rebuilt binary kept in $W"
    echo "PC AFRISPOT TEST FAILED (bin reproducibility)"
    exit 1
fi
echo "  repro check: kernel/src/pc/afri-dhcpd-x86_64.bin matches source build"

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
NORMAL_EFI="$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi"
export PC_EFI="${PC_EFI:-$NORMAL_EFI}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"; rm -rf "$W"
    echo "PC AFRISPOT TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi

SIMDIR="$PWD/target/wifi-sim"
CARGO_TARGET_DIR="$SIMDIR" cargo build -p mansa-kernel --bin mansa-pc --features pc,wifi-sim --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
SIM_EFI="$SIMDIR/x86_64-unknown-uefi/debug/mansa-pc.efi"
if [ ! -r "$SIM_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"; rm -rf "$W"
    echo "PC AFRISPOT TEST FAILED (harness: $SIM_EFI was not built)"
    exit 1
fi
rm -f "$BL"

if grep -qaF -e "AfriSim-wpa3" "$NORMAL_EFI"; then
    rm -rf "$W"; echo "  FAIL: normal PC image contains wifi-sim test string"; echo "PC AFRISPOT TEST FAILED"; exit 1
fi
grep -qaF -e "AfriSim-wpa3" "$SIM_EFI" || { rm -rf "$W"; echo "  FAIL: wifi-sim image missing marker"; echo "PC AFRISPOT TEST FAILED"; exit 1; }

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"

IMG="$W/nvme.img"
head -c 16777216 /dev/zero > "$IMG"
NVME="-drive file=$IMG,if=none,format=raw,id=d0 -device nvme,serial=afrispot01,drive=d0"

echo "  --- boot 0: format AFRIVFS2 on 16 MiB NVMe ---"
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6370,server,nowait" -qmp "tcp:127.0.0.1:6371,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6370 6371 "$W" "claimdisk nvme" "vfsformat v1" > "$W/b0a.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
CODE="$(clean "$W/b0a.log" | sed -n 's/^vfsformat: to go ahead, type: vfsformat v1 yes \([0-9]*\)$/\1/p' | head -1)"
if [ -z "$CODE" ]; then
    clean "$W/b0a.log" | tail -25; rm -f "$IMG"; rm -rf "$W"
    echo "PC AFRISPOT TEST FAILED (vfsformat v1 gave no code)"; exit 1
fi
qemu-system-aarch64 -M virt -m 256M -display none $NVME \
    -serial "tcp:127.0.0.1:6370,server,nowait" -qmp "tcp:127.0.0.1:6371,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6370 6371 "$W" "vfsformat v1 yes $CODE" "sync" > "$W/b0b.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- boot 1: 2-NIC AfriSpot Router, 802.1Q VLANs, & Ring-3 afri-dhcpd ---"
PHASES="$W/phases"
mkdir -p "$PHASES"
PORTFILE="$W/wire.port"
DONEFILE="$W/peer.done"
FAILFILE="$W/peer.fail"
PEERLOG="$W/peer.log"

$PY -u scripts/afrispot-peer.py "$PORTFILE" "$PHASES" "$DONEFILE" "$FAILFILE" > "$PEERLOG" 2>&1 &
PEER_PID=$!
for _ in $(seq 1 40); do [ -s "$PORTFILE" ] && break; sleep 0.1; done
read -r W0_PORT LAN_PORT < "$PORTFILE" 2> /dev/null || true
if [ -z "${W0_PORT:-}" ] || [ -z "${LAN_PORT:-}" ]; then
    kill "$PEER_PID" 2> /dev/null; rm -f "$IMG"; rm -rf "$W"
    echo "PC AFRISPOT TEST FAILED (harness: wire peer never bound ports)"; exit 1
fi

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -fw_cfg name=opt/afrisovera/hotspot-test-auth,string=TestSpot:SpotSecret42 \
    $NVME \
    -netdev "socket,id=n0,connect=127.0.0.1:$W0_PORT" -device virtio-net-device,netdev=n0,mac=52:54:00:12:00:01 \
    -netdev "socket,id=n1,connect=127.0.0.1:$LAN_PORT" -device e1000e,netdev=n1,mac=52:54:00:12:00:02 \
    -serial "tcp:127.0.0.1:6372,server,nowait" -qmp "tcp:127.0.0.1:6373,server,nowait" &
QPID=$!

timeout 240 $PY - "$PHASES" "$DONEFILE" "$FAILFILE" > "$W/boot1.log" 2>&1 << 'PYDRV'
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

s = sd.connect_serial(6372, ceiling=120)
buf = bytearray()
drain_to(s, buf, sd.PROMPT, timeout=120)
buf.clear()

def run_cmd(cmd, timeout=45):
    s.sendall(cmd.encode() + b"\n")
    out = drain_to(s, buf, sd.PROMPT, timeout=timeout)
    print(out.decode(errors="replace"), end="", flush=True)
    return out

def mk(name):
    with open(os.path.join(phases, name), "w") as f:
        f.write("1\n")

def wait_marker(name, max_s=35):
    p = os.path.join(phases, name)
    end = time.time() + max_s
    while time.time() < end:
        if os.path.exists(failfile):
            raise RuntimeError(open(failfile).read().strip())
        if os.path.exists(p):
            return
        s.settimeout(0.15)
        try:
            chunk = s.recv(4096)
            if chunk:
                print(chunk.decode(errors="replace"), end="", flush=True)
        except socket.timeout:
            pass
    raise RuntimeError(f"timed out waiting for peer marker {name}")

run_cmd("afrihostseed", 30)
run_cmd("afrinet ip eth1 192.168.50.1 255.255.255.0", 20)
run_cmd("afrinet zone eth1 lan", 20)
run_cmd("afrilink profile eth0 primary starlink", 20)
run_cmd("afrilink dhcp eth0 v6pd", 20)
run_cmd("afrispot enable", 20)
run_cmd("afrispot selftest", 30)

# Pump until AfriLink WAN DHCPv4 + DHCPv6 IA_PD /56 establish
s.sendall(b"afrinet pump 25000\n")
p_end = time.time() + 25
while time.time() < p_end:
    if os.path.exists(failfile):
        s.sendall(b"\x03")
        raise RuntimeError(open(failfile).read().strip())
    if os.path.exists(os.path.join(phases, "wan_ready.ok")):
        s.sendall(b"\x03")
        break
    s.settimeout(0.15)
    try:
        ch = s.recv(4096)
        if ch:
            print(ch.decode(errors="replace"), end="", flush=True)
    except socket.timeout:
        pass
tail = drain_to(s, buf, sd.PROMPT, timeout=15)
print(tail.decode(errors="replace"), end="", flush=True)
if not os.path.exists(os.path.join(phases, "wan_ready.ok")):
    raise RuntimeError("AfriLink WAN DHCPv4 + DHCPv6 IA_PD did not establish")

run_cmd("afrispot ap TestSpot 52", 20)
run_cmd("afrispot ap TestSpot 6", 30)
run_cmd("afrinet forward on", 20)

# Start ring-3 afri-dhcpd + afri-httpd + afri-dns concurrently
s.sendall(b"afrispot serve\n")
acc = bytearray()
ready_end = time.time() + 45
while time.time() < ready_end:
    s.settimeout(max(0.1, ready_end - time.time()))
    ch = s.recv(4096)
    if not ch:
        break
    acc.extend(ch)
    print(ch.decode(errors="replace"), end="", flush=True)
    if b"[afri-dhcpd] listening udp:67" in acc and b"[afri-httpd] listening :80" in acc and b"[afri-dns] listening udp:53" in acc:
        break
if b"[afri-dhcpd] listening udp:67" not in acc:
    raise RuntimeError("afrispot serve daemons did not become ready")

mk("dhcp.go")
wait_marker("dhcp.done", 35)
mk("local_srv.go")
wait_marker("local_srv.done", 25)
mk("guest_vlan.go")
wait_marker("guest_vlan.done", 25)
mk("iot_offline.go")
wait_marker("iot_offline.done", 25)

s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(tail.decode(errors="replace"), end="", flush=True)
run_cmd("desk cloud status", 20)

# Allowlist IoT target and verify selective WAN pass while blocking LAN/Guest
run_cmd("afrispot iot-allow 93.184.216.34/32:443", 20)
s.sendall(b"afrispot run\n")
acc2 = bytearray()
ready2_end = time.time() + 30
while time.time() < ready2_end:
    s.settimeout(max(0.1, ready2_end - time.time()))
    ch = s.recv(4096)
    if not ch:
        break
    acc2.extend(ch)
    print(ch.decode(errors="replace"), end="", flush=True)
    if b"[afri-dhcpd] listening udp:67" in acc2:
        break
mk("iot_allow.go")
wait_marker("iot_allow.done", 25)
s.sendall(b"\x03")
tail = drain_to(s, buf, sd.PROMPT, timeout=30)
print(tail.decode(errors="replace"), end="", flush=True)
run_cmd("desk cloud status", 20)

run_cmd("report 10.0.2.2:7700", 30)
run_cmd("afrispot disable", 20)
run_cmd("afrispot status", 20)
with open(donefile, "w") as f:
    f.write("done\n")
s.close()
PYDRV

kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null
kill "$PEER_PID" 2> /dev/null; wait "$PEER_PID" 2> /dev/null
PEER_RC=$?

echo "  --- boot 2: afrihostseed refused without test-grants ---"
qemu-system-aarch64 -M virt -m 256M -display none \
    -serial "tcp:127.0.0.1:6374,server,nowait" -qmp "tcp:127.0.0.1:6375,server,nowait" &
QPID=$!
timeout 90 $PY -u scripts/lib/cell-keys.py 6374 6375 "$W" "afrihostseed" > "$W/boot2.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- boot 3: wifi-sim WPA2-CCMP AP 4-way handshake + drbg::wipe selftest ---"
PC_EFI="$SIM_EFI" PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none \
    -fw_cfg name=opt/afrisovera/test-grants,string=1 \
    -netdev user,id=n0 -device e1000e,netdev=n0 \
    -serial "tcp:127.0.0.1:6376,server,nowait" -qmp "tcp:127.0.0.1:6377,server,nowait" &
QPID=$!
timeout 120 $PY -u scripts/lib/cell-keys.py 6376 6377 "$W" "afrispot selftest" > "$W/boot3.log" 2>&1
kill "$QPID" 2> /dev/null; wait "$QPID" 2> /dev/null

echo "  --- peer output (rc=$PEER_RC) ---"
sed 's/^/  | /' "$PEERLOG" | tail -30

fail=0
grade1 "$W/boot1.log" "$PEERLOG" "$PHASES/report.txt" || fail=1
grade2 "$W/boot2.log" "$W/boot3.log" || fail=1

rm -f "$IMG"
if [ "$fail" -eq 0 ]; then
    rm -rf "$W"
    echo "PC AFRISPOT TEST PASSED"
    exit 0
fi
echo "  failures kept logs in $W"
echo "PC AFRISPOT TEST FAILED"
exit 1
