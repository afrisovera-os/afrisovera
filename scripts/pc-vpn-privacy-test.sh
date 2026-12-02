#!/usr/bin/env bash
# pc-vpn-privacy: Wave 17-E verification for AfriVPN (Noise-UDP, SOCKS5, HTTP CONNECT),
# hard leak kill-switch (including fallback DNS block), report redaction, AfriMask (IP/TCP/HTTP/MAC),
# and opt-in AfriFind (Ed25519 lock/unlock/anti-replay/wipe + desktop shield).
#
#   scripts/pc-vpn-privacy-test.sh              # selftest + live QEMU/pcap E2E suite
#   scripts/pc-vpn-privacy-test.sh --selftest   # crypto & grader negative-control selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
PY="${PY:-python3}"

clean() { tr -d '\r' < "$1" | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^[[:space:]]*//'; }

# Host Python crypto + pcap verification self-contained (zero third-party pip packages required).
host_crypto_selftest() {
$PY - << 'PYEOF'
import hashlib, hmac, struct

# RFC 7748 X25519
P25519 = (1 << 255) - 19
def _clamp(k):
    b = bytearray(k)
    b[0] &= 248; b[31] &= 127; b[31] |= 64
    return int.from_bytes(b, "little")

def x25519(k_bytes, u_bytes):
    k = _clamp(k_bytes)
    u = int.from_bytes(u_bytes, "little") & ((1 << 255) - 1)
    x1 = u
    x2, z2, x3, z3 = 1, 0, u, 1
    swap = 0
    for t in range(254, -1, -1):
        kt = (k >> t) & 1
        swap ^= kt
        if swap:
            x2, x3 = x3, x2
            z2, z3 = z3, z2
        swap = kt
        A = (x2 + z2) % P25519; AA = (A * A) % P25519
        B = (x2 - z2) % P25519; BB = (B * B) % P25519
        E = (AA - BB) % P25519
        C = (x3 + z3) % P25519; D = (x3 - z3) % P25519
        DA = (D * A) % P25519; CB = (C * B) % P25519
        x3 = pow(DA + CB, 2, P25519)
        z3 = (x1 * pow(DA - CB, 2, P25519)) % P25519
        x2 = (AA * BB) % P25519
        z2 = (E * (AA + 121665 * E)) % P25519
    if swap:
        x2, x3 = x3, x2; z2, z3 = z3, z2
    return ((x2 * pow(z2, P25519 - 2, P25519)) % P25519).to_bytes(32, "little")

# RFC 7748 Section 6.1 vector
a = bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
expect = bytes.fromhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
assert x25519(a, b"\x09" + b"\x00" * 31) == expect, "X25519 KAT mismatch"

# RFC 8439 ChaCha20-Poly1305
def _rotl32(v, c): return ((v << c) & 0xFFFFFFFF) | (v >> (32 - c))
def _qr(x, a, b, c, d):
    x[a] = (x[a] + x[b]) & 0xFFFFFFFF; x[d] = _rotl32(x[d] ^ x[a], 16)
    x[c] = (x[c] + x[d]) & 0xFFFFFFFF; x[b] = _rotl32(x[b] ^ x[c], 12)
    x[a] = (x[a] + x[b]) & 0xFFFFFFFF; x[d] = _rotl32(x[d] ^ x[a], 8)
    x[c] = (x[c] + x[d]) & 0xFFFFFFFF; x[b] = _rotl32(x[b] ^ x[c], 7)

def chacha20_block(key, counter, nonce):
    st = list(struct.unpack("<4I8I1I3I", b"expand 32-byte k" + key + struct.pack("<I", counter) + nonce))
    w = st[:]
    for _ in range(10):
        _qr(w, 0, 4, 8, 12); _qr(w, 1, 5, 9, 13); _qr(w, 2, 6, 10, 14); _qr(w, 3, 7, 11, 15)
        _qr(w, 0, 5, 10, 15); _qr(w, 1, 6, 11, 12); _qr(w, 2, 7, 8, 13); _qr(w, 3, 4, 9, 14)
    return struct.pack("<16I", *[(w[i] + st[i]) & 0xFFFFFFFF for i in range(16)])

def chacha20_xor(key, counter, nonce, data):
    out = bytearray()
    for off in range(0, len(data), 64):
        ks = chacha20_block(key, counter + (off // 64), nonce)
        chunk = data[off:off + 64]
        out.extend(bytes(a ^ b for a, b in zip(chunk, ks)))
    return bytes(out)

def poly1305_mac(msg, key):
    r = int.from_bytes(key[:16], "little") & 0x0ffffffc0ffffffc0ffffffc0fffffff
    s = int.from_bytes(key[16:32], "little")
    p = (1 << 130) - 5
    acc = 0
    for i in range(0, len(msg), 16):
        blk = msg[i:i + 16]
        n = int.from_bytes(blk + b"\x01", "little")
        acc = ((acc + n) * r) % p
    return ((acc + s) & ((1 << 128) - 1)).to_bytes(16, "little")

def _pad16(x):
    r = len(x) % 16
    return b"" if r == 0 else b"\x00" * (16 - r)

def aead_seal(key, n_u64, aad, pt):
    nonce = b"\x00\x00\x00\x00" + struct.pack("<Q", n_u64)
    otk = chacha20_block(key, 0, nonce)[:32]
    ct = chacha20_xor(key, 1, nonce, pt)
    mac_in = aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))
    return ct + poly1305_mac(mac_in, otk)

def aead_open(key, n_u64, aad, ct_tag):
    if len(ct_tag) < 16: return None
    nonce = b"\x00\x00\x00\x00" + struct.pack("<Q", n_u64)
    otk = chacha20_block(key, 0, nonce)[:32]
    ct, tag = ct_tag[:-16], ct_tag[-16:]
    mac_in = aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))
    if not hmac.compare_digest(poly1305_mac(mac_in, otk), tag):
        return None
    return chacha20_xor(key, 1, nonce, ct)

ct0 = aead_seal(b"\x80" * 32, 0, b"aad", b"hello")
assert aead_open(b"\x80" * 32, 0, b"aad", ct0) == b"hello"
assert aead_open(b"\x80" * 32, 0, b"bad", ct0) is None

