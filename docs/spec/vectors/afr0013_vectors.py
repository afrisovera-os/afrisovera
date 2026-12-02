# Test vectors for AFR-0013 (AfriCloud SC-2 pairing and rotating LAN beacon). Run: python -I afr0013_vectors.py
# Keys are PUBLIC RFC 7748 test keys only: never use real production keys.
import hashlib
import hmac
import struct
from cryptography.hazmat.primitives import serialization as s
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

RAW = (s.Encoding.Raw, s.PublicFormat.Raw)
CROCKFORD32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def xpub(k):
    return k.public_key().public_bytes(*RAW)


def hm(k, m):
    return hmac.new(k, m, hashlib.sha256).digest()


def hkdf2(ck, ikm):
    temp = hm(ck, ikm)
    o1 = hm(temp, b"\x01")
    o2 = hm(temp, o1 + b"\x02")
    return o1, o2


def hkdf_sha256_32(salt, ikm, info):
    prk = hm(salt, ikm)
    return hm(prk, info + b"\x01")


def sha256(parts):
    h = hashlib.sha256()
    for p in parts:
        h.update(p)
    return h.digest()


def nonce12(n):
    return b"\x00\x00\x00\x00" + struct.pack("<Q", n)


def normalize_code(text):
    out = []
    for ch in text:
        if ch in ("-", " ", "\t"):
            continue
        up = ch.upper()
        if up not in CROCKFORD32:
            raise ValueError(f"invalid Crockford char {ch!r}")
        out.append(up)
    res = "".join(out)
    if len(res) != 8:
        raise ValueError(f"expected 8 Crockford chars, got {len(res)}")
    return res.encode("ascii")


def beacon_tag8(beacon_key, epoch_60s, nonce8, flags, tcp_port):
    assert len(beacon_key) == 32 and len(nonce8) == 8
    msg = (
        b"AFRISOVERA-CLOUD-BEACON-V1\x00"
        + struct.pack(">Q", epoch_60s)
        + nonce8
        + bytes([flags])
        + struct.pack("<H", tcp_port)
    )
    assert len(msg) == 46
    return hm(beacon_key, msg)[:8]


def encode_beacon(beacon_key, epoch_60s, nonce8, flags, tcp_port):
    tag8 = beacon_tag8(beacon_key, epoch_60s, nonce8, flags, tcp_port)
    pkt = struct.pack("<BBH", 0x01, flags, epoch_60s & 0xFFFF) + nonce8 + tag8 + struct.pack("<H", tcp_port)
    assert len(pkt) == 22
    return pkt


def decode_and_verify_beacon(beacon_key, pkt, now_epoch_60s):
    assert len(pkt) == 22
    ver, flags, epoch_lsb = struct.unpack("<BBH", pkt[:4])
    assert ver == 0x01 and (flags & ~0x03) == 0
    nonce8 = pkt[4:12]
    tag8 = pkt[12:20]
    (tcp_port,) = struct.unpack("<H", pkt[20:22])
    assert tcp_port != 0
    for cand in (now_epoch_60s, max(0, now_epoch_60s - 1), now_epoch_60s + 1):
        if (cand & 0xFFFF) == epoch_lsb:
            exp = beacon_tag8(beacon_key, cand, nonce8, flags, tcp_port)
            if hmac.compare_digest(tag8, exp):
                return flags, cand, nonce8, tcp_port
    raise ValueError("beacon tag or epoch mismatch")


def cloud_prologue(transport_byte, epoch_60s):
    p = b"AFRISOVERA-CLOUD-LINK-V1\x00" + bytes([transport_byte]) + struct.pack(">I", epoch_60s & 0xFFFFFFFF)
    assert len(p) == 30
    return p


class NoiseXX:
    NAME = b"Noise_XX_25519_ChaChaPoly_SHA256"

    def __init__(self, s_priv, e_priv, initiator, prologue):
        self.h = self.NAME
        self.ck = self.NAME
        self.k = None
        self.n = 0
        self.s_priv = s_priv
        self.s_pub = xpub(s_priv)
        self.e_priv = e_priv
        self.e_pub = xpub(e_priv)
        self.rs = None
        self.re = None
        self.initiator = initiator
        self.idx = 0
        self.mix_hash(prologue)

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
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 1
        return bytes(out)

    def read_m1(self, msg):
        assert not self.initiator and self.idx == 0
        self.re = msg[:32]
        self.mix_hash(self.re)
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 1
        return pt

    def write_m2(self, payload=b""):
        assert not self.initiator and self.idx == 1
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.re))
        es = self.encrypt_and_hash(self.s_pub)
        out.extend(es)
        self.mix_key(self.dh(self.s_priv, self.re))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 2
        return bytes(out)

    def read_m2(self, msg):
        assert self.initiator and self.idx == 1
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        rs = self.decrypt_and_hash(msg[32:80])
        self.rs = rs
        self.mix_key(self.dh(self.e_priv, self.rs))
        pt = self.decrypt_and_hash(msg[80:])
        self.idx = 2
        return pt

    def write_m3(self, payload=b""):
        assert self.initiator and self.idx == 2
        es = self.encrypt_and_hash(self.s_pub)
        out = bytearray(es)
        self.mix_key(self.dh(self.s_priv, self.re))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 3
        return bytes(out)

    def read_m3(self, msg):
        assert not self.initiator and self.idx == 2
        self.rs = self.decrypt_and_hash(msg[:48])
        self.mix_key(self.dh(self.e_priv, self.rs))
        pt = self.decrypt_and_hash(msg[48:])
        self.idx = 3
        return pt

    def split(self):
        assert self.idx == 3
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


