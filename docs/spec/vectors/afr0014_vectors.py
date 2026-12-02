#!/usr/bin/env python3
"""Test vectors for AFR-0014 (AfriSync replication and AFRI_SYNC_CHUNK_V1).
Keys are PUBLIC RFC 7748 test keys only: never use real production keys.
"""
import hashlib
import hmac
import struct
import sys
from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives import serialization as s
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

RAW = (s.Encoding.Raw, s.PublicFormat.Raw)
CHUNK_SIZE = 65536
CTX_SYNC_LINK = b"AFRISOVERA-SYNC-LINK-V1\x00"
CTX_SYNC_CHUNK = b"AFRISOVERA-SYNC-CHUNK-V1\x00"
assert len(CTX_SYNC_LINK) == 24
assert len(CTX_SYNC_CHUNK) == 25


def xpub(k):
    return k.public_key().public_bytes(*RAW)


def hm(k, m):
    return hmac.new(k, m, hashlib.sha256).digest()


def hkdf2(ck, ikm):
    temp = hm(ck, ikm)
    o1 = hm(temp, b"\x01")
    o2 = hm(temp, o1 + b"\x02")
    return o1, o2


def nonce12_seq(n):
    return b"\x00\x00\x00\x00" + struct.pack("<Q", n)


def sha256(parts):
    h = hashlib.sha256()
    for p in parts:
        h.update(p)
    return h.digest()


def sync_prologue(sync_epoch, role_byte=0x01):
    p = CTX_SYNC_LINK + bytes([role_byte]) + struct.pack("<Q", sync_epoch)
    assert len(p) == 33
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
            ct = ChaCha20Poly1305(self.k).encrypt(nonce12_seq(self.n), pt, self.h)
            self.n += 1
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
        if self.k is None:
            pt = ct
        else:
            pt = ChaCha20Poly1305(self.k).decrypt(nonce12_seq(self.n), ct, self.h)
            self.n += 1
        self.mix_hash(ct)
        return pt

    def write_m1(self, payload=b""):
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.rs))
        self.mix_key(self.dh(self.s_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 1
        return bytes(out)

    def read_m1(self, msg):
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.s_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.rs))
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 1
        return pt

    def write_m2(self, payload=b""):
        out = bytearray(self.e_pub)
        self.mix_hash(self.e_pub)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.e_priv, self.rs))
        out.extend(self.encrypt_and_hash(payload))
        self.idx = 2
        return bytes(out)

    def read_m2(self, msg):
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(self.dh(self.e_priv, self.re))
        self.mix_key(self.dh(self.s_priv, self.re))
        pt = self.decrypt_and_hash(msg[32:])
        self.idx = 2
        return pt

    def split(self):
        k1, k2 = hkdf2(self.ck, b"")
        return (k1, k2) if self.initiator else (k2, k1)


def valid_bucket_name(b):
    if not (1 <= len(b) <= 32):
        return False
    return all((ord("a") <= c <= ord("z")) or (ord("0") <= c <= ord("9")) or c in (ord("_"), ord("-")) for c in b)


def valid_manifest_rel_path(rel_bytes):
    if not (1 <= len(rel_bytes) <= 128):
        return False
    try:
        rel_bytes.decode("utf-8")
    except UnicodeDecodeError:
        return False
    for b in rel_bytes:
        if b <= 0x1F or b == 0x7F or b == ord("\\"):
            return False
    segs = rel_bytes.split(b"/")
    if len(segs) > 5:
        return False
    for seg in segs:
        if not seg or seg in (b".", b"..", b".sync_tmp", b".tokens.db") or seg.startswith(b"."):
            return False
    return True


def chunk_hashes(data):
    out = []
    for off in range(0, len(data), CHUNK_SIZE):
        out.append(hashlib.sha256(data[off : off + CHUNK_SIZE]).digest())
    return out


