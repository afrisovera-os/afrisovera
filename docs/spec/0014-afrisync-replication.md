# AFR-0014: AfriSync Replicated afrifs V3 Sovereign Storage and Crash-Atomic Encrypted Backup

| | |
|---|---|
| **Status** | **Designed** (Wave 15B Slice W15-2, SC-3) |
| **Version** | 0.1 (2026-11-29) |
| **Editor** | Storage and network engineer, with the chief architect |
| **Vectors** | `docs/spec/vectors/afr0014_vectors.py` (public RFC 7748 test keys only) |
| **Depends on** | AFR-0001 (§7.6, §7.9), AFR-0009 (Noise KK, ChaCha20-Poly1305, framing), AFR-0011 (afrifs V3 CoW, 25% free-space floor), ADR 0007 (ring-3 confinement) |
| **Licence** | Apache-2.0 |

RFC 2119 key words apply. All wire integers are little-endian unless explicitly marked BE.

---

## 1. Motivation and Trust Model

`AFR-0014` specifies `afri-sync`, an unprivileged ring-3 storage replication and crash-atomic encrypted backup protocol for `afrifs` V3 buckets (`/srv/drive/<bucket>`) across mutually pinned AfriSovera OS cluster peers on TCP port `51822`.

**Core Security Guarantees:**
1. **Mutual Authentication and Monotonic Anti-Replay:** Every replication session runs over `Noise_KK_25519_ChaChaPoly_SHA256` (`was_contributory()` enforced) against static X25519 public keys pinned in `/etc/afrihost/cluster/peers.db` (`ScopeKind::ClusterKeys`, `R_READ` only, `vfs_list` refused with `E_PERM`). An 8-byte `u64le(sync_epoch)` pre-handshake link prefix is mixed into the `Noise KK` prologue and verified against `<bucket>/.sync_tmp/epochs.db` (`sync_epoch > 0` and strictly greater than `last_sync_epoch`) so captured manifests cannot roll a replica backward.
2. **Strict Path and Scope Isolation:** `afri-sync` holds `ScopeKind::DriveSync` (`R_READ | R_WRITE`, `/srv/drive`) which permits `.sync_tmp` staging solely under `<bucket>/.sync_tmp` (`epochs.db` or `16..=64` lowercase hex temp files) while rejecting `.tokens.db` and every other dotfile across all VFS calls. `ScopeKind::Drive` (`afri-httpd` WebDAV) continues rejecting and hiding all dot-segments including `.sync_tmp` and `.tokens.db`.
3. **Crash-Atomic Commit and Orphan Sweep:** Incoming `64 KiB` chunks are SHA-256 verified, streamed into `<bucket>/.sync_tmp/<hex_id>` in `4 KiB` `SYS_VFS_WRITE_AT` (`89`) slices, checked against `MANIFEST_ENTRY.file_sha256`, and atomically committed to `<bucket>/<rel_path>` via `SYS_VFS_RENAME` (`93`) with `fs.sync()`. Stale orphan `<bucket>/.sync_tmp/<hex_id>` files (excluding `epochs.db`) are swept via `SYS_VFS_LIST` (`91`) and `SYS_VFS_DELETE` (`90`) on startup and after any disconnect.
4. **25% Volume Floor and Trial Read-Only Enforcement:** Before accepting chunks, the receiver checks `SYS_VFS_STATFS` (`97`) (`(free_blocks - need_blocks) * 4 > area_blocks`), and the kernel enforces the `25%` free-space floor (`E_NOSPC`) and trial-boot read-only refusal (`E_ROFS`).
5. **Bounded Ring-3 Memory:** The receiver processes one `64 KiB` chunk buffer at a time (`State <= 256 KiB`, zeroing `HEAP_BYTES <= 512 KiB`, zero `.data`/`.bss`) and wipes all chunk and key scratch on connection close and exit.

---

## 2. Context Strings, Pre-Handshake `sync_epoch`, and Noise KK Handshake

Registered in `docs/spec/README.md`:
- `AFRISOVERA-SYNC-LINK-V1\0` (24 bytes ASCII including trailing NUL)
- `AFRISOVERA-SYNC-CHUNK-V1\0` (25 bytes ASCII including trailing NUL)

The `Noise_KK_25519_ChaChaPoly_SHA256` handshake prologue is **33 bytes**:

```text
prologue = "AFRISOVERA-SYNC-LINK-V1\0" (24 B) || role_byte (0x01, 1 B) || u64le(sync_epoch) (8 B)
```

Before sending Noise message 1, the initiator sends an **8-byte cleartext `u64le(sync_epoch)` link prefix** followed by `u16le(m1_len) || m1`:

```text
Initiator -> Responder:
  [0..8]   u64le(sync_epoch)
  [8..10]  u16le(m1_len)
  [10..]   Noise KK msg 1

Responder -> Initiator:
  [0..2]   u16le(m2_len)
  [2..]    Noise KK msg 2
```

**Responder Rules:**
1. Parse `sync_epoch = u64le(prefix[0..8])`. If `sync_epoch == 0`, close immediately.
2. Construct the 33-byte `prologue` and run `Handshake::kk_responder(node_sk, eph_sk, expected_peer_pk, &prologue)`. Any bit flip in the 8-byte prefix breaks Noise message 1 AEAD verification immediately.
3. Verify `sync_epoch > last_sync_epoch` for `(bucket, peer_pk)` from `<bucket>/.sync_tmp/epochs.db`. If stale, send `0x24 COMMIT_ACK` with status `5` (`StaleEpoch`) or `0x06 SYNC_CLOSE` (`0x08`) and close without mutating any file.
4. Once `SYNC_HELLO` is validated, persist the new `sync_epoch` to `<bucket>/.sync_tmp/epochs.db` (`fs.sync()`) before accepting manifest writes.

