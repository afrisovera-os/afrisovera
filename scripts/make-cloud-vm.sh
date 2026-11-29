#!/usr/bin/env bash
# Sovereign Cloud VM disk image builder (Wave 13A SC-6 headless + SC-7b 1 GB Cloud Semi-GUI).
#
# Builds `mansa-pc.efi` (--release --features pc by default) and formats a clean GPT disk image:
#   Partition 1: FAT32 EFI System Partition (2 identical FATs, clean FSInfo, <= 32 MiB OS + A/B slots + cloud.mode)
#   Partition 2: AFRIVFS2 (type A5F1C0DE-0B5E-4A50-9AF1-50FE2A000001), sparse >= 30 GiB by default
#
# Usage:
#   scripts/make-cloud-vm.sh                         # release, semi-gui, 31 GiB sparse raw (+ qcow2 if qemu-img exists)
#   CLOUD_MODE=headless scripts/make-cloud-vm.sh     # SC-6 headless server mode
#   DISK_MIB=64 CLOUD_OUT=/tmp/out scripts/make-cloud-vm.sh
#
# Fails cleanly if DISK_MIB < 64 or if the EFI OS + A/B slot payload exceeds 32 MiB.
set -euo pipefail
cd "$(dirname "$0")/.."

PROF="${CLOUD_PROFILE:-release}"
MODE="${CLOUD_MODE:-semi-gui}"
OUT="${CLOUD_OUT:-build/cloud-vm}"
RAW="${CLOUD_RAW:-$OUT/afrisovera-cloud.raw}"
QCOW2="${CLOUD_QCOW2_PATH:-$OUT/afrisovera-cloud.qcow2}"
DISK_MIB="${DISK_MIB:-$(( ${DISK_GIB:-31} * 1024 ))}"
PY=python3; command -v python3 > /dev/null || PY=python

case "$MODE" in
    semi-gui|headless|desktop) ;;
    *) echo "make-cloud-vm: unsupported CLOUD_MODE '$MODE' (want semi-gui, headless, or desktop)" >&2; exit 1 ;;
esac

if ! [[ "$DISK_MIB" =~ ^[0-9]+$ ]] || [ "$DISK_MIB" -lt 64 ]; then
    echo "make-cloud-vm: disk size ${DISK_MIB} MiB is below the 64 MiB minimum" >&2
    exit 1
fi

if [ -n "${CLOUD_EFI:-}" ]; then
    EFI="$CLOUD_EFI"
else
    VM_TARGET="${CARGO_TARGET_DIR:-target/cloud-vm}"
    CF=()
    [ "$PROF" = release ] && CF=(--release)
    CARGO_TARGET_DIR="$VM_TARGET" cargo build "${CF[@]}" -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi 2>&1 | tail -2
    EFI="$VM_TARGET/x86_64-unknown-uefi/$PROF/mansa-pc.efi"
fi

[ -r "$EFI" ] || { echo "make-cloud-vm: missing EFI binary at $EFI" >&2; exit 1; }

mkdir -p "$(dirname "$RAW")"

"$PY" - "$RAW" "$EFI" "$MODE" "$DISK_MIB" << 'PY'
import os
import struct
import sys
import uuid
import zlib

out_path, efi_path, cloud_mode, total_mib_s = sys.argv[1:5]
total_mib = int(total_mib_s)
if total_mib < 64:
    sys.exit(f"make-cloud-vm: disk size {total_mib} MiB is below 64 MiB")

S = 512
B = 4096
AREA_START = 4096
BITS_PER_LEAF = B * 8
STAGE_CAP = 32 * 1024 * 1024

efi = open(efi_path, "rb").read()
mode_bytes = (cloud_mode + "\n").encode("ascii")

# Keep total ESP OS + A/B update slots within the 32 MiB stage cap.
# Place BOOTX64.EFI + afrisovera.efi, and afrisovera-b.efi when all three fit <= 32 MiB.
include_slot_b = (len(efi) * 3 + len(mode_bytes)) <= STAGE_CAP
payload_bytes = len(efi) * (3 if include_slot_b else 2) + len(mode_bytes)
if payload_bytes > STAGE_CAP:
    sys.exit(f"make-cloud-vm: ESP OS + A/B payload ({payload_bytes} B) exceeds {STAGE_CAP} B (32 MiB)")

total_sectors = total_mib * 2048
esp_sectors = 131072 if total_mib >= 128 else 73728  # 64 MiB (or 36 MiB on 64 MiB minimum): always >= 65525 clusters
esp_first = 2048
esp_last = esp_first + esp_sectors - 1
p2_first = esp_last + 1
p2_last = total_sectors - 34
p2_sectors = p2_last - p2_first + 1
if p2_sectors < AREA_START + 64:
    sys.exit("make-cloud-vm: Partition 2 has too few sectors for AFRIVFS2")