# RFC 8032 Ed25519 sign + verify self-check against RFC 8032 Test Vector 1
Q = (1 << 255) - 19
L = (1 << 252) + 27742317777372353535851937790883648493
D = (-121665 * pow(121666, Q - 2, Q)) % Q
I_CONST = pow(2, (Q - 1) // 4, Q)
def _xrecover(y):
    xx = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q)
    x = pow(xx, (Q + 3) // 8, Q)
    if (x * x - xx) % Q != 0: x = (x * I_CONST) % Q
    if x % 2 != 0: x = Q - x
    return x
By = (4 * pow(5, Q - 2, Q)) % Q
Bx = _xrecover(By)
B_PT = (Bx % Q, By % Q, 1, (Bx * By) % Q)
def _ed_add(p, q):
    x1, y1, z1, t1 = p; x2, y2, z2, t2 = q
    a = ((y1 - x1) * (y2 - x2)) % Q; b = ((y1 + x1) * (y2 + x2)) % Q
    c = (2 * t1 * t2 * D) % Q; d = (2 * z1 * z2) % Q
    e = (b - a) % Q; f = (d - c) % Q; g = (d + c) % Q; h = (b + a) % Q
    return ((e * f) % Q, (g * h) % Q, (f * g) % Q, (e * h) % Q)
def _ed_mul(p, e):
    r = (0, 1, 1, 0)
    cur = p
    while e > 0:
        if e & 1: r = _ed_add(r, cur)
        cur = _ed_add(cur, cur)
        e >>= 1
    return r
def _ed_enc(p):
    x, y, z, _ = p
    zi = pow(z, Q - 2, Q)
    x = (x * zi) % Q; y = (y * zi) % Q
    b = bytearray(y.to_bytes(32, "little"))
    b[31] |= (x & 1) << 7
    return bytes(b)
def ed25519_keypair(seed):
    h = hashlib.sha512(seed).digest()
    a = bytearray(h[:32]); a[0] &= 248; a[31] &= 63; a[31] |= 64
    s = int.from_bytes(a, "little")
    return _ed_enc(_ed_mul(B_PT, s)), (s, h[32:])
def ed25519_sign(seed, msg):
    pk, (s, prefix) = ed25519_keypair(seed)
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % L
    R = _ed_enc(_ed_mul(B_PT, r))
    k = int.from_bytes(hashlib.sha512(R + pk + msg).digest(), "little") % L
    S = (r + k * s) % L
    return R + S.to_bytes(32, "little")

t1_seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
t1_pk, _ = ed25519_keypair(t1_seed)
assert t1_pk.hex() == "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
assert ed25519_sign(t1_seed, b"").hex() == "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
print("  host crypto KAT (X25519 + ChaCha20Poly1305 + Ed25519): PASS")
PYEOF
}

grade() { # grade <boot_log>
    local fail=0 S
    _f() { echo "  FAIL: $1"; fail=1; }
    [ -r "$1" ] || { echo "  FAIL: missing log"; return 1; }
    S="$(clean "$1")"

    grep -aqE 'KERNEL PANIC|panicked|^\[pc\] (EXCEPTION|PANIC)' <<< "$S" && _f "the kernel panicked"
    grep -aqE '^\[privacy\] mask=off resolved=off ttl=64 df=false ' <<< "$S" \
        || _f "boot default AfriMask is not off"
    grep -aqE '^\[afrifind\] enrolled=false locked=false nonce=0 ' <<< "$S" \
        || _f "boot default AfriFind is not off"
    grep -aqE '^\[afrivpn\] up=false ' <<< "$S" \
        || _f "boot default AfriVPN is not down"

    grep -aqE '^\[afrivpn\] selftest: 5/5 PASS$' <<< "$S" || _f "afrivpn selftest failed"
    grep -aqE '^\[privacy\] selftest: PASS$' <<< "$S" || _f "privacy selftest failed"
    grep -aqE '^\[afrifind\] selftest: 4/4 PASS$' <<< "$S" || _f "afrifind selftest failed"

    grep -aqE '^\[afrivpn\] up proto=noise-udp ' <<< "$S" || _f "noise-udp tunnel did not come up"
    grep -aqE '^HOST_NOISE_HTTP_OK$' <<< "$S" || _f "noise-udp HTTP tunnel check failed"
    grep -aqE '^HOST_NOISE_REPLAY_FORGED_OK$' <<< "$S" || _f "noise-udp forged/replay survival failed"
    grep -aqE '^HOST_NOISE_PCAP_CLEAN$' <<< "$S" || _f "noise-udp WAN pcap check failed"

    grep -aqE '^\[afrivpn\] down \(secrets zeroized\)$' <<< "$S" || _f "vpn down did not zeroize"
    grep -aqE '^\[afrivpn\] up=false .* secret=unset .* blocked_leaks=[1-9][0-9]*$' <<< "$S" \
        || _f "killswitch did not count blocked leaks"
    grep -aqE '^HOST_KILLSWITCH_PCAP_ZERO_LEAKS$' <<< "$S" \
        || _f "killswitch leaked WAN or fallback DNS packet on pcap"
    grep -aqE '^HOST_REPORT_SECRET_MASKED_OK$' <<< "$S" \
        || _f "live report leaked unmasked secret or psk"

    grep -aqE '^\[afrivpn\] up proto=socks5 ' <<< "$S" || _f "socks5 tunnel did not come up"
    grep -aqE '^HOST_SOCKS5_NO_UDP_DNS$' <<< "$S" || _f "socks5 leaked UDP port 53 or failed HTTP/DNS"
    grep -aqE '^\[afrivpn\] up proto=http-connect ' <<< "$S" || _f "http-connect tunnel did not come up"
    grep -aqE '^HOST_HTTP_CONNECT_NO_UDP_DNS$' <<< "$S" || _f "http-connect leaked UDP port 53 or failed HTTP/DNS"

    grep -aqE '^HOST_MASK_WINDOWS_OK$' <<< "$S" || _f "AfriMask Windows TTL/DF/UA check failed"
    grep -aqE '^HOST_MASK_MACOS_OK$' <<< "$S" || _f "AfriMask macOS TTL/DF/IPID/UA check failed"
    grep -aqE '^\[privacy\] mac randomized=[0-9a-f][26ae]:' <<< "$S" || _f "AfriMask MAC randomization failed"
    grep -aqE '^HOST_MASK_MAC_RESET_OK$' <<< "$S" || _f "AfriMask MAC random/reset wire verification failed"

    grep -aqE '^\[desk\] cloud: afrivpn ' <<< "$S" || _f "Settings -> Cloud AfriVPN toggle failed"
    [ "$(grep -acE '^\[desk\] verify: 0 of 768 rows differ' <<< "$S")" -ge 2 ] \
        || _f "desk verify did not pass cleanly across AfriVPN and AfriFind"
    grep -aqE '^\[afrifind\] enrolled=true ' <<< "$S" || _f "afrifind enroll failed"
    grep -aqE '^\[afrifind\] enroll refused: ' <<< "$S" || _f "afrifind allowed re-enroll while locked"
    grep -aqE '^\[afrifind\] unlock refused: invalid signature$' <<< "$S" || _f "afrifind accepted invalid sig or missing reject"
    grep -aqE '^\[afrifind\] locked=false nonce=1$' <<< "$S" || _f "afrifind valid Ed25519 unlock failed"
    grep -aqE '^\[afrifind\] wipe=ok purged_vault=[0-9]+ locked=true nonce=2$' <<< "$S" || _f "afrifind wipe failed"
    grep -aqE '^HOST_AFRIFIND_REPLAY_AND_WIPE_OK$' <<< "$S" || _f "afrifind replay reject or wipe check failed"
    return "$fail"
}