---

## 3. Wire Protocol Records (`0x20..=0x25`, `0x06`)

All post-handshake records travel inside `u16le(ct_len) || ChaCha20Poly1305(pt)` frames with plaintext length `1..=16,384` bytes. Byte `0` is `type`.

- **Chunk & Batch Limits:** `CHUNK_SIZE = 65_536` bytes (`64 KiB`), maximum `256` files per batch, maximum `256` chunks (`16 MiB`) per file.
- **Bucket Name:** `1..=32` bytes of `[a-z0-9_-]`.
- **Relative Path (`rel_path`):** `1..=128` bytes UTF-8, no control bytes (`0x00..=0x1F`, `0x7F`), no `\`, no leading or trailing `/`, no empty segment, `<= 5` segments, and MUST reject `.`, `..`, `.sync_tmp`, `.tokens.db`, or ANY segment starting with `.`.

| Type | Name | Direction | Body Layout |
|---|---|---|---|
| `0x06` | `SYNC_CLOSE` | Either | `u8 reason` (`0x00` Normal, `0x01` NoiseFailure, `0x02` Malformed, `0x07` Unauthorized, `0x08` StaleEpoch) |
| `0x20` | `SYNC_HELLO` | Both | `u8 proto_ver (1)`, `u8 flags` (bit 0 = `seal_at_rest`), `u64le sync_epoch` (`> 0`), `u64le free_blocks`, `u64le area_blocks`, `u8 bucket_len (1..=32)`, `bucket_name` |
| `0x21` | `MANIFEST_ENTRY` | Initiator -> Responder | `u16le file_idx`, `u8 rel_len (1..=128)`, `rel_path`, `u64le total_size`, `[u8; 32] file_sha256`, `u16le n_chunks (0..=256)`, `n_chunks * [u8; 32] chunk_hashes` |
| `0x22` | `CHUNK_WANT` | Responder -> Initiator | `u16le file_idx`, `u16le chunk_idx` |
| `0x23` | `CHUNK_DATA` | Initiator -> Responder | `u16le file_idx`, `u16le chunk_idx`, `u16le slice_off`, `u16le slice_len (1..=16000)`, `u32le total_chunk_len (1..=65536)`, `bytes[slice_len]` |
| `0x24` | `COMMIT_ACK` | Responder -> Initiator | `u16le file_idx`, `u8 status` (`0 = OK`, `1 = NoSpace25Pct`, `2 = ReadOnly`, `3 = HashMismatch`, `4 = Inval`, `5 = StaleEpoch`) |
| `0x25` | `SYNC_DONE` | Both | (empty body) |

**Delta Sync Semantics:** On receiving `MANIFEST_ENTRY`, the responder computes existing chunk SHA-256 digests of `<bucket>/<rel_path>` (if present, unsealing `AFRI_SYNC_CHUNK_V1` chunks first when `seal_at_rest` is enabled) and emits `CHUNK_WANT` strictly for chunk indices whose SHA-256 differs or is missing.

---

## 4. At-Rest Chunk Sealing (`AFRI_SYNC_CHUNK_V1`)

When `seal_at_rest` (flag bit 0) is enabled on a backup bucket, each `<= 64 KiB` plaintext chunk is sealed independently with a fresh `96`-bit `nonce12` drawn from `SYS_RANDOM_FILL` (`77`, fail-closed `E_NOSOURCE`):

```text
Record = "AFSC" (4 B)
      || version (u8 = 1)
      || chunk_idx (u32le)
      || nonce12 ([u8; 12])
      || ChaCha20Poly1305(
             key = backup_seal_key ([u8; 32]),
             nonce = nonce12,
             aad = "AFRISOVERA-SYNC-CHUNK-V1\0" || bucket || "\0" || rel_path || u32le(chunk_idx) || plain_sha256,
             plaintext = chunk_bytes
         )
```

Total sealed record size is `21 + plain_len + 16 = plain_len + 37` bytes. Any modification to `bucket`, `rel_path`, `chunk_idx`, `plain_sha256`, `nonce12`, or ciphertext causes AEAD tag verification to fail immediately.

---

## 5. Test Vectors

Self-checking Python vectors live in `docs/spec/vectors/afr0014_vectors.py`, using RFC 7748 test keys only:
1. `Noise_KK_25519_ChaChaPoly_SHA256` handshake with 8-byte `sync_epoch` prefix and 33-byte prologue `"AFRISOVERA-SYNC-LINK-V1\0" || 0x01 || u64le(sync_epoch)`.
2. `64 KiB` chunk manifest hashing (`512 KiB`, `8` chunks) and delta diff emitting strictly `1` `CHUNK_WANT` when `1` chunk mutates.
3. `AFRI_SYNC_CHUNK_V1` seal and open round-trip with bound AAD, plus negative tampered ciphertext/AAD tag rejection (`InvalidTag`).
4. Monotonic `sync_epoch` anti-replay checks (`0` and `<= last_sync_epoch` -> `StaleEpoch`).
5. Path traversal and dotfile rejection (`../etc/shadow`, `.sync_tmp/x`, `.tokens.db`).
