#!/usr/bin/env python3
"""DRV-AI-2 deterministic MANIFEST.idx (AFRIDRV1) catalog builder and Ed25519 signer.

Builds and signs a canonical AFRIDRV1 binary driver catalog (max 4 MiB) matching
kernel/src/pc/drvidx.rs:
  - 64-byte header (AFRIDRV1, version 1, flags 0, catalog_seq >= 1, created_unix,
    entry_count, strtab_size, 8-byte key_id, 24-byte zero reserved);
  - entry_count sorted 64-byte entries in strict ascending
    (bus_kind, id_a, id_b, id_mask, min_rev_or_mask) order;
  - string table of [A-Za-z0-9._-] names (1..=64 bytes, never starting with '.');
  - 96-byte EOF trailer: signer_pubkey[32] || Ed25519(sk, "AFRISOVERA-DRV-CATALOG-V1\\0" || SHA-256(payload)).

DEMO_SEED (bytes 0x41..0x60) is ONLY for test builds and CI; real release keys are kept offline.
"""
import argparse
import hashlib
import json
import re
import struct
import sys

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

MAGIC = b"AFRIDRV1"
DOMAIN_SEP = b"AFRISOVERA-DRV-CATALOG-V1\x00"
DEMO_SEED = bytes(range(0x41, 0x61))

BUS_KINDS = {
    "pci_id": 1,
    "pci_class": 2,
    "usb_id": 3,
    "usb_class": 4,
    "acpi_hid": 5,
}

PKG_KINDS = {
    "asili": 1,
    "firmware": 2,
    "builtin_hint": 3,
}

NAME_RE = re.compile(r"^[A-Za-z0-9_-][A-Za-z0-9._-]{0,63}$")


def public_bytes(seed: bytes) -> bytes:
    return Ed25519PrivateKey.from_private_bytes(seed).public_key().public_bytes(
        serialization.Encoding.Raw,
        serialization.PublicFormat.Raw,
    )


def encode_acpi_hid(hid: str) -> tuple[int, int]:
    raw = hid.encode("ascii")
    if not (1 <= len(raw) <= 8) or not all(
        (65 <= b <= 90) or (48 <= b <= 57) or b == 95 for b in raw
    ):
        raise ValueError(f"invalid ACPI _HID: {hid!r}")
    padded = raw.ljust(8, b"\x00")
    return (
        int.from_bytes(padded[0:4], "big"),
        int.from_bytes(padded[4:8], "big"),
    )


def normalize_entry(item: dict) -> tuple[tuple[int, int, int, int, int], dict]:
    bus = BUS_KINDS[item["bus"]] if isinstance(item["bus"], str) else int(item["bus"])
    pkg = PKG_KINDS[item["pkg_kind"]] if isinstance(item["pkg_kind"], str) else int(item["pkg_kind"])
    min_rev_or_mask = int(item.get("min_rev_or_mask", 0))
    flags = int(item.get("flags", 0))
    if bus == 5 and "hid" in item:
        id_a, id_b = encode_acpi_hid(item["hid"])
        id_mask = 0
    else:
        id_a = int(item["id_a"])
        id_b = int(item["id_b"])
        id_mask = int(item.get("id_mask", 0))
    abi_major = int(item.get("abi_major", 0))
    abi_minor = int(item.get("abi_minor", 0))
    pkg_name = str(item["pkg_name"])
    pkg_size = int(item["pkg_size"])
    sha_hex = str(item.get("pkg_sha256", "00" * 32))
    pkg_sha = bytes.fromhex(sha_hex)
    if len(pkg_sha) != 32:
        raise ValueError("pkg_sha256 must be 32 bytes")
    key = (bus, id_a, id_b, id_mask, min_rev_or_mask)
    return key, {
        "bus": bus,
        "pkg_kind": pkg,
        "min_rev_or_mask": min_rev_or_mask,
        "flags": flags,
        "id_a": id_a,
        "id_b": id_b,
        "id_mask": id_mask,
        "abi_major": abi_major,
        "abi_minor": abi_minor,
        "pkg_name": pkg_name,
        "pkg_size": pkg_size,
        "pkg_sha": pkg_sha,
    }


