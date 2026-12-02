# AFR-0013: AfriCloud One-Step Node Pairing and Rotating LAN Beacon Discovery

| | |
|---|---|
| **Status** | **Implemented** (Wave 15A Slice W15-1, SC-2) |
| **Version** | 0.1 (2026-11-29) |
| **Editor** | Network engineer, with the chief architect |
| **Vectors** | `docs/spec/vectors/afr0013_vectors.py` (public RFC 7748 test keys only) |
| **Depends on** | AFR-0001 (§7.6, §7.9), AFR-0009 (Noise XX/KK, ChaCha20-Poly1305), ADR 0007 (ring-3 confinement) |
| **Design** | Wave 15 Stage Plan (§1, SC-2) |
| **Licence** | Apache-2.0 |

RFC 2119 key words apply. Integer endianness is explicit on every wire field.

---

## 1. Threat Model and Security Guarantees

An AfriCloud node on a local network needs one-step onboarding (`africloud pair` on an existing cluster node, `africloud join <code>` on a joining node) without exchanging raw keys over the air and without broadcasting hostnames or node identities on UDP `:51821`.

**Core Security Guarantees:**
1. **Zero Cleartext Node Identity or Hostname on UDP `:51821`:** Discovery beacons transmit only version, flags, `epoch_lsb`, an 8-byte CSPRNG nonce, an 8-byte rotating HMAC tag, and the TCP cluster port. Passive observers on the LAN see rotating pseudorandom bytes every epoch/packet with zero device names, hostnames, MAC overlays, or static public keys.
2. **Active LAN MITM Resistance via Transcript + Static-Key Confirmation Binding:** Both peers derive `confirm_key` using HKDF-SHA256 from the Noise XX `handshake_hash` (`h`), the ordered static X25519 public keys `(pk_i, pk_r)`, and the normalized Crockford Base32 pairing code. Directional confirmations (`PAIR_COMMIT` and `PAIR_ACK`) are authenticated over `(h || pk_i || pk_r)` and verified in constant time. An active MITM splitting the Noise XX handshake cannot equalize `(h, pk_i, pk_r)` across both halves and gets zero confirmation oracles.
3. **High-Entropy Ephemeral Pairing Code & Online Rate-Limiting:** Codes are generated exclusively from `SYS_RANDOM_FILL` (`77`, fail-closed `E_NOSOURCE`) with `40` bits of entropy (`8` Crockford Base32 characters, formatted `XXXX-XXXX`), expire after `120 s` (`SYS_CLOCK_MONOTONIC` `79`), and are consumed on the first `PAIR_ACK`. Every failed `PAIR_COMMIT` or malformed handshake imposes an immediate `5 s` monotonic backoff, and `3` failures per boot/epoch wipe the code and lock out `join_mode` for `300 s`.
4. **Fail-Closed `Noise KK` After Pairing:** When `join_mode` is off, responders reject `Noise XX` before emitting `m2` and accept only pinned static peers from `/etc/afrihost/cluster/peers.db` over `Noise_KK_25519_ChaChaPoly_SHA256`.
5. **Ring-3 Key Confinement & `node.sk` Seal-Once Immutability:** `userland/afri-pair` runs in CPL 3 under `ADR 0007` with `ScopeKind::ClusterKeysWrite`. Both `ClusterKeys` and `ClusterKeysWrite` reject `vfs_list` (`91`) with `E_PERM`. Ring-3 writes/deletes/renames are restricted to `peers.db`, `epoch.dat`, and `cluster.conf`, plus create-once `node.sk`; once `node.sk` exists, any overwrite, delete, or rename of `node.sk` returns `E_ROFS`.

---

## 2. Context Strings and Ephemeral Code Format

### 2.1 Registered Context Strings

Registered in `docs/spec/README.md`:
- `AFRISOVERA-CLOUD-LINK-V1\0` (25 bytes ASCII including NUL): Noise handshake prologue prefix.
- `AFRISOVERA-CLOUD-BEACON-V1\0` (27 bytes ASCII including NUL): rotating LAN discovery beacon HMAC label.
- `AFRISOVERA-CLOUD-PAIR-SAS-V1\0` (29 bytes ASCII including NUL): HKDF-SHA256 `confirm_key` info prefix.
- `AFR-0013-CONFIRM-I\0` (19 bytes ASCII including NUL): initiator `PAIR_COMMIT` MAC label.
- `AFR-0013-CONFIRM-R\0` (19 bytes ASCII including NUL): responder `PAIR_ACK` MAC label.

### 2.2 Ephemeral Pairing Code (`>= 40` bits)