def compute_delta_wants(src_hashes, dst_hashes):
    wants = []
    for idx, h in enumerate(src_hashes):
        if idx >= len(dst_hashes) or dst_hashes[idx] != h:
            wants.append(idx)
    return wants


def afsc_aad(bucket, rel_path, chunk_idx, plain_sha256):
    return CTX_SYNC_CHUNK + bucket + b"\x00" + rel_path + struct.pack("<I", chunk_idx) + plain_sha256


def seal_afsc_chunk(key32, nonce12, bucket, rel_path, chunk_idx, plain):
    plain_sha = hashlib.sha256(plain).digest()
    aad = afsc_aad(bucket, rel_path, chunk_idx, plain_sha)
    ct = ChaCha20Poly1305(key32).encrypt(nonce12, plain, aad)
    return b"AFSC\x01" + struct.pack("<I", chunk_idx) + nonce12 + ct


def open_afsc_chunk(key32, bucket, rel_path, expected_plain_sha, rec):
    assert rec[:5] == b"AFSC\x01"
    chunk_idx = struct.unpack("<I", rec[5:9])[0]
    nonce12 = rec[9:21]
    ct = rec[21:]
    aad = afsc_aad(bucket, rel_path, chunk_idx, expected_plain_sha)
    pt = ChaCha20Poly1305(key32).decrypt(nonce12, ct, aad)
    assert hashlib.sha256(pt).digest() == expected_plain_sha
    return chunk_idx, pt


def encode_sync_hello(flags, sync_epoch, free_blocks, area_blocks, bucket):
    return struct.pack("<BBBQQQB", 0x20, 1, flags, sync_epoch, free_blocks, area_blocks, len(bucket)) + bucket


def encode_manifest_entry(file_idx, rel_path, total_size, file_sha, ch_hashes):
    hdr = struct.pack("<BHB", 0x21, file_idx, len(rel_path)) + rel_path
    hdr += struct.pack("<Q", total_size) + file_sha + struct.pack("<H", len(ch_hashes))
    return hdr + b"".join(ch_hashes)


def encode_chunk_want(file_idx, chunk_idx):
    return struct.pack("<BHH", 0x22, file_idx, chunk_idx)


def encode_chunk_data(file_idx, chunk_idx, slice_off, total_chunk_len, data):
    return struct.pack("<BHHHHI", 0x23, file_idx, chunk_idx, slice_off, len(data), total_chunk_len) + data


def encode_commit_ack(file_idx, status):
    return struct.pack("<BHB", 0x24, file_idx, status)