def build_catalog(
    entries: list[dict],
    seq: int = 1,
    created_unix: int = 1_764_000_000,
    seed: bytes = DEMO_SEED,
    *,
    sort_entries: bool = True,
    validate_names: bool = True,
    tamper_sig: bool = False,
) -> bytes:
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes")
    norm = [normalize_entry(e) for e in entries]
    if sort_entries:
        norm.sort(key=lambda pair: pair[0])
        for idx in range(1, len(norm)):
            if norm[idx][0] == norm[idx - 1][0]:
                raise ValueError(f"duplicate catalog sort key: {norm[idx][0]}")

    strtab = bytearray()
    name_offs: dict[str, tuple[int, int]] = {}
    for _, ent in norm:
        nm = ent["pkg_name"]
        if validate_names and not NAME_RE.match(nm):
            raise ValueError(f"invalid pkg_name: {nm!r}")
        if nm not in name_offs:
            off = len(strtab)
            raw = nm.encode("ascii")
            strtab.extend(raw)
            name_offs[nm] = (off, len(raw))

    pub = public_bytes(seed)
    key_id = hashlib.sha256(pub).digest()[:8]

    # Exact header layout matching drvidx.rs:
    # 0..8 magic, 8..10 version, 10..12 flags, 12..16 seq, 16..24 created_unix,
    # 24..28 entry_count, 28..32 strtab_size, 32..40 key_id, 40..64 zero
    hdr = bytearray(64)
    hdr[0:8] = MAGIC
    struct.pack_into("<HHIQII", hdr, 8, 1, 0, seq, created_unix, len(norm), len(strtab))
    hdr[32:40] = key_id

    body = bytearray()
    for _, ent in norm:
        off, nlen = name_offs[ent["pkg_name"]]
        rec = bytearray(64)
        struct.pack_into(
            "<BBBBIIHBBIHHQ",
            rec,
            0,
            ent["bus"],
            ent["pkg_kind"],
            ent["min_rev_or_mask"],
            ent["flags"],
            ent["id_a"],
            ent["id_b"],
            ent["id_mask"],
            ent["abi_major"],
            ent["abi_minor"],
            off,
            nlen,
            0,
            ent["pkg_size"],
        )
        rec[32:64] = ent["pkg_sha"]
        body.extend(rec)

    payload = bytes(hdr) + bytes(body) + bytes(strtab)
    digest = hashlib.sha256(payload).digest()
    sig = bytearray(Ed25519PrivateKey.from_private_bytes(seed).sign(DOMAIN_SEP + digest))
    if tamper_sig:
        sig[0] ^= 0x01
    out = payload + pub + bytes(sig)
    if len(out) > 4 * 1024 * 1024:
        raise ValueError("catalog exceeds 4 MiB limit")
    return out