- **Alphabet (32 characters, 5 bits per character):** `0123456789ABCDEFGHJKMNPQRSTVWXYZ` (Crockford Base32, omitting `I`, `L`, `O`, `U`).
- **Length:** `8` characters (`8 * 5 = 40` bits of CSPRNG entropy from `SYS_RANDOM_FILL`), displayed as `XXXX-XXXX` (9 ASCII bytes with `-`).
- **Generation:** Reject any entropy byte extraction via CSPRNG failure (`E_NOSOURCE`). Map 5 bytes (`40` bits) or 8 random bytes masked with `& 0x1F` (uniform over 32-char alphabet, zero modulo bias since `256 % 32 == 0`).
- **Normalization (`normalize_code`):** Strip ASCII spaces, tabs, and `-`; map lowercase `a..z` to uppercase `A..Z`; validate every character belongs to the 32-character Crockford alphabet; require exact normalized length `8`. Reject ambiguous letters (`I`, `L`, `O`, `U`), wrong length, or punctuation.
- **Lifecycle:** Valid for at most `120_000_000_000 ns` (`120 s`) on `SYS_CLOCK_MONOTONIC` (`79`). Consumed and zeroized immediately when the first `PAIR_ACK` is issued.

---

## 3. Rotating LAN Discovery Beacon (UDP `:51821`)

### 3.1 Wire Layout (Fixed `22` Bytes)

```text
Offset  Size  Field      Encoding
------  ----  ---------  -----------------------------------------------
0       1     version    0x01
1       1     flags      bit 0 = join_mode, bit 1 = ai_worker_ready, bits 2..7 = 0
2       2     epoch_lsb  u16le((epoch_60s & 0xFFFF))
4       8     nonce8     [u8; 8] fresh CSPRNG nonce per beacon emission
12      8     tag8       [u8; 8] truncated HMAC-SHA256 tag
20      2     tcp_port   u16le (default 4400, MUST be != 0)
```

### 3.2 Tag Computation and Replay Defense

Let `epoch_60s = unix_timestamp_secs / 60`.
Let `beacon_key: [u8; 32]` be:
- `SHA-256(normalized_code)` (8 uppercase ASCII bytes) when discovering/joining via `africloud join <code>` in join mode.
- `cluster_beacon_key` (`[u8; 32]` persisted in `cluster.conf`) when advertising/discovering an already paired cluster.

```text
beacon_input = "AFRISOVERA-CLOUD-BEACON-V1\0" (27 B)
            || u64be(epoch_60s)              (8 B)
            || nonce8                        (8 B)
            || flags                         (1 B)
            || u16le(tcp_port)               (2 B)   // total 46 bytes

tag8 = HMAC-SHA256(beacon_key, beacon_input)[0..8]
```

**Verification rules:**
1. Exact packet length MUST be `22` bytes; `version` MUST be `0x01`; `flags & !0x03` MUST be `0`; `tcp_port` MUST be `!= 0`.
2. Evaluate candidate windows `cand` in `[epoch_60s, epoch_60s.saturating_sub(1), epoch_60s.saturating_add(1)]`. A candidate matches only if `(cand & 0xFFFF) as u16 == epoch_lsb` AND `ct_eq(tag8, HMAC-SHA256(beacon_key, ...)[0..8])`.
3. Check `(nonce8, epoch_lsb)` against a bounded `64`-entry FIFO replay cache (`BeaconReplayCache`). Reject any previously seen pair. Insert accepted `(nonce8, epoch_lsb)` into the cache.
4. UDP `:51821` broadcasts are admitted only on `Zone::Lan` (`255.255.255.255` and directed RFC 1918 subnet broadcast) and dropped by `AfriWall` and `virtio` on `Zone::Wan`, `Zone::Guest` (`VLAN 20`), `Zone::IoT` (`VLAN 30`), and `0.0.0.0`.

---

## 4. Noise Handshake and Confirmation Binding

### 4.1 30-Byte Handshake Prologue

Both `Noise_XX_25519_ChaChaPoly_SHA256` (pairing) and `Noise_KK_25519_ChaChaPoly_SHA256` (pinned peer sessions) use the exact 30-byte prologue:

```text
prologue = "AFRISOVERA-CLOUD-LINK-V1\0" (25 B)
        || transport_byte              (1 B: 0x03 LAN, 0x04 WAN)
        || u32be(epoch_window_lo32)    (4 B: (epoch_60s & 0xFFFFFFFF) as u32)
```

In `Noise XX`, the joiner constructs the prologue using the `matched_epoch_60s` recovered from the verified beacon; the responder checks `[epoch_60s, epoch_60s - 1, epoch_60s + 1]` when reading `m1` / `m3` (or uses the window matching `m1` AEAD if non-empty, or `m3` since `m1` in `Noise XX` has `k = None` and `m3` mixes `prologue` into `h`). Wait: `Noise XX` mixes `prologue` into `h` BEFORE `m1`, so the responder attempts `[now_epoch, now_epoch - 1, now_epoch + 1]` and finds which `epoch_60s` yields a valid `m2`/`m3` decrypt!

