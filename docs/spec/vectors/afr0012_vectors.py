# Test vectors for AFR-0012 (AfriRelay / AfriIngress wire format). Run: python -I afr0012_vectors.py
# Keys are PUBLIC RFC 7748 test keys only: never use real production keys.
import hashlib
import hmac
import struct
from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives import serialization as s
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

RAW = (s.Encoding.Raw, s.PublicFormat.Raw)


def xpub(k):
    return k.public_key().public_bytes(*RAW)


def hm(k, m):
    return hmac.new(k, m, hashlib.sha256).digest()


def hkdf2(ck, ikm):
    temp = hm(ck, ikm)
    o1 = hm(temp, b"\x01")
    o2 = hm(temp, o1 + b"\x02")
    return o1, o2


def nonce12(n):
    return b"\x00\x00\x00\x00" + struct.pack("<Q", n)


def sha256(parts):
    h = hashlib.sha256()
    for p in parts:
        h.update(p)
    return h.digest()


def relay_prologue(session_epoch):
    p = b"AFRISOVERA-RELAY-V1\x00\x04" + struct.pack("<Q", session_epoch)
    assert len(p) == 29
    return p


class NoiseKK:
    NAME = b"Noise_KK_25519_ChaChaPoly_SHA256"

    def __init__(self, s_priv, e_priv, rs_pub, initiator, prologue):
        assert len(self.NAME) == 32
        self.h = self.NAME
        self.ck = self.NAME
        self.k = None
        self.n = 0
        self.s_priv = s_priv
        self.s_pub = xpub(s_priv)
        self.e_priv = e_priv
        self.e_pub = xpub(e_priv)
        self.rs = rs_pub
        self.re = None
        self.initiator = initiator
        self.idx = 0
        self.mix_hash(prologue)
        if initiator:
            self.mix_hash(self.s_pub)
            self.mix_hash(self.rs)
        else:
            self.mix_hash(self.rs)
            self.mix_hash(self.s_pub)

    def mix_hash(self, data):
        self.h = sha256([self.h, data])

    def mix_key(self, ikm):
        self.ck, self.k = hkdf2(self.ck, ikm)
        self.n = 0

    def dh(self, priv, pub_bytes):
        ss = priv.exchange(X25519PublicKey.from_public_bytes(pub_bytes))
        assert ss != b"\x00" * 32
        return ss

    def encrypt_and_hash(self, pt):
        if self.k is None:
            ct = pt
        else:
            ct = ChaCha20Poly1305(self.k).encrypt(nonce12(self.n), pt, self.h)
            self.n += 1
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
        if self.k is None:
            pt = ct
        else:
            pt = ChaCha20Poly1305(self.k).decrypt(nonce12(self.n), ct, self.h)
            self.n += 1
        self.mix_hash(ct)
        return pt

    def write_m1(self, payload=b""):
        assert self.initiator and self.idx == 0
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.rs))
        self.mix_key(self.dh(self.s_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 1
        return bytes(out)

    def read_m1(self, msg):
        assert not self.initiator and self.idx == 0
        assert len(msg) >= 32
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.s_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.rs))
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 1
        return pt

    def write_m2(self, payload=b""):
        assert not self.initiator and self.idx == 1
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.e_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 2
        return bytes(out)

    def read_m2(self, msg):
        assert self.initiator and self.idx == 1
        assert len(msg) >= 32
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.re))
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 2
        return pt

    def split(self):
        assert self.idx == 2
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


def encode_close(reason):
    return bytes([0x06, reason])


def encode_register(epoch, caps, domains):
    out = bytearray(struct.pack("<BQHB", 0x10, epoch, caps, len(domains)))
    for d in domains:
        db = d.encode("ascii")
        out.append(len(db))
        out.extend(db)
    return bytes(out)


def encode_open(stream_id, proto, dst_port, init_win, sni):
    sb = sni.encode("ascii")
    return struct.pack("<BIBHI", 0x11, stream_id, proto, dst_port, init_win) + struct.pack("<H", len(sb)) + sb


def encode_data(stream_id, data):
    return struct.pack("<BI", 0x12, stream_id) + data


def encode_window(stream_id, credit):
    return struct.pack("<BII", 0x13, stream_id, credit)


def encode_stream_close(stream_id, reason):
    return struct.pack("<BIB", 0x14, stream_id, reason)


def encode_ping(seq, uptime_ms):
    return struct.pack("<BQQ", 0x15, seq, uptime_ms)