def derive_confirm_macs(h, normalized_code, pk_i, pk_r):
    assert len(h) == 32 and len(pk_i) == 32 and len(pk_r) == 32 and len(normalized_code) == 8
    info = b"AFRISOVERA-CLOUD-PAIR-SAS-V1\x00" + pk_i + pk_r
    assert len(info) == 93
    confirm_key = hkdf_sha256_32(h, normalized_code, info)
    confirm_i = hm(confirm_key, b"AFR-0013-CONFIRM-I\x00" + h + pk_i + pk_r)
    confirm_r = hm(confirm_key, b"AFR-0013-CONFIRM-R\x00" + h + pk_i + pk_r)
    return confirm_key, confirm_i, confirm_r


def run_vectors():
    # RFC 7748 §6.1 Alice and Bob scalars + deterministic ephemeral test scalars
    s_i = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
    )
    s_r = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
    )
    e_i = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("a0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebf")
    )
    e_r = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f")
    )
    m_priv = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f")
    )

    code = normalize_code("7k9m-3p2q")
    assert code == b"7K9M3P2Q"
    beacon_key = sha256([code])
    epoch = 29930500
    nonce8 = bytes.fromhex("0102030405060708")
    pkt = encode_beacon(beacon_key, epoch, nonce8, 0x01, 4400)
    assert len(pkt) == 22
    flags, matched_epoch, n_out, port = decode_and_verify_beacon(beacon_key, pkt, epoch + 1)
    assert (flags, matched_epoch, n_out, port) == (0x01, epoch, nonce8, 4400)

    # Stale epoch fails verification
    failed_stale = False
    try:
        decode_and_verify_beacon(beacon_key, pkt, epoch + 3)
    except ValueError:
        failed_stale = True
    assert failed_stale

    prologue = cloud_prologue(0x03, matched_epoch)
    init = NoiseXX(s_i, e_i, True, prologue)
    resp = NoiseXX(s_r, e_r, False, prologue)
    m1 = init.write_m1()
    assert resp.read_m1(m1) == b""
    m2 = resp.write_m2()
    assert init.read_m2(m2) == b""
    m3 = init.write_m3()
    assert resp.read_m3(m3) == b""
    assert init.h == resp.h
    assert init.rs == xpub(s_r) and resp.rs == xpub(s_i)

    ck, ci, cr = derive_confirm_macs(init.h, code, xpub(s_i), xpub(s_r))
    ck2, ci2, cr2 = derive_confirm_macs(resp.h, code, resp.rs, xpub(s_r))
    assert (ck, ci, cr) == (ck2, ci2, cr2)
    assert ci != cr

    # Active MITM fails confirmation binding: initiator session yields h_im != h_mr and pk_m != pk_r
    e_mi = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f")
    )
    e_mr = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f")
    )
    init_mitm = NoiseXX(s_i, e_i, True, prologue)
    mitm_resp = NoiseXX(m_priv, e_mr, False, prologue)
    mitm_init = NoiseXX(m_priv, e_mi, True, prologue)
    resp_mitm = NoiseXX(s_r, e_r, False, prologue)

    mitm_resp.read_m1(init_mitm.write_m1())
    init_mitm.read_m2(mitm_resp.write_m2())
    mitm_resp.read_m3(init_mitm.write_m3())

    resp_mitm.read_m1(mitm_init.write_m1())
    mitm_init.read_m2(resp_mitm.write_m2())
    resp_mitm.read_m3(mitm_init.write_m3())

    assert init_mitm.h != resp_mitm.h
    _, ci_victim, _ = derive_confirm_macs(init_mitm.h, code, xpub(s_i), xpub(m_priv))
    _, ci_resp_expected, _ = derive_confirm_macs(resp_mitm.h, code, xpub(m_priv), xpub(s_r))
    assert not hmac.compare_digest(ci_victim, ci_resp_expected)

    print("AFR-0013 test vectors OK")
    print(f"beacon_hex={pkt.hex()}")
    print(f"prologue_hex={prologue.hex()}")
    print(f"handshake_hash={init.h.hex()}")
    print(f"confirm_key={ck.hex()}")
    print(f"confirm_i={ci.hex()}")
    print(f"confirm_r={cr.hex()}")


if __name__ == "__main__":
    run_vectors()