GOOD_LOG='[privacy] mask=off resolved=off ttl=64 df=false zero_ipid=true mss=1460 custom_mac=false mac=52:54:00:12:34:56
[afrifind] enrolled=false locked=false nonce=0 fp=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
[afrivpn] up=false proto=noise-udp ep=0.0.0.0:0 tun=0.0.0.0 dns=0.0.0.0 killswitch=false allow_lan=false secret=unset peer_pub=unset tx=0 rx=0 blocked_leaks=0
[afrivpn] selftest: 5/5 PASS
[privacy] selftest: PASS
[afrifind] selftest: 4/4 PASS
[afrivpn] up proto=noise-udp ep=10.0.2.2:55180 tun=10.66.0.2 killswitch=true
HOST_NOISE_HTTP_OK
HOST_NOISE_REPLAY_FORGED_OK
HOST_NOISE_PCAP_CLEAN
[afrivpn] down (secrets zeroized)
[afrivpn] up=false proto=noise-udp ep=10.0.2.2:55180 tun=10.66.0.2 dns=10.66.0.1 killswitch=true allow_lan=false secret=unset peer_pub=set tx=4 rx=3 blocked_leaks=3
HOST_KILLSWITCH_PCAP_ZERO_LEAKS
HOST_REPORT_SECRET_MASKED_OK
[afrivpn] up proto=socks5 ep=10.0.2.2:55181 dns=10.0.2.2 killswitch=true
HOST_SOCKS5_NO_UDP_DNS
[afrivpn] up proto=http-connect ep=10.0.2.2:55182 dns=10.0.2.2 killswitch=true
HOST_HTTP_CONNECT_NO_UDP_DNS
HOST_MASK_WINDOWS_OK
HOST_MASK_MACOS_OK
[privacy] mac randomized=02:ab:cd:ef:12:34
HOST_MASK_MAC_RESET_OK
[desk] cloud: afrivpn on
[desk] verify: 0 of 768 rows differ after a full redraw (2 partial frame(s) drawn before it)
[afrifind] enrolled=true fp=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef nonce=0
[afrifind] enroll refused: already enrolled or locked
[afrifind] unlock refused: invalid signature
[afrifind] locked=false nonce=1
[desk] verify: 0 of 768 rows differ after a full redraw (3 partial frame(s) drawn before it)
[afrifind] wipe=ok purged_vault=0 locked=true nonce=2
HOST_AFRIFIND_REPLAY_AND_WIPE_OK'

selftest() {
    local D pass=0 bad=0
    host_crypto_selftest || return 1
    D="$(mktemp -d "$T/pc-vpn-selftest.XXXXXX")" || return 1
    arm() {
        local name="$1" exp="$2" got=red
        printf '%s\n' "$3" > "$D/b.log"
        if grade "$D/b.log" > /dev/null 2>&1; then got=green; fi
        if [ "$got" = "$exp" ]; then
            echo "    arm $name: $got (expected $exp) OK"
            pass=$((pass + 1))
        else
            echo "    arm $name: $got (expected $exp) FAIL"
            bad=$((bad + 1))
        fi
    }
    echo "  --- grader selftest (no QEMU) ---"
    arm "green" green "$GOOD_LOG"
    arm "panic" red "$GOOD_LOG"$'\n'"KERNEL PANIC at test"
    arm "mask-default-on" red "${GOOD_LOG/mask=off resolved=off/mask=windows resolved=windows}"
    arm "afrifind-default-on" red "${GOOD_LOG/enrolled=false locked=false/enrolled=true locked=true}"
    arm "noise-plaintext-leak" red "${GOOD_LOG/HOST_NOISE_PCAP_CLEAN/HOST_NOISE_PCAP_LEAK}"
    arm "noise-replay-accepted" red "${GOOD_LOG/HOST_NOISE_REPLAY_FORGED_OK/HOST_NOISE_REPLAY_FAIL}"
    arm "socks5-udp-dns-leak" red "${GOOD_LOG/HOST_SOCKS5_NO_UDP_DNS/HOST_SOCKS5_UDP53_SEEN}"
    arm "httpconnect-udp-dns-leak" red "${GOOD_LOG/HOST_HTTP_CONNECT_NO_UDP_DNS/HOST_HC_UDP53_SEEN}"
    arm "killswitch-wan-dns-leak" red "${GOOD_LOG/HOST_KILLSWITCH_PCAP_ZERO_LEAKS/HOST_KILLSWITCH_LEAKED}"
    arm "report-unmasked-secret" red "${GOOD_LOG/HOST_REPORT_SECRET_MASKED_OK/HOST_REPORT_LEAKED_SECRET}"
    arm "mask-win-ttl" red "${GOOD_LOG/HOST_MASK_WINDOWS_OK/HOST_MASK_WIN_TTL_BAD}"
    arm "mask-mac-ipid" red "${GOOD_LOG/HOST_MASK_MACOS_OK/HOST_MASK_MAC_IPID_NONZERO}"
    arm "afrifind-bad-sig" red "${GOOD_LOG/unlock refused: invalid signature/locked=false nonce=99}"
    arm "afrifind-replay" red "${GOOD_LOG/HOST_AFRIFIND_REPLAY_AND_WIPE_OK/HOST_AFRIFIND_REPLAY_ACCEPTED}"
    rm -rf "$D"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ]
}

echo "== pc-vpn-privacy: Wave 17-E AfriVPN + Kill-Switch + AfriMask + AfriFind =="
selftest || { echo "PC VPN PRIVACY TEST FAILED (selftest)"; exit 1; }
if [ "${1:-}" = "--selftest" ]; then
    echo "PC VPN PRIVACY SELFTEST ONLY; no QEMU run spent"
    exit 0
fi

BL="$(mktemp)"
cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi > "$BL" 2>&1
tail -2 "$BL"
export PC_EFI="${PC_EFI:-$PWD/target/x86_64-unknown-uefi/debug/mansa-pc.efi}"
if [ ! -r "$PC_EFI" ] || grep -q "^error" "$BL"; then
    grep -A14 "^error" "$BL" | head -90
    rm -f "$BL"
    echo "PC VPN PRIVACY TEST FAILED (harness: $PC_EFI was not built)"
    exit 1
fi
rm -f "$BL"