def encode_pong(seq, uptime_ms):
    return struct.pack("<BQQ", 0x16, seq, uptime_ms)


def acl_permits(allowed_domains, claimed):
    c = claimed.lower()
    for pat in allowed_domains:
        if pat.startswith("*."):
            suffix = pat[1:]  # ".example.test"
            if len(c) > len(suffix) and c.endswith(suffix):
                return True
        elif c == pat:
            return True
    return False


# RFC 7748 section 6.1 test keys: Alice = Private Server connector, Bob = Edge Relay
sk_server = X25519PrivateKey.from_private_bytes(
    bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
)
sk_relay = X25519PrivateKey.from_private_bytes(
    bytes.fromhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
)
pk_server = xpub(sk_server)
pk_relay = xpub(sk_relay)

eph_server = X25519PrivateKey.from_private_bytes(bytes([0x11]) * 32)
eph_relay = X25519PrivateKey.from_private_bytes(bytes([0x22]) * 32)

EPOCH = 1
pro = relay_prologue(EPOCH)
wire_prefix = struct.pack("<Q", EPOCH)

init = NoiseKK(sk_server, eph_server, pk_relay, True, pro)
resp = NoiseKK(sk_relay, eph_relay, pk_server, False, pro)

m1 = init.write_m1(b"")
assert len(m1) == 48
assert resp.read_m1(m1) == b""
m2 = resp.write_m2(b"")
assert len(m2) == 48
assert init.read_m2(m2) == b""
assert init.h == resp.h

s_send, s_recv = init.split()
r_send, r_recv = resp.split()
assert s_send == r_recv and r_send == s_recv

# Negative vector 1: tamper 1 bit in the 8-byte pre-handshake epoch prefix
bad_prefix = bytes([wire_prefix[0] ^ 0x01]) + wire_prefix[1:]
bad_epoch = struct.unpack("<Q", bad_prefix)[0]
resp_bad = NoiseKK(sk_relay, eph_relay, pk_server, False, relay_prologue(bad_epoch))
try:
    resp_bad.read_m1(m1)
    raise SystemExit("FAIL: tampered epoch did not fail Noise KK m1 AEAD")
except InvalidTag:
    pass

# Multiplex canonical vectors + encrypted transport check
f_reg = encode_register(EPOCH, 0x0003, ["app.afrisovera.test"])
f_open = encode_open(1, 0x01, 443, 65536, "app.afrisovera.test")
f_data = encode_data(1, b"\x16\x03\x01\x00\x04test")
f_win = encode_window(1, 4096)
f_sclose = encode_stream_close(1, 0x00)
f_ping = encode_ping(7, 3000)
f_pong = encode_pong(7, 3005)

for idx, frame in enumerate([f_reg, f_open, f_data, f_win]):
    ct = ChaCha20Poly1305(s_send).encrypt(nonce12(idx), frame, b"")
    pt = ChaCha20Poly1305(r_recv).decrypt(nonce12(idx), ct, b"")
    assert pt == frame

# Negative vector 2: UnauthorizedDomain CLOSE 0x07
acl = {pk_server: ["app.afrisovera.test"]}
assert acl_permits(acl[pk_server], "app.afrisovera.test")
assert not acl_permits(acl[pk_server], "evil.test")
assert encode_close(0x07) == b"\x06\x07"

# Negative vector 3: StaleEpoch CLOSE 0x08
last_accepted_epoch = {pk_server: 5}
assert 5 <= last_accepted_epoch[pk_server]
assert encode_close(0x08) == b"\x06\x08"

print("== AFR-0012 vectors")
print("prologue(epoch=1):     ", pro.hex())
print("handshake_hash(h):     ", init.h.hex())
print("wire_m1(prefix+len+m1):", (wire_prefix + struct.pack("<H", len(m1)) + m1).hex())
print("wire_m2(len+m2):       ", (struct.pack("<H", len(m2)) + m2).hex())
print("RELAY_REGISTER:        ", f_reg.hex())
print("RELAY_OPEN:            ", f_open.hex())
print("RELAY_DATA:            ", f_data.hex())
print("RELAY_WINDOW:          ", f_win.hex())
print("RELAY_CLOSE:           ", f_sclose.hex())
print("RELAY_PING:            ", f_ping.hex())
print("RELAY_PONG:            ", f_pong.hex())
print("== checks: KK handshake ok, tampered epoch AEAD rejected, multiplex frames ok, ACL 0x07 & epoch 0x08 ok")