def demo_entries() -> list[dict]:
    """Deterministic sample entries covering exact PCI, class PCI, exact USB, class USB, and ACPI."""
    return [
        {
            "bus": "pci_id",
            "pkg_kind": "asili",
            "id_a": 0x10EC,
            "id_b": 0x8029,
            "id_mask": 0xFFFF,
            "min_rev_or_mask": 0,
            "flags": 0,
            "abi_major": 1,
            "abi_minor": 0,
            "pkg_name": "ne2000-rtl8029.asili",
            "pkg_size": 49152,
            "pkg_sha256": "11" * 32,
        },
        {
            "bus": "pci_class",
            "pkg_kind": "asili",
            "id_a": 0x020000,
            "id_b": 0xFFFF00,
            "id_mask": 0,
            "min_rev_or_mask": 0,
            "flags": 0,
            "abi_major": 1,
            "abi_minor": 0,
            "pkg_name": "generic-eth-class.asili",
            "pkg_size": 32768,
            "pkg_sha256": "22" * 32,
        },
        {
            "bus": "usb_id",
            "pkg_kind": "asili",
            "id_a": 0x08E6,
            "id_b": 0x4433,
            "id_mask": 0,
            "min_rev_or_mask": 0,
            "flags": 0,
            "abi_major": 1,
            "abi_minor": 0,
            "pkg_name": "ccid-smartcard.asili",
            "pkg_size": 40960,
            "pkg_sha256": "33" * 32,
        },
        {
            "bus": "usb_class",
            "pkg_kind": "builtin_hint",
            "id_a": 0x0B,
            "id_b": 0x0000,
            "id_mask": 0,
            "min_rev_or_mask": 1,
            "flags": 0,
            "abi_major": 0,
            "abi_minor": 0,
            "pkg_name": "usb-ccid-class-hint",
            "pkg_size": 1024,
            "pkg_sha256": "44" * 32,
        },
        {
            "bus": "acpi_hid",
            "pkg_kind": "firmware",
            "hid": "INT33D5",
            "flags": 1,
            "abi_major": 0,
            "abi_minor": 0,
            "pkg_name": "intel-hid-filter.fw",
            "pkg_size": 16384,
            "pkg_sha256": "55" * 32,
        },
    ]


def selftest() -> int:
    cat1 = build_catalog(demo_entries(), seq=1)
    cat2 = build_catalog(demo_entries(), seq=1)
    assert cat1 == cat2, "builder is not deterministic"
    assert cat1[:8] == MAGIC
    strtab_bytes = sum(len(n.encode("ascii")) for n in {e["pkg_name"] for e in demo_entries()})
    assert len(cat1) == 64 + len(demo_entries()) * 64 + strtab_bytes + 96
    # Verify exact trailer signature with cryptography
    trailer_off = len(cat1) - 96
    pub = cat1[trailer_off:trailer_off + 32]
    sig = cat1[trailer_off + 32:]
    assert pub == public_bytes(DEMO_SEED)
    digest = hashlib.sha256(cat1[:trailer_off]).digest()
    Ed25519PrivateKey.from_private_bytes(DEMO_SEED).public_key().verify(sig, DOMAIN_SEP + digest)
    print(f"mk_manifest_idx selftest: deterministic {len(cat1)} bytes, 5 sorted entries, signature verified OK")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Build and sign DRV-AI-2 MANIFEST.idx (AFRIDRV1)")
    ap.add_argument("--out", help="output MANIFEST.idx path")
    ap.add_argument("--in", dest="infile", help="JSON list of entries (defaults to built-in demo entries)")
    ap.add_argument("--demo", action="store_true", help="use built-in demo entries")
    ap.add_argument("--seq", type=int, default=1, help="catalog_seq (>= 1)")
    ap.add_argument("--created", type=int, default=1_764_000_000, help="created_unix timestamp")
    ap.add_argument("--seed", help="64-hex Ed25519 seed (defaults to test DEMO_SEED)")
    ap.add_argument("--tamper-sig", action="store_true", help="flip 1 bit of signature for negative test")
    ap.add_argument("--pubkey", action="store_true", help="print public key bytes and key_id")
    ap.add_argument("--selftest", action="store_true", help="run self-test")
    args = ap.parse_args()

    if args.selftest:
        return selftest()

    seed = bytes.fromhex(args.seed) if args.seed else DEMO_SEED
    if args.pubkey:
        pub = public_bytes(seed)
        print(", ".join(f"0x{b:02x}" for b in pub))
        print("key_id:", hashlib.sha256(pub).hexdigest()[:16])
        return 0

    if not args.out:
        ap.error("--out is required unless --pubkey or --selftest is used")

    if args.infile:
        entries = json.loads(open(args.infile, encoding="utf-8").read())
    else:
        entries = demo_entries()

    blob = build_catalog(entries, seq=args.seq, created_unix=args.created, seed=seed, tamper_sig=args.tamper_sig)
    with open(args.out, "wb") as f:
        f.write(blob)
    return 0


if __name__ == "__main__":
    sys.exit(main())