# --- CRC-32C (Castagnoli) ---
_CTAB = []
for _n in range(256):
    _c = _n
    for _ in range(8):
        _c = (_c >> 1) ^ (0x82F63B78 if _c & 1 else 0)
    _CTAB.append(_c)

def crc32c(data):
    c = 0xFFFFFFFF
    for x in data:
        c = _CTAB[(c ^ x) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF

def g(text):
    return uuid.UUID(text).bytes_le

def lfn_entries(name, short):
    chk = 0
    for c in short:
        chk = (((chk >> 1) | (chk << 7)) + c) & 0xFF
    u = name.encode("utf-16-le") + b"\x00\x00"
    u += bytes([0xFF]) * (-len(u) % 26)
    pieces = [u[i:i + 26] for i in range(0, len(u), 26)]
    out = []
    for k in range(len(pieces), 0, -1):
        p = pieces[k - 1]
        e = bytearray(32)
        e[0] = k | (0x40 if k == len(pieces) else 0)
        e[1:11] = p[0:10]
        e[11] = 0x0F
        e[13] = chk
        e[14:26] = p[10:22]
        e[28:32] = p[22:26]
        out.append(bytes(e))
    return b"".join(out)

def dirent(short, attr, clus, size=0):
    e = bytearray(32)
    e[0:11] = short
    e[11] = attr
    struct.pack_into("<H", e, 20, clus >> 16)
    struct.pack_into("<HI", e, 26, clus & 0xFFFF, size)
    return bytes(e)

def write_at(f, lba, data):
    f.seek(lba * S)
    f.write(data)

def write_gpt(f):
    mbr = bytearray(S)
    mbr[446 + 4] = 0xEE
    struct.pack_into("<II", mbr, 446 + 8, 1, min(total_sectors - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xAA"
    write_at(f, 0, mbr)

    parts = [
        (g("C12A7328-F81F-11D2-BA4B-00A0C93EC93B"), esp_first, esp_last, "EFI system"),
        (g("A5F1C0DE-0B5E-4A50-9AF1-50FE2A000001"), p2_first, p2_last, "AfriSovera"),
    ]
    ents = bytearray(128 * 128)
    for idx, (ptype, a, b, nm) in enumerate(parts):
        off = 128 * idx
        ents[off:off + 16] = ptype
        ents[off + 16:off + 32] = uuid.UUID(int=0xAFC10D00 + idx).bytes_le
        struct.pack_into("<QQQ", ents, off + 32, a, b, 0)
        enc = nm.encode("utf-16-le")
        ents[off + 56:off + 56 + len(enc)] = enc
    ecrc = zlib.crc32(bytes(ents)) & 0xFFFFFFFF
    eb = len(ents) // S
    first_usable, last_usable = 2 + eb, total_sectors - 2 - eb

    def hdr(me, alt, elba):
        h = bytearray(S)
        h[0:8] = b"EFI PART"
        struct.pack_into("<II", h, 8, 0x00010000, 92)
        struct.pack_into("<QQQQ", h, 24, me, alt, first_usable, last_usable)
        h[56:72] = uuid.UUID(int=0xAFC10D0000).bytes_le
        struct.pack_into("<QIII", h, 72, elba, 128, 128, ecrc)
        struct.pack_into("<I", h, 16, zlib.crc32(bytes(h[:92])) & 0xFFFFFFFF)
        return bytes(h)

    write_at(f, 1, hdr(1, total_sectors - 1, 2))
    write_at(f, 2, ents)
    write_at(f, total_sectors - 1 - eb, ents)
    write_at(f, total_sectors - 1, hdr(total_sectors - 1, 1, total_sectors - 1 - eb))

def write_fat32_esp(f):
    rsvd, fsz = 32, 1
    while True:
        cl = esp_sectors - rsvd - 2 * fsz
        need = -(-(cl + 2) * 4 // S)
        if need <= fsz:
            break
        fsz = need
    cl = esp_sectors - rsvd - 2 * fsz
    if cl < 65525:
        sys.exit(f"make-cloud-vm: ESP cluster count {cl} is below FAT32 minimum 65525")
    data0 = esp_first + rsvd + 2 * fsz

    bs = bytearray(S)
    bs[0:3] = b"\xEB\x58\x90"
    bs[3:11] = b"MSDOS5.0"
    struct.pack_into("<HBHB", bs, 11, S, 1, rsvd, 2)
    bs[21] = 0xF8
    struct.pack_into("<II", bs, 28, esp_first, esp_sectors)
    struct.pack_into("<IHHI", bs, 36, fsz, 0, 0, 2)
    struct.pack_into("<HH", bs, 48, 1, 6)
    bs[64], bs[66] = 0x80, 0x29
    bs[71:82] = b"AFRIESP    "
    bs[82:90] = b"FAT32   "
    bs[510:512] = b"\x55\xAA"
    write_at(f, esp_first, bs)
    write_at(f, esp_first + 6, bs)

    # Cluster layout: 2=root, 3=EFI, 4=EFI/BOOT, 5=EFI/afrisovera
    fat = [0] * (fsz * (S // 4))
    fat[0] = 0x0FFFFFF8
    fat[1] = 0x0FFFFFFF
    for c in (2, 3, 4, 5):
        fat[c] = 0x0FFFFFFF
    next_c = 6

    def alloc_chain(data):
        nonlocal next_c
        nclus = max(1, (len(data) + S - 1) // S)
        first = next_c
        if first + nclus > cl + 2:
            sys.exit("make-cloud-vm: ESP ran out of clusters")
        for i in range(nclus - 1):
            fat[first + i] = first + i + 1
        fat[first + nclus - 1] = 0x0FFFFFFF
        next_c += nclus
        padded = data + bytes((-len(data)) % S)
        write_at(f, data0 + first - 2, padded)
        return first

    c_boot = alloc_chain(efi)
    c_slota = alloc_chain(efi)
    c_slotb = alloc_chain(efi) if include_slot_b else None
    c_mode = alloc_chain(mode_bytes)

    def put_dir(clus, raw_bytes):
        padded = raw_bytes + bytes((-len(raw_bytes)) % S)
        write_at(f, data0 + clus - 2, padded)

    dot, dotdot = b".          ", b"..         "
    put_dir(2, dirent(b"AFRIESP    ", 0x08, 0) + dirent(b"EFI        ", 0x10, 3))
    put_dir(
        3,
        dirent(dot, 0x10, 3)
        + dirent(dotdot, 0x10, 0)
        + dirent(b"BOOT       ", 0x10, 4)
        + lfn_entries("afrisovera", b"AFRISO~1   ")
        + dirent(b"AFRISO~1   ", 0x10, 5),
    )
    put_dir(
        4,
        dirent(dot, 0x10, 4)
        + dirent(dotdot, 0x10, 3)
        + dirent(b"BOOTX64 EFI", 0x20, c_boot, len(efi)),
    )
    afri_dir = (
        dirent(dot, 0x10, 5)
        + dirent(dotdot, 0x10, 3)
        + lfn_entries("afrisovera.efi", b"AFRISO~1EFI")
        + dirent(b"AFRISO~1EFI", 0x20, c_slota, len(efi))
    )
    if c_slotb is not None:
        afri_dir += (
            lfn_entries("afrisovera-b.efi", b"AFRISO~2EFI")
            + dirent(b"AFRISO~2EFI", 0x20, c_slotb, len(efi))
        )
    afri_dir += (
        lfn_entries("cloud.mode", b"CLOUD~1 MOD")
        + dirent(b"CLOUD~1 MOD", 0x20, c_mode, len(mode_bytes))
    )
    put_dir(5, afri_dir)

    fat_raw = b"".join(struct.pack("<I", v) for v in fat)
    for k in range(2):
        write_at(f, esp_first + rsvd + k * fsz, fat_raw)

    free_clus = cl - (next_c - 2)
    fi = bytearray(S)
    struct.pack_into("<I", fi, 0, 0x41615252)
    struct.pack_into("<IIII", fi, 484, 0x61417272, free_clus, next_c, 0)
    struct.pack_into("<I", fi, 508, 0xAA550000)
    write_at(f, esp_first + 1, fi)

def write_afrivfs2_sparse(f):
    max_area = BITS_PER_LEAF * 256 * 256
    area_blocks = min((p2_sectors - AREA_START) // 8, max_area)
    leaves = (area_blocks + BITS_PER_LEAF - 1) // BITS_PER_LEAF
    mh = 0 if leaves <= 1 else (1 if leaves <= 256 else 2)
    gen = 1
    when = 1_763_078_400 * 1_000_000_000

    inode_blk = 2
    leaf0 = 3
    nxt = leaf0 + leaves
    mid_count = ((leaves + 255) // 256) if mh == 2 else 0
    top_count = 1 if mh >= 1 else 0
    mid0 = nxt
    nxt += mid_count
    top_blk = nxt
    nxt += top_count
    dir_blk = nxt
    nxt += 1
    used = nxt
    if used >= area_blocks:
        sys.exit("make-cloud-vm: AFRIVFS2 area too small")

    def wr_blk(blk, data):
        write_at(f, p2_first + AREA_START + blk * 8, data)

    def ptr(blk, data):
        return struct.pack("<QII", blk, crc32c(data), gen & 0xFFFFFFFF)

    def mk_inode(kind, owner, size, ino, direct=()):
        d = bytearray(256)
        struct.pack_into("<BBHIQQQQIB", d, 0, kind, 0, 0, owner, size, ino, when, when, 1, 0)
        for idx, p in enumerate(direct):
            d[48 + 16 * idx:64 + 16 * idx] = p
        return bytes(d)

    def mk_folder(entries):
        b = bytearray(B)
        off = 0
        for idx, (ino, kind, nm) in enumerate(entries):
            rec = (12 + len(nm) + 3) & ~3
            if idx == len(entries) - 1:
                rec = B - off
            struct.pack_into("<QBBH", b, off, ino, kind, len(nm), rec)
            b[off + 12:off + 12 + len(nm)] = nm
            off += rec
        return bytes(b)

    top_entries = [(2, 2, b"system"), (3, 2, b"apps"), (4, 2, b"home"), (5, 2, b"tmp")]
    dir_data = mk_folder(top_entries)
    ib = bytearray(B)
    ib[256:512] = mk_inode(2, 1, B, 1, direct=[ptr(dir_blk, dir_data)])
    owners = [(2, 1), (3, 1), (4, 0), (5, 1)]
    for ino, owner in owners:
        ib[256 * ino:256 * ino + 256] = mk_inode(2, owner, 0, ino)
    ib = bytes(ib)

    leaf_ptrs = []
    for l in range(leaves):
        bm = bytearray(B)
        base = l * BITS_PER_LEAF
        for i in range(BITS_PER_LEAF):
            blk = base + i
            if blk < used or blk >= area_blocks:
                bm[i >> 3] |= 1 << (i & 7)
        bm_b = bytes(bm)
        wr_blk(leaf0 + l, bm_b)
        leaf_ptrs.append(ptr(leaf0 + l, bm_b))

    if mh == 0:
        map_root = leaf_ptrs[0]
    elif mh == 1:
        pb = bytearray(B)
        for i, p in enumerate(leaf_ptrs):
            pb[16 * i:16 * i + 16] = p
        pb_b = bytes(pb)
        wr_blk(top_blk, pb_b)
        map_root = ptr(top_blk, pb_b)
    else:
        tb = bytearray(B)
        for m in range(mid_count):
            pb = bytearray(B)
            for i in range(256):
                li = m * 256 + i
                if li < leaves:
                    pb[16 * i:16 * i + 16] = leaf_ptrs[li]
            pb_b = bytes(pb)
            wr_blk(mid0 + m, pb_b)
            tb[16 * m:16 * m + 16] = ptr(mid0 + m, pb_b)
        tb_b = bytes(tb)
        wr_blk(top_blk, tb_b)
        map_root = ptr(top_blk, tb_b)

    wr_blk(inode_blk, ib)
    wr_blk(dir_blk, dir_data)

    root = bytearray(B)
    root[0:8] = b"AFRIROOT"
    struct.pack_into("<Q", root, 8, gen)
    root[16:32] = ptr(inode_blk, ib)
    root[32:48] = map_root
    struct.pack_into("<BBHI", root, 48, 0, mh, 0, 0)
    struct.pack_into("<QQQQ", root, 56, used, 5, 6, when)
    struct.pack_into("<III", root, 88, 0, 0, 0)
    struct.pack_into("<I", root, 124, crc32c(bytes(root[:124])))
    wr_blk(0, bytes(root))

    lbl = bytearray(S)
    lbl[0:8] = b"AFRIVFS2"
    struct.pack_into("<HH", lbl, 8, 3, B)
    struct.pack_into("<QQ", lbl, 16, AREA_START, area_blocks)
    lbl[32:48] = uuid.uuid4().bytes
    struct.pack_into("<I", lbl, 508, crc32c(bytes(lbl[:508])))
    write_at(f, p2_first, bytes(lbl))

with open(out_path, "wb") as f:
    write_gpt(f)
    write_fat32_esp(f)
    write_afrivfs2_sparse(f)

slot_mode = "A+B" if include_slot_b else "A-only"
print(
    f"make-cloud-vm: wrote {out_path} ({total_mib} MiB virtual, "
    f"esp={esp_sectors * S >> 20} MiB payload={payload_bytes} B {slot_mode}, "
    f"afrivfs2={p2_sectors * S >> 30} GiB mode={cloud_mode})"
)
PY

if [ "${CLOUD_SKIP_QCOW2:-0}" != "1" ] && command -v qemu-img > /dev/null 2>&1; then
    qemu-img convert -f raw -O qcow2 "$RAW" "$QCOW2"
    echo "make-cloud-vm: converted $QCOW2 ($(stat -c '%s' "$QCOW2" 2> /dev/null || wc -c < "$QCOW2") B)"
fi