export AFRISH_BOOT_QUIET="${AFRISH_BOOT_QUIET:-40}"
chmod +x scripts/lib/pc-arch/qemu-system-aarch64 2> /dev/null || true
PATH="$PWD/scripts/lib/pc-arch:$PATH"
W="$(mktemp -d "$T/pc-vpn-privacy.XXXXXX")"
IMG="$W/disk.img"
PCAP="$W/wan.pcap"
printf 'boot-seed\n' > "$W/seed.txt"
$PY scripts/lib/mkvfs-big.py image "$IMG" --sectors 2048 seed.txt="$W/seed.txt" || {
    rm -rf "$W"; echo "PC VPN PRIVACY TEST FAILED (mkvfs-big)"; exit 1
}

PORT="${VPN_PORT_SERIAL:-6420}"
QPORT=$((PORT + 1))

# Host multi-protocol test suite + Noise_KK responder + SOCKS5 + HTTP CONNECT + Report/HTTP servers
trap 'kill "${QPID:-}" "${SPID:-}" 2> /dev/null || true' EXIT
$PY -u - "$W" > "$W/host.log" 2>&1 << 'PYSRV' &
import hashlib, hmac, os, socket, struct, sys, threading, time
OUT_DIR = sys.argv[1]

# Pick free ports cleanly
def free_port(kind=socket.SOCK_STREAM):
    s = socket.socket(socket.AF_INET, kind)
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p

# Standalone copy of RFC 7748 + 8439 + 8032 helpers (no pip deps)
P25519 = (1 << 255) - 19
def _clamp(k):
    b = bytearray(k); b[0] &= 248; b[31] &= 127; b[31] |= 64
    return int.from_bytes(b, "little")
def x25519(k_b, u_b):
    k = _clamp(k_b); u = int.from_bytes(u_b, "little") & ((1 << 255) - 1)
    x1, x2, z2, x3, z3, sw = u, 1, 0, u, 1, 0
    for t in range(254, -1, -1):
        kt = (k >> t) & 1; sw ^= kt
        if sw: x2, x3 = x3, x2; z2, z3 = z3, z2
        sw = kt
        A = (x2 + z2) % P25519; AA = (A * A) % P25519
        B = (x2 - z2) % P25519; BB = (B * B) % P25519
        E = (AA - BB) % P25519; C = (x3 + z3) % P25519; D = (x3 - z3) % P25519
        DA = (D * A) % P25519; CB = (C * B) % P25519
        x3 = pow(DA + CB, 2, P25519); z3 = (x1 * pow(DA - CB, 2, P25519)) % P25519
        x2 = (AA * BB) % P25519; z2 = (E * (AA + 121665 * E)) % P25519
    if sw: x2, x3 = x3, x2; z2, z3 = z3, z2
    return ((x2 * pow(z2, P25519 - 2, P25519)) % P25519).to_bytes(32, "little")
def x25519_pub(sk): return x25519(sk, b"\x09" + b"\x00" * 31)

def _rotl32(v, c): return ((v << c) & 0xFFFFFFFF) | (v >> (32 - c))
def _qr(x, a, b, c, d):
    x[a] = (x[a] + x[b]) & 0xFFFFFFFF; x[d] = _rotl32(x[d] ^ x[a], 16)
    x[c] = (x[c] + x[d]) & 0xFFFFFFFF; x[b] = _rotl32(x[b] ^ x[c], 12)
    x[a] = (x[a] + x[b]) & 0xFFFFFFFF; x[d] = _rotl32(x[d] ^ x[a], 8)
    x[c] = (x[c] + x[d]) & 0xFFFFFFFF; x[b] = _rotl32(x[b] ^ x[c], 7)
def chacha20_block(key, counter, nonce):
    st = list(struct.unpack("<4I8I1I3I", b"expand 32-byte k" + key + struct.pack("<I", counter) + nonce))
    w = st[:]
    for _ in range(10):
        _qr(w, 0, 4, 8, 12); _qr(w, 1, 5, 9, 13); _qr(w, 2, 6, 10, 14); _qr(w, 3, 7, 11, 15)
        _qr(w, 0, 5, 10, 15); _qr(w, 1, 6, 11, 12); _qr(w, 2, 7, 8, 13); _qr(w, 3, 4, 9, 14)
    return struct.pack("<16I", *[(w[i] + st[i]) & 0xFFFFFFFF for i in range(16)])
def chacha20_xor(key, counter, nonce, data):
    out = bytearray()
    for off in range(0, len(data), 64):
        ks = chacha20_block(key, counter + (off // 64), nonce)
        out.extend(bytes(a ^ b for a, b in zip(data[off:off + 64], ks)))
    return bytes(out)
def poly1305_mac(msg, key):
    r = int.from_bytes(key[:16], "little") & 0x0ffffffc0ffffffc0ffffffc0fffffff
    s = int.from_bytes(key[16:32], "little")
    p = (1 << 130) - 5; acc = 0
    for i in range(0, len(msg), 16):
        acc = ((acc + int.from_bytes(msg[i:i + 16] + b"\x01", "little")) * r) % p
    return ((acc + s) & ((1 << 128) - 1)).to_bytes(16, "little")
def _pad16(x): return b"" if len(x) % 16 == 0 else b"\x00" * (16 - (len(x) % 16))
def aead_seal(key, n_u64, aad, pt):
    nonce = b"\x00\x00\x00\x00" + struct.pack("<Q", n_u64)
    otk = chacha20_block(key, 0, nonce)[:32]
    ct = chacha20_xor(key, 1, nonce, pt)
    mac_in = aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))
    return ct + poly1305_mac(mac_in, otk)
def aead_open(key, n_u64, aad, ct_tag):
    if len(ct_tag) < 16: return None
    nonce = b"\x00\x00\x00\x00" + struct.pack("<Q", n_u64)
    otk = chacha20_block(key, 0, nonce)[:32]
    ct, tag = ct_tag[:-16], ct_tag[-16:]
    mac_in = aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))
    if not hmac.compare_digest(poly1305_mac(mac_in, otk), tag): return None
    return chacha20_xor(key, 1, nonce, ct)

def sha256(b): return hashlib.sha256(b).digest()
def hkdf2(ck, ikm):
    t = hmac.new(ck, ikm, hashlib.sha256).digest()
    o1 = hmac.new(t, b"\x01", hashlib.sha256).digest()
    o2 = hmac.new(t, o1 + b"\x02", hashlib.sha256).digest()
    return o1, o2

def inet_csum(data):
    if len(data) & 1: data += b"\x00"
    s = sum(int.from_bytes(data[i:i+2], "big") for i in range(0, len(data), 2))
    while s >> 16: s = (s & 0xFFFF) + (s >> 16)
    return (~s) & 0xFFFF

def mk_ipv4(src, dst, proto, payload):
    tot = 20 + len(payload)
    ip = bytearray(struct.pack(">BBHHHBBH4s4s", 0x45, 0, tot, 1, 0, 64, proto, 0, src, dst))
    struct.pack_into(">H", ip, 10, inet_csum(ip))
    return bytes(ip) + payload