### 4.2 Static-Key + Transcript SAS Confirmation Derivation

Once `Noise XX` completes (`m1`, `m2`, `m3` with `was_contributory()` / non-zero DH enforced on every X25519 operation):
- `h: [u8; 32]` = Noise `handshake_hash` after `m3` (before `split()`).
- `pk_i: [u8; 32]` = initiator static X25519 public key.
- `pk_r: [u8; 32]` = responder static X25519 public key.
- Enforce `!ct_eq(pk_i, pk_r)` and reject all-zero keys.

Compute HKDF-SHA256 (RFC 5869, `L = 32`):

```text
info = "AFRISOVERA-CLOUD-PAIR-SAS-V1\0" (29 B) || pk_i (32 B) || pk_r (32 B)   // 93 bytes
prk  = HMAC-SHA256(key = h, msg = normalized_code)
confirm_key = HMAC-SHA256(key = prk, msg = info || 0x01)
```

Compute directional confirmation MACs (`115` bytes input each):

```text
confirm_i = HMAC-SHA256(confirm_key, "AFR-0013-CONFIRM-I\0" || h || pk_i || pk_r)
confirm_r = HMAC-SHA256(confirm_key, "AFR-0013-CONFIRM-R\0" || h || pk_i || pk_r)
```

- Initiator sends `PAIR_COMMIT(confirm_i)` over the `Noise XX` transport cipher.
- Responder verifies `ct_eq(received_confirm_i, confirm_i)` FIRST, enforces rate limits on mismatch, and only if equal checks expiry, consumes the pairing code, persists the peer to `/etc/afrihost/cluster/peers.db`, replies `PAIR_ACK(confirm_r)` followed by `CLUSTER_INFO(...)`.
- Initiator verifies `ct_eq(received_confirm_r, confirm_r)` in constant time before persisting the responder peer and `cluster_beacon_key`.

### 4.3 Transport Frames (`0x20..=0x25`)

Every post-handshake frame is `u16le(ct_len) || ChaCha20Poly1305(pt)` (`1 <= pt.len() <= 1024`):

| Type | Name | Direction | Body Layout |
|---|---|---|---|
| `0x20` | `PAIR_COMMIT` | Initiator -> Responder | `confirm_i: [u8; 32]` |
| `0x21` | `PAIR_ACK` | Responder -> Initiator | `confirm_r: [u8; 32]` |
| `0x22` | `CLUSTER_INFO` | Responder -> Initiator | `cluster_id: [u8; 16]`, `beacon_key: [u8; 32]`, `peer_role: u8` (`1`=host, `2`=node), `caps: u16le` |
| `0x23` | `PAIR_REJECT` | Responder -> Initiator | `reason: u8` (`1`=BadConfirm, `2`=Expired, `3`=LockedOut, `4`=JoinOff, `5`=Malformed) |
| `0x24` | `CLUSTER_PING` | Either | `seq: u64le`, `uptime_ms: u64le` |
| `0x25` | `CLUSTER_PONG` | Either | `seq: u64le`, `uptime_ms: u64le` |

---

## 5. Online Rate-Limiting, Lockout, and Storage Schema

1. **Backoff and Lockout (`afri-pair`):**
   - Every failed `PAIR_COMMIT` or malformed `Noise XX` handshake increments `fail_count`, sleeps/refuses new pairing handshakes until `now_ns + 5_000_000_000` (`5 s` backoff), and records the failure timestamp.
   - Reaching `fail_count >= 3` per boot or pairing epoch immediately zeroizes the active ephemeral code, sets `join_mode = false`, and sets `lockout_until_ns = now_ns + 300_000_000_000` (`300 s`). New `africloud pair` requests MUST refuse while locked out or require waiting out the lockout window.
   - When `join_mode` is false, `afri-pair` refuses `Noise XX` before `m2` and authenticates only pinned `Noise KK` peers from `/etc/afrihost/cluster/peers.db`.

2. **Cluster Files Under `/etc/afrihost/cluster`:**
   - `node.sk`: raw `32`-byte X25519 static secret scalar. Kernel-seeded or create-once from `SYS_RANDOM_FILL`; immutable (`E_ROFS` on overwrite, delete, or rename once present).
   - `cluster.conf`: ASCII line `v1 <32_hex_cluster_id> <64_hex_beacon_key> <role_u8>\n`.
   - `peers.db`: ASCII lines `v1 <64_hex_peer_pk> <ipv4> <tcp_port> <last_epoch_u64> <4_hex_caps>\n` (max `32` peers).
   - `epoch.dat`: decimal or 8-byte binary monotonic anti-rollback epoch marker.