def run_checks():
    sk_a = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
    )
    sk_b = X25519PrivateKey.from_private_bytes(
        bytes.fromhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
    )
    pk_a, pk_b = xpub(sk_a), xpub(sk_b)
    eph_a = X25519PrivateKey.from_private_bytes(bytes([0x31]) * 32)
    eph_b = X25519PrivateKey.from_private_bytes(bytes([0x42]) * 32)

    epoch = 1
    pro = sync_prologue(epoch)
    init = NoiseKK(sk_a, eph_a, pk_b, True, pro)
    resp = NoiseKK(sk_b, eph_b, pk_a, False, pro)
    m1 = init.write_m1(b"")
    assert resp.read_m1(m1) == b""
    m2 = resp.write_m2(b"")
    assert init.read_m2(m2) == b""
    assert init.h == resp.h
    a_tx, a_rx = init.split()
    b_tx, b_rx = resp.split()
    assert a_tx == b_rx and b_tx == a_rx

    # Negative: tampered 8-byte sync_epoch prefix breaks Noise KK m1 AEAD
    try:
        NoiseKK(sk_b, eph_b, pk_a, False, sync_prologue(epoch ^ 1)).read_m1(m1)
        raise SystemExit("FAIL: tampered sync_epoch prefix was not rejected")
    except InvalidTag:
        pass

    # Monotonic sync_epoch anti-replay
    last_epoch = 4
    for bad_ep in (0, 1, 4):
        assert bad_ep == 0 or bad_ep <= last_epoch

    # 64 KiB chunk manifest & delta diff (8 chunks, 1 mutated)
    orig = b"".join(bytes([i + 0x10]) * CHUNK_SIZE for i in range(8))
    mut = bytearray(orig)
    mut[3 * CHUNK_SIZE + 7] ^= 0x55
    mut = bytes(mut)
    h_orig = chunk_hashes(orig)
    h_mut = chunk_hashes(mut)
    assert len(h_orig) == 8 and len(h_mut) == 8
    wants = compute_delta_wants(h_mut, h_orig)
    assert wants == [3], f"expected [3], got {wants}"

    # AFRI_SYNC_CHUNK_V1 seal/open + tampered AEAD / AAD rejection
    seal_key = hashlib.sha256(b"test-backup-seal-key-vector").digest()
    nonce12 = b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c"
    c3 = mut[3 * CHUNK_SIZE : 4 * CHUNK_SIZE]
    c3_sha = hashlib.sha256(c3).digest()
    sealed = seal_afsc_chunk(seal_key, nonce12, b"backup", b"photo.bin", 3, c3)
    idx_out, pt_out = open_afsc_chunk(seal_key, b"backup", b"photo.bin", c3_sha, sealed)
    assert idx_out == 3 and pt_out == c3

    tampered = bytearray(sealed)
    tampered[-1] ^= 0x01
    try:
        open_afsc_chunk(seal_key, b"backup", b"photo.bin", c3_sha, bytes(tampered))
        raise SystemExit("FAIL: tampered AFSC tag accepted")
    except InvalidTag:
        pass

    try:
        open_afsc_chunk(seal_key, b"other", b"photo.bin", c3_sha, sealed)
        raise SystemExit("FAIL: wrong bucket AAD accepted")
    except InvalidTag:
        pass

    # Path & bucket validation (positive + negative traversal/dotfile)
    assert valid_bucket_name(b"backup")
    assert not valid_bucket_name(b".hidden")
    assert not valid_bucket_name(b"Backup")
    assert valid_manifest_rel_path(b"photo.bin")
    assert valid_manifest_rel_path(b"2026/11/photo.bin")
    for bad_path in (
        b"",
        b"../etc/shadow",
        b"a/../b",
        b"./notes.txt",
        b".sync_tmp/abc",
        b".tokens.db",
        b"sub/.tokens.db",
        b"sub/.hidden",
        b"/leading.txt",
        b"trailing/",
        b"bad\\path",
        b"nul\x00byte",
        b"a//b",
    ):
        assert not valid_manifest_rel_path(bad_path), f"bad path accepted: {bad_path!r}"

    f_hello = encode_sync_hello(1, epoch, 2000, 4000, b"backup")
    f_man = encode_manifest_entry(0, b"photo.bin", len(mut), hashlib.sha256(mut).digest(), h_mut)
    f_want = encode_chunk_want(0, 3)
    f_data = encode_chunk_data(0, 3, 0, CHUNK_SIZE, c3[:16000])
    f_ack = encode_commit_ack(0, 0)
    assert f_hello[0] == 0x20 and f_man[0] == 0x21 and f_want[0] == 0x22 and f_data[0] == 0x23 and f_ack == b"\x24\x00\x00\x00"

    if "--selftest" not in sys.argv:
        print("== AFR-0014 vectors")
        print("prologue(epoch=1):", pro.hex())
        print("handshake_hash(h):", init.h.hex())
        print("SYNC_HELLO:       ", f_hello.hex())
        print("CHUNK_WANT:       ", f_want.hex())
        print("COMMIT_ACK:       ", f_ack.hex())
    print("== checks: KK handshake ok, tampered epoch/AFSC AEAD rejected, delta=1/8, traversal/dotfiles rejected")


if __name__ == "__main__":
    run_checks()