def mk_udp_ip(src, dst, sport, dport, data):
    ulen = 8 + len(data)
    uh = bytearray(struct.pack(">HHHH", sport, dport, ulen, 0))
    pseudo = struct.pack(">4s4sBBH", src, dst, 0, 17, ulen)
    ck = inet_csum(pseudo + uh + data) or 0xFFFF
    struct.pack_into(">H", uh, 6, ck)
    return mk_ipv4(src, dst, 17, bytes(uh) + data)

def mk_tcp_ip(src, dst, sport, dport, seq, ack, flags, data=b""):
    th = bytearray(struct.pack(">HHIIHHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 0x5000 | flags, 32768, 0, 0))
    pseudo = struct.pack(">4s4sBBH", src, dst, 0, 6, len(th) + len(data))
    struct.pack_into(">H", th, 16, inet_csum(pseudo + th + data))
    return mk_ipv4(src, dst, 6, bytes(th) + data)

def dns_answer_a(query_bytes, ip4):
    # Minimal RFC 1035 single-question response
    rid = query_bytes[:2]
    qname_end = query_bytes.find(b"\x00", 12) + 5
    qsec = query_bytes[12:qname_end]
    hdr = rid + b"\x81\x80\x00\x01\x00\x01\x00\x00\x00\x00"
    ans = b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04" + ip4
    return hdr + qsec + ans

# 1. Shared HTTP Server on loopback
HTTP_PORT = free_port()
http_logs = []
def handle_http(conn):
    try:
        req = b""
        while b"\r\n\r\n" not in req and len(req) < 4096:
            c = conn.recv(1024)
            if not c: break
            req += c
        http_logs.append(req.decode(errors="replace"))
        with open(os.path.join(OUT_DIR, "http_logs.txt"), "w", encoding="utf-8") as fh:
            fh.write("\n===REQ===\n".join(http_logs))
        body = b"<html><body>AfriVPN_Proxy_Mask_OK</body></html>"
        conn.sendall(f"HTTP/1.1 200 OK\r\nContent-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode() + body)
    finally:
        conn.close()

http_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
http_srv.bind(("127.0.0.1", HTTP_PORT)); http_srv.listen(16)
threading.Thread(target=lambda: [threading.Thread(target=handle_http, args=(http_srv.accept()[0],), daemon=True).start() for _ in iter(int, 1)], daemon=True).start()

# 2. Report Receiver Server
REP_PORT = free_port()
report_bodies = []
def handle_rep(conn):
    try:
        chunks = []
        while True:
            d = conn.recv(4096)
            if not d: break
            chunks.append(d)
        report_bodies.append(b"".join(chunks))
        with open(os.path.join(OUT_DIR, "report_body.bin"), "wb") as rf:
            rf.write(b"\n---REP---\n".join(report_bodies))
    finally:
        conn.close()
rep_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
rep_srv.bind(("127.0.0.1", REP_PORT)); rep_srv.listen(4)
threading.Thread(target=lambda: [threading.Thread(target=handle_rep, args=(rep_srv.accept()[0],), daemon=True).start() for _ in iter(int, 1)], daemon=True).start()

# 3. DNS-over-TCP Responder + Proxy helper
def handle_dns_tcp_direct(data):
    if len(data) < 18: return b""
    qlen = int.from_bytes(data[:2], "big")
    resp = dns_answer_a(data[2:2+qlen], bytes([198, 51, 100, 77]))
    return len(resp).to_bytes(2, "big") + resp

def pipe_bidir(a, b, target_port=None):
    if target_port == 53:
        try:
            hdr = b.recv(2)
            if len(hdr) == 2:
                n = int.from_bytes(hdr, "big")
                body = b""
                while len(body) < n:
                    chunk = b.recv(n - len(body))
                    if not chunk: break
                    body += chunk
                b.sendall(handle_dns_tcp_direct(hdr + body))
        finally:
            b.close()
        return
    # Map 198.51.100.77 or 10.0.2.2 -> local HTTP_PORT on host
    try:
        up = socket.create_connection(("127.0.0.1", HTTP_PORT if target_port in (80, HTTP_PORT) else target_port), timeout=5)
    except Exception:
        b.close(); return
    def cp(s1, s2):
        try:
            while True:
                d = s1.recv(4096)
                if not d: break
                s2.sendall(d)
        except Exception:
            pass
        finally:
            try: s2.shutdown(socket.SHUT_WR)
            except Exception: pass
    t1 = threading.Thread(target=cp, args=(b, up), daemon=True)
    t2 = threading.Thread(target=cp, args=(up, b), daemon=True)
    t1.start(); t2.start(); t1.join(); t2.join()
    up.close(); b.close()

# 4. SOCKS5 Proxy Server
S5_PORT = free_port()
s5_conns = []
def handle_s5(c):
    try:
        g = c.recv(16)
        if len(g) < 3 or g[0] != 5: c.close(); return
        c.sendall(b"\x05\x00")
        req = c.recv(16)
        if len(req) < 10 or req[1] != 1 or req[3] != 1: c.close(); return
        dst_ip = ".".join(str(x) for x in req[4:8])
        dst_port = int.from_bytes(req[8:10], "big")
        s5_conns.append((dst_ip, dst_port))
        c.sendall(b"\x05\x00\x00\x01\x00\x00\x00\x00" + req[8:10])
        pipe_bidir(None, c, dst_port)
    except Exception:
        c.close()
s5_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s5_srv.bind(("127.0.0.1", S5_PORT)); s5_srv.listen(8)
threading.Thread(target=lambda: [threading.Thread(target=handle_s5, args=(s5_srv.accept()[0],), daemon=True).start() for _ in iter(int, 1)], daemon=True).start()

# 5. HTTP CONNECT Proxy Server
HC_PORT = free_port()
hc_conns = []
def handle_hc(c):
    try:
        buf = b""
        while b"\r\n\r\n" not in buf and len(buf) < 2048:
            d = c.recv(512)
            if not d: break
            buf += d
        line = buf.split(b"\r\n", 1)[0].decode(errors="replace")
        parts = line.split(" ")
        if parts[0] != "CONNECT": c.close(); return
        hp = parts[1].split(":")
        dst_port = int(hp[1])
        hc_conns.append((hp[0], dst_port))
        c.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        pipe_bidir(None, c, dst_port)
    except Exception:
        c.close()
hc_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
hc_srv.bind(("127.0.0.1", HC_PORT)); hc_srv.listen(8)
threading.Thread(target=lambda: [threading.Thread(target=handle_hc, args=(hc_srv.accept()[0],), daemon=True).start() for _ in iter(int, 1)], daemon=True).start()

# 6. Noise_KK UDP VPN Responder
VPN_PORT = free_port(socket.SOCK_DGRAM)
CLI_SK = bytes.fromhex("11" * 32)
SRV_SK = bytes.fromhex("22" * 32)
CLI_PK = x25519_pub(CLI_SK)
SRV_PK = x25519_pub(SRV_SK)
EPH_S = bytes.fromhex("44" * 32)

udp_srv = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp_srv.bind(("127.0.0.1", VPN_PORT))
vpn_stats = {"reqs": 0, "forged_sent": False}
def vpn_loop():
    tx_k = rx_k = None; tx_seq = 0; kid = 1
    srv_seq = 50000
    last_good_pkt = None
    while True:
        pkt, addr = udp_srv.recvfrom(4096)
        if len(pkt) < 28 or pkt[0] != 0xA7: continue
        mtype = pkt[1]; kid = int.from_bytes(pkt[2:4], "little"); cnt = int.from_bytes(pkt[4:12], "little")
        aad = pkt[:12]; body = pkt[12:]
        if mtype == 1: # MSG_INIT
            ck = b"Noise_KK_25519_ChaChaPoly_SHA256"
            h = sha256(sha256(sha256(ck + b"AFRIVPN1") + CLI_PK) + SRV_PK)
            re = body[:32]; h = sha256(h + re)
            ck, k = hkdf2(ck, x25519(SRV_SK, re))
            ck, k = hkdf2(ck, x25519(SRV_SK, CLI_PK))
            if aead_open(k, 0, h, body[32:]) is None: continue
            h = sha256(h + body[32:])
            ep = x25519_pub(EPH_S); h = sha256(h + ep)
            ck, k = hkdf2(ck, x25519(EPH_S, re))
            ck, k = hkdf2(ck, x25519(EPH_S, CLI_PK))
            ct = aead_seal(k, 0, h, b"")
            k_i2r, k_r2i = hkdf2(ck, b"")
            rx_k, tx_k = k_i2r, k_r2i; tx_seq = 0
            resp_hdr = struct.pack("<BBHQ", 0xA7, 2, kid, 0)
            udp_srv.sendto(resp_hdr + ep + ct, addr)
        elif mtype == 4 and tx_k is not None:
            inner = aead_open(rx_k, cnt, aad, body)
            if inner is None or len(inner) < 20: continue
            src, dst, proto = inner[12:16], inner[16:20], inner[9]
            def send_tun(inner_reply):
                nonlocal tx_seq, last_good_pkt
                ohdr = struct.pack("<BBHQ", 0xA7, 4, kid, tx_seq)
                wire = ohdr + aead_seal(tx_k, tx_seq, ohdr, inner_reply)
                tx_seq += 1
                if last_good_pkt is None: last_good_pkt = wire
                udp_srv.sendto(wire, addr)
            if proto == 17 and len(inner) >= 28:
                sport, dport = struct.unpack(">HH", inner[20:24])
                if dport == 53:
                    ans = dns_answer_a(inner[28:], bytes([198, 51, 100, 88]))
                    send_tun(mk_udp_ip(dst, src, 53, sport, ans))
            elif proto == 6 and len(inner) >= 40:
                sport, dport, seq, ack = struct.unpack(">HHII", inner[20:32])
                doff = (inner[32] >> 4) * 4
                flags = inner[33]
                payload = inner[20 + doff:]
                if flags & 0x02: # SYN
                    send_tun(mk_tcp_ip(dst, src, dport, sport, srv_seq, seq + 1, 0x12))
                elif payload:
                    vpn_stats["reqs"] += 1
                    # Before answering req 1, inject forged bad-tag + duplicate counter=0 packet
                    if not vpn_stats["forged_sent"] and last_good_pkt is not None:
                        vpn_stats["forged_sent"] = True
                        bad = bytearray(last_good_pkt); bad[-1] ^= 0xFF
                        udp_srv.sendto(bytes(bad), addr)
                        udp_srv.sendto(last_good_pkt, addr)
                    body_http = b"<html>AfriVPN_Noise_Tunnel_OK</html>"
                    hresp = f"HTTP/1.1 200 OK\r\nContent-Length: {len(body_http)}\r\nConnection: close\r\n\r\n".encode() + body_http
                    send_tun(mk_tcp_ip(dst, src, dport, sport, srv_seq + 1, seq + len(payload), 0x18, hresp))
                    send_tun(mk_tcp_ip(dst, src, dport, sport, srv_seq + 1 + len(hresp), seq + len(payload), 0x11))
                    srv_seq += 100
                elif flags & 0x01: # FIN
                    send_tun(mk_tcp_ip(dst, src, dport, sport, srv_seq, seq + 1, 0x10))

threading.Thread(target=vpn_loop, daemon=True).start()
print(f"PORTS {HTTP_PORT} {REP_PORT} {S5_PORT} {HC_PORT} {VPN_PORT}", flush=True)
while True: time.sleep(1)
PYSRV
SPID=$!
for _ in $(seq 100); do grep -q "^PORTS " "$W/host.log" 2> /dev/null && break; sleep 0.1; done
PORTS_LINE="$(grep -m1 "^PORTS " "$W/host.log" || true)"
if [ -z "$PORTS_LINE" ]; then
    cat "$W/host.log" || true
    echo "PC VPN PRIVACY TEST FAILED (host servers did not print PORTS)"
    exit 1
fi
read -r _tag HTTP_PORT REP_PORT S5_PORT HC_PORT VPN_PORT <<< "$PORTS_LINE"

PC_CPU=max qemu-system-aarch64 -M virt -m 256M -display none -vga none -device VGA,xres=1024,yres=768 \
    -drive "file=$IMG,if=none,format=raw,id=d0" -device virtio-blk-device,drive=d0 \
    -netdev "user,id=n0" -device "e1000,netdev=n0" -object "filter-dump,id=fd0,netdev=n0,file=$PCAP" \
    -serial "tcp:127.0.0.1:$PORT,server,nowait" -qmp "tcp:127.0.0.1:$QPORT,server,nowait" &
QPID=$!

$PY -u - "$PORT" "$PCAP" "$HTTP_PORT" "$REP_PORT" "$S5_PORT" "$HC_PORT" "$VPN_PORT" "$W" > "$W/boot.log" 2>&1 << 'PYCLIENT'
import hashlib, os, re, socket, struct, sys, time

port = int(sys.argv[1])
pcap_path = sys.argv[2]
HTTP_PORT, REP_PORT, S5_PORT, HC_PORT, VPN_PORT = [int(x) for x in sys.argv[3:8]]
WORK_DIR = sys.argv[8]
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

# Ed25519 pure Python signer
Q = (1 << 255) - 19
L = (1 << 252) + 27742317777372353535851937790883648493
D = (-121665 * pow(121666, Q - 2, Q)) % Q
I_CONST = pow(2, (Q - 1) // 4, Q)
def _xrecover(y):
    xx = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q)
    x = pow(xx, (Q + 3) // 8, Q)
    if (x * x - xx) % Q != 0: x = (x * I_CONST) % Q
    if x % 2 != 0: x = Q - x
    return x
By = (4 * pow(5, Q - 2, Q)) % Q; Bx = _xrecover(By)
B_PT = (Bx % Q, By % Q, 1, (Bx * By) % Q)
def _ed_add(p, q):
    x1, y1, z1, t1 = p; x2, y2, z2, t2 = q
    a = ((y1 - x1) * (y2 - x2)) % Q; b = ((y1 + x1) * (y2 + x2)) % Q
    c = (2 * t1 * t2 * D) % Q; d = (2 * z1 * z2) % Q
    e = (b - a) % Q; f = (d - c) % Q; g = (d + c) % Q; h = (b + a) % Q
    return ((e * f) % Q, (g * h) % Q, (f * g) % Q, (e * h) % Q)
def _ed_mul(p, e):
    r = (0, 1, 1, 0); cur = p
    while e > 0:
        if e & 1: r = _ed_add(r, cur)
        cur = _ed_add(cur, cur); e >>= 1
    return r
def _ed_enc(p):
    x, y, z, _ = p; zi = pow(z, Q - 2, Q)
    x = (x * zi) % Q; y = (y * zi) % Q
    b = bytearray(y.to_bytes(32, "little")); b[31] |= (x & 1) << 7
    return bytes(b)
def ed_key(seed):
    h = hashlib.sha512(seed).digest()
    a = bytearray(h[:32]); a[0] &= 248; a[31] &= 63; a[31] |= 64
    return _ed_enc(_ed_mul(B_PT, int.from_bytes(a, "little"))), int.from_bytes(a, "little"), h[32:]
def ed_sign(seed, msg):
    pk, s, prefix = ed_key(seed)
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % L
    R = _ed_enc(_ed_mul(B_PT, r))
    k = int.from_bytes(hashlib.sha512(R + pk + msg).digest(), "little") % L
    return R + ((r + k * s) % L).to_bytes(32, "little")

def parse_pcap_frames():
    data = open(pcap_path, "rb").read()
    pos = 24; out = []
    while pos + 16 <= len(data):
        _, _, incl_len, _ = struct.unpack("<IIII", data[pos:pos + 16])
        pos += 16
        out.append(data[pos:pos + incl_len])
        pos += incl_len
    return out

s = connect(port); buf = bytearray()
def read_until(needle, timeout=60):
    dl = time.time() + timeout
    while needle not in buf:
        left = dl - time.time()
        if left <= 0:
            sys.stdout.buffer.write(buf)
            raise TimeoutError(f"timeout waiting for {needle!r}")
        s.settimeout(min(left, 2.0))
        try:
            c = s.recv(4096)
            if not c: break
            buf.extend(c)
        except socket.timeout: pass
    idx = buf.find(needle)
    if idx < 0: out = bytes(buf); buf.clear(); return out
    out = bytes(buf[:idx + len(needle)]); del buf[:idx + len(needle)]; return out

def cmd(c, wait_p=True):
    s.sendall((c + "\n").encode())
    if wait_p:
        res = read_until(PROMPT)
        sys.stdout.buffer.write(res); sys.stdout.buffer.flush()
        return res
    return b""

# Compute pubkeys matching host Noise_KK responder
P25519 = (1 << 255) - 19
def _cl(k):
    b = bytearray(k); b[0] &= 248; b[31] &= 127; b[31] |= 64
    return int.from_bytes(b, "little")
def _x25519_pub(sk):
    k = _cl(sk); x1 = 9; x2, z2, x3, z3, sw = 1, 0, 9, 1, 0
    for t in range(254, -1, -1):
        kt = (k >> t) & 1; sw ^= kt
        if sw: x2, x3 = x3, x2; z2, z3 = z3, z2
        sw = kt
        A = (x2+z2)%P25519; AA = (A*A)%P25519; B = (x2-z2)%P25519; BB = (B*B)%P25519
        E = (AA-BB)%P25519; C = (x3+z3)%P25519; D = (x3-z3)%P25519
        DA = (D*A)%P25519; CB = (C*B)%P25519
        x3 = pow(DA+CB, 2, P25519); z3 = (x1*pow(DA-CB, 2, P25519))%P25519
        x2 = (AA*BB)%P25519; z2 = (E*(AA+121665*E))%P25519
    if sw: x2, x3 = x3, x2; z2, z3 = z3, z2
    return ((x2 * pow(z2, P25519 - 2, P25519)) % P25519).to_bytes(32, "little")

CLI_SK_HEX = "11" * 32
SRV_PK_HEX = _x25519_pub(bytes.fromhex("22" * 32)).hex()

sys.stdout.buffer.write(read_until(PROMPT, timeout=90))

# 1. Boot defaults & module selftests
for c in ["privacy status", "afrifind status", "vpn status", "vpn selftest", "privacy selftest", "afrifind selftest"]:
    cmd(c)

# 2. Noise-UDP tunnel + DNS + HTTP + forged/replay check
for c in [
    "vpn set proto noise-udp",
    f"vpn set endpoint 10.0.2.2:{VPN_PORT}",
    "vpn set tun_ip 10.66.0.2",
    "vpn set dns_ip 10.66.0.1",
    f"vpn set peer_pub {SRV_PK_HEX}",
    f"vpn set secret {CLI_SK_HEX}",
    "vpn set killswitch on",
    "vpn up",
]:
    cmd(c)
def emit(tag):
    print(f"\n{tag}", flush=True)

o1 = cmd("dira text http://vpn.test:8080/one")
o2 = cmd("dira text http://vpn.test:8080/two")
f_vpn = parse_pcap_frames()
plain_leaks = [f for f in f_vpn if b"AfriVPN_Noise_Tunnel_OK" in f or b"GET /one" in f or b"GET /two" in f]
enc_pkts = [f for f in f_vpn if len(f) >= 42 + 28 and f[23] == 17 and struct.unpack(">H", f[36:38])[0] == VPN_PORT and f[42] == 0xA7]
if b"AfriVPN_Noise_Tunnel_OK" in o1: emit("HOST_NOISE_HTTP_OK")
if b"AfriVPN_Noise_Tunnel_OK" in o2: emit("HOST_NOISE_REPLAY_FORGED_OK")
if not plain_leaks and len(enc_pkts) >= 2: emit("HOST_NOISE_PCAP_CLEAN")

# 3. Kill-switch hard block + secret zeroization + report masking
n_pre_ks = len(parse_pcap_frames())
cmd("vpn down")
cmd("vpn set killswitch on")
cmd("dira text http://ks-leak.test:80/")
cmd("vpn status")
f_ks = parse_pcap_frames()[n_pre_ks:]
ks_leaks = [
    f for f in f_ks
    if (len(f) >= 34 and f[12:14] == b"\x08\x00" and (f[23] == 17 and struct.unpack(">H", f[36:38])[0] == 53 or (f[23] == 6 and (f[47] & 0x02) != 0)))
]
if not ks_leaks: emit("HOST_KILLSWITCH_PCAP_ZERO_LEAKS")
cmd("vpn set killswitch off")
cmd(f"vpn set psk deadbeefcafebabedeadbeefcafebabedeadbeefcafebabedeadbeefcafebabe")
rep_out = cmd(f"report 10.0.2.2:{REP_PORT}")
time.sleep(0.5)
rep_path = os.path.join(WORK_DIR, "report_body.bin")
rep_bytes = open(rep_path, "rb").read() if os.path.exists(rep_path) else b""
if rep_bytes and b"deadbeefcafebabe" not in rep_bytes and b"1111111111111111" not in rep_bytes:
    emit("HOST_REPORT_SECRET_MASKED_OK")

# 4. SOCKS5 & HTTP CONNECT tunnels (zero UDP:53)
for proto, pport, marker in [("socks5", S5_PORT, "HOST_SOCKS5_NO_UDP_DNS"), ("http-connect", HC_PORT, "HOST_HTTP_CONNECT_NO_UDP_DNS")]:
    n_mark = len(parse_pcap_frames())
    for c in [
        f"vpn set proto {proto}",
        f"vpn set endpoint 10.0.2.2:{pport}",
        "vpn set dns_ip 10.0.2.2",
        "vpn set killswitch on",
        "vpn up",
    ]:
        cmd(c)
    resp = cmd(f"dira text http://{proto}.test:{HTTP_PORT}/{proto}")
    f_px = parse_pcap_frames()[n_mark:]
    udp53 = [f for f in f_px if len(f) >= 42 and f[12:14] == b"\x08\x00" and f[23] == 17 and struct.unpack(">H", f[36:38])[0] == 53]
    if b"AfriVPN_Proxy_Mask_OK" in resp and not udp53:
        emit(marker)
    cmd("vpn down")

cmd("vpn killswitch off")

# 5. AfriMask: Windows (TTL=128, DF=1), macOS (TTL=64, DF=1, IPID=0), MAC random/reset
n_w = len(parse_pcap_frames())
cmd("privacy mask windows")
cmd(f"dira text http://10.0.2.2:{HTTP_PORT}/mask_win")
f_w = parse_pcap_frames()[n_w:]
win_syn = [f for f in f_w if len(f) >= 54 and f[12:14] == b"\x08\x00" and f[23] == 6 and struct.unpack(">H", f[36:38])[0] == HTTP_PORT and (f[47] & 0x02)]
win_ttl_ok = any(f[22] == 128 and (f[20] & 0x40) != 0 for f in win_syn)

n_m = len(parse_pcap_frames())
cmd("privacy mask macos")
cmd(f"dira text http://10.0.2.2:{HTTP_PORT}/mask_mac")
f_m = parse_pcap_frames()[n_m:]
mac_syn = [f for f in f_m if len(f) >= 54 and f[12:14] == b"\x08\x00" and f[23] == 6 and struct.unpack(">H", f[36:38])[0] == HTTP_PORT and (f[47] & 0x02)]
mac_ttl_ok = any(f[22] == 64 and (f[20] & 0x40) != 0 and f[18:20] == b"\x00\x00" for f in mac_syn)
http_log_path = os.path.join(WORK_DIR, "http_logs.txt")
hlog = open(http_log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(http_log_path) else ""
reqs = hlog.split("\n===REQ===\n")
win_ua_ok = any("/mask_win" in r and "Windows NT 10.0" in r and 'Sec-CH-UA-Platform: "Windows"' in r for r in reqs)
mac_ua_ok = any("/mask_mac" in r and "Macintosh; Intel Mac OS X" in r and "Sec-CH-UA" not in r for r in reqs)
if win_ttl_ok and win_ua_ok: emit("HOST_MASK_WINDOWS_OK")
if mac_ttl_ok and mac_ua_ok: emit("HOST_MASK_MACOS_OK")

st_before = cmd("privacy status").decode(errors="replace")
m_fac = re.search(r"mac=([0-9a-f:]{17})", st_before)
fac_mac = m_fac.group(1) if m_fac else ""
cmd("privacy mac random")
st_rand = cmd("privacy status").decode(errors="replace")
m_rand = re.search(r"mac=([0-9a-f:]{17})", st_rand)
rand_mac = m_rand.group(1) if m_rand else ""
cmd("privacy mac reset")
st_after = cmd("privacy status").decode(errors="replace")
if fac_mac and rand_mac and rand_mac != fac_mac and (int(rand_mac[:2], 16) & 0x03) == 0x02 and f"mac={fac_mac}" in st_after:
    emit("HOST_MASK_MAC_RESET_OK")

# 6. Desktop Cloud -> AfriVPN switch + AfriFind lock/Ed25519 unlock/replay/wipe
cmd("gui")
cmd("desk open settings")
cmd("desk cloud open")
probe = cmd("desk cloud probe").decode(errors="replace")
m = re.search(r"back (-?\d+) (-?\d+) (\d+) (\d+)", probe)
if m:
    bx, by = int(m.group(1)), int(m.group(2))
    cmd(f"desk tap {bx + 42} {by + 33}")
    cmd(f"desk tap {bx + 54} {by + 130}")
    cmd("desk verify")
    cmd("desk cloud close")

seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
pk_hex = ed_key(seed)[0].hex()
cmd("tasks add AfriFindTestTask")
enr = cmd(f"afrifind enroll {pk_hex}").decode(errors="replace")
fp_m = re.search(r"fp=([0-9a-f]{64})", enr)
fp_s = fp_m.group(1) if fp_m else ""
cmd("afrifind lock")
cmd("desk verify")
cmd(f"afrifind enroll {'33' * 32}")
cmd("afrifind unlock " + ("00" * 64))
sig_u = ed_sign(seed, f"AFRIFIND-UNLOCK:{fp_s}:0".encode()).hex()
cmd(f"afrifind unlock {sig_u}")
replay_out = cmd(f"afrifind unlock {sig_u}").decode(errors="replace")
sig_w = ed_sign(seed, f"AFRIFIND-WIPE:{fp_s}:1".encode()).hex()
wipe_out = cmd(f"afrifind wipe {sig_w}").decode(errors="replace")
ls_after = cmd("ls").decode(errors="replace")
if "refused" in replay_out and "wipe=ok" in wipe_out and "tasks.txt" not in ls_after:
    emit("HOST_AFRIFIND_REPLAY_AND_WIPE_OK")

s.close()
PYCLIENT
rc=$?
kill "$QPID" "$SPID" 2> /dev/null
wait "$QPID" "$SPID" 2> /dev/null
cat "$W/boot.log"

if grade "$W/boot.log"; then
    rm -rf "$W"
    echo "PC VPN PRIVACY TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
echo "PC VPN PRIVACY TEST FAILED"
exit 1
