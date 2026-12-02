# AFR-0001 — Mansa system-call and capability ABI

| | |
|---|---|
| **Status** | **Implemented (v0, two dialects)**; v1 unified ABI **Designed** |
| **Version** | 0.1 (describes code at commit `485b863`, 2026-11-08) |
| **Editor** | Chief architect |
| **Code** | `kernel/src/process.rs`, `kernel/src/exceptions.rs` (AArch64); `kernel/src/pc/proc.rs`, `pc/user.rs`, `pc/cpu.rs`, `pc/mmu.rs` (x86-64); `userland/rustapp`, `userland/niavm` |
| **Suites** | `fault`, `sleep-syscall`, `sgi-el0`, `pc-ring3`, `pc-ipc`, `pc-userland` |
| **Licence** | Apache-2.0 |

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in RFC 2119.

---

## 1. Motivation

Mansa is specified as a capability microkernel (ADR 0001, ADR 0004): user code holds no authority except
the capabilities it is handed, and reaches the kernel only through a small, fixed set of system calls.
That boundary is the single most important interface in the system — every other spec (Asili drivers,
Nia, AfriIDL) is layered on it — and until now it existed only as code. This document:

1. records **v0** exactly as built, on both architectures, including where the two differ;
2. states the invariants a v0 caller may rely on and the ones it may not;
3. defines **v1**, a single architecture-neutral ABI, as the target the code converges to.

## 2. Scope and status summary

| Area | Built (v0) | Designed (v1) |
|---|---|---|
| Kernel entry, registers, return | Yes, both architectures | Unchanged except dedicated error codes |
| Syscall numbers | Yes, **different on ARM and x86** | One table for both |
| Capabilities | 4 slots per process, IPC endpoint rights SEND/RECV, granted at spawn by the kernel | Handle table, rights mask, derive/transfer/revoke, object types beyond endpoints |
| IPC | One endpoint, one `u64` per message, synchronous | Channels carrying bytes + handles, call/reply, shared-memory objects |
| Address spaces | Fixed layout, flat binaries | Same layout + an ELF-subset loader |
| Errors | One value: `EPERM = u64::MAX` | Small negative error set (§7.2) |

Everything in v1 is **designed, not built**. A v1 implementation is conformant only when the test vectors of
§10.2 pass on both architectures.

## 3. Terminology

- **Process** — one user address space plus one thread of control (v0 has no multi-threaded processes).
- **Handle** — a small integer naming a slot in the calling process's capability table.
- **Capability** — the kernel-held record a handle names: `{valid, object, rights}`. User code never sees
  the record, only the handle; a handle is meaningless in another process.
- **Endpoint** — the kernel object IPC messages pass through.
- **Word** — 64 bits on both architectures.

## 4. Kernel entry and the register convention (v0, normative)

### 4.1 Entry instruction

| | AArch64 | x86-64 |
|---|---|---|
| User privilege | EL0 | CPL 3 |
| Entry | `svc #0` | `int 0x80` (IDT gate 0x80, type/attr `0xEE`, the only DPL-3 gate) |
| Kernel side | lower-EL synchronous vector (+0x400) → `svc_entry`; `ESR_EL1.EC == 0x15` identifies an SVC | `isr_common` → `TrapFrame`; vector 0x80 → `proc::syscall` (or `user::syscall` when no process table is active) |
| Fast path | — | `SYSCALL`/`SYSRET` are **not** used in v0 |

The `svc` immediate MUST be 0. Callers MUST NOT rely on any other immediate being ignored.

### 4.2 Registers

| Role | AArch64 | x86-64 |
|---|---|---|
| Syscall number | `x8` | `rax` |
| Argument 0…5 | `x0 x1 x2 x3 x4 x5` | `rdi rsi rdx rcx r8 r9` |
| Return value | `x0` | `rax` |
| Preserved by the kernel | every GPR except `x0`, plus SP_EL0, ELR, SPSR | every GPR except `rax` |

Note the x86-64 argument 3 is `rcx`, not `r10` as in the Linux `syscall` ABI; this is possible because
v0 uses `int 0x80`, which does not clobber `rcx`. **A v1 move to `SYSCALL` MUST move argument 3 to `r10`**
(SYSCALL overwrites `rcx` with the return RIP and `r11` with RFLAGS).

### 4.3 Return values and errors (v0)

There is exactly one error value:

```
EPERM = 0xFFFF_FFFF_FFFF_FFFF   (u64::MAX)
```

It is returned for: an unknown syscall number; a handle out of range, invalid, or lacking the right; (x86)
a user buffer outside the caller's mapped user range. A syscall whose valid result could be `u64::MAX`
(e.g. `RECV` of a message whose value is `u64::MAX`) is **ambiguous in v0**; senders SHOULD NOT send
`u64::MAX`. v1 fixes this (§7.2).

### 4.4 Faults are not syscalls

Any other synchronous exception from user mode (data/instruction abort, undefined instruction, #PF, #GP,
#UD, #DE, …) terminates the process: ARM marks it `Dead`; x86 calls `proc::fault` (or, single-task mode,
returns `KILLED = 1<<63 | vector` to the launcher). The kernel MUST continue running other processes.
Suites: `fault`, `pc-ring3`.

## 5. System-call tables (v0, as built)

### 5.1 AArch64 (`kernel/src/process.rs`)

| # | Name | Arguments | Returns | Capability check |
|---|---|---|---|---|
| 0 | `SYS_DEBUG` | x0 = value | 0; value printed to the kernel log | none |
| 1 | `SYS_SEND` | x0 = handle, x1 = message word | 0, or EPERM | handle MUST carry `RIGHT_SEND` |
| 2 | `SYS_RECV` | x0 = handle | the message word, or EPERM | handle MUST carry `RIGHT_RECV` |
| 3 | `SYS_EXIT` | — (exit code not read) | does not return | none |
| 4 | `SYS_YIELD` | — | 0 | none |
| 5 | `SYS_WIN_CREATE` | x0 = width, x1 = height | window id | **none (gap)** |
| 6 | `SYS_WIN_FILL` | wid, x, y, w, h, colour | 0 | **none (gap)** |
| 7 | `SYS_WIN_PRESENT` | — | 0 | **none (gap)** |
| 8 | `SYS_GETPID` | — | process index | none |
| 9 | `SYS_WIN_TEXT` | wid, x, y, char, colour | 0 | **none (gap)** |
| 10 | `SYS_WIN_GETKEY` | — | key code (busy-polls) | **none (gap)** |
| 11 | `SYS_PUTC` | char | 0 | none |
| 12 | `SYS_TIME` | — | seconds from the PL031 RTC | none |
| 13 | `SYS_AI` | prompt_ptr, len (≤128), out_ptr, out_cap (≤256) | reply length | **none (gap)**; pointers **not range-checked** (see §8.2) |
| 14 | `SYS_SPEAK` | text_ptr, len (≤160) | 0 | **none (gap)**; pointer **not range-checked** |
| 15 | `SYS_SLEEP` | milliseconds (capped 5000) | milliseconds actually slept | none |
| 16 | `SYS_SGI_ARM` | — | 0 | none — diagnostic probe, MUST be removed in v1 |
| 17 | `SYS_SGI_READ` | — | count | none — diagnostic probe, MUST be removed in v1 |

### 5.2 x86-64, multi-process (`kernel/src/pc/proc.rs`)

| # | Name | Arguments | Returns | Capability check |
|---|---|---|---|---|
| 0 | `SYS_EXIT` | rdi = exit code (logged) | does not return | none |
| 1 | `SYS_PRINT` | rdi = value | 0 | none |
| 3 | `SYS_SEND` | rdi = handle, rsi = message word | 0, or EPERM | `RIGHT_SEND` |
| 4 | `SYS_RECV` | rdi = handle | message word, or EPERM | `RIGHT_RECV` |
| 5 | `SYS_PREEMPTED` | — | timer slices this process has lost | none |
| 8 | `SYS_GETPID` | — | process index | none |
| 11 | `SYS_PUTC` | char | 0 | none |
| 12 | `SYS_TIME` | — | seconds from the CMOS RTC | none |
| 13 | `SYS_AI` | as ARM | as ARM | none; pointers checked by `user_range()` |
| 14 | `SYS_SPEAK` | as ARM | 0 (text printed, not spoken) | none; pointer checked |
| 15 | `SYS_SLEEP` | as ARM | as ARM | none |
| 20–24 | `WIN_CREATE`, `WIN_FILL`, `WIN_PRESENT`, `WIN_TEXT`, `WIN_GETKEY` | as ARM 5, 6, 7, 9, 10 | as ARM | **none (gap)** |

### 5.3 x86-64, single-task mode (`kernel/src/pc/user.rs`)

Used by `pc-ring3` before the process table exists: `0 SYS_EXIT` (honoured only from CPL 3),
`1 SYS_PRINT`, `2 SYS_WHOAMI` (returns CPL, i.e. 3). A faulting task returns `KILLED | vector`
(`KILLED = 1 << 63`) to the launcher.

### 5.4 Divergence (why v1 exists)

| Call | ARM # | x86 # |
|---|---|---|
| EXIT | 3 | 0 |
| SEND | 1 | 3 |
| RECV | 2 | 4 |
| print/debug | 0 `DEBUG` | 1 `PRINT` |
| YIELD | 4 | — |
| PREEMPTED | — | 5 |
| window calls | 5, 6, 7, 9, 10 | 20–24 |

The same user binary therefore cannot run on both kernels even when its machine code is otherwise
portable (`userland/niavm` selects numbers by `cfg(target_arch)`). Nia `.wasm` apps are unaffected
because they never issue syscalls (AFR-0003).

## 6. Capabilities and IPC (v0, as built)

### 6.1 Capability record

```rust
// AArch64 (process.rs)            // x86-64 (pc/proc.rs)
struct Cap {                       struct Cap {
    valid:  bool,                      valid:    bool,
    obj:    usize, // endpoint index     endpoint: usize,
    rights: u8,                        rights:   u8,
}                                  }
const N_CAPS: usize = 4;           const N_CAPS: usize = 4;
const RIGHT_SEND: u8 = 1 << 0;     const RIGHT_SEND: u8 = 1;
const RIGHT_RECV: u8 = 1 << 1;     const RIGHT_RECV: u8 = 2;
```

Rights byte layout (v0):

```
 bit  7 6 5 4 3 2 1 0
      0 0 0 0 0 0 R S      S = SEND, R = RECV, bits 2..7 reserved, MUST be 0
```

- **Handle** = index into the per-process `caps[N_CAPS]` array; valid handles are 0..3.
- **Grant**: only the kernel grants, at process creation (ARM `grant(idx, handle, obj, rights)`; x86
  `spawn(code, caps: &[(endpoint, rights)])`, where list position becomes the handle). There is no
  syscall to create, copy, transfer, inspect or revoke a capability.
- **Check**: ARM requires `(rights & need) == need`; x86 requires `(rights & need) != 0`. With single-bit
  needs the two are equivalent; v1 MUST use the ARM form (all requested bits).
- **Revoke**: none. A capability ends when its process slot is reused.

### 6.2 Endpoint and message

v0 has exactly **one endpoint** per kernel and a message is exactly **one 64-bit word**.

ARM — synchronous rendezvous (`Endpoint { sender: Option<usize>, sender_msg: u64, receiver: Option<usize> }`):

```
            SEND(h, m)                                   RECV(h)
 ┌──────────────┐ receiver waiting? ──yes──► deliver m to receiver, receiver → Ready, return 0
 │ Running      │ ──no──► sender → BlockedSend(m) ──(RECV arrives)──► Ready, SEND returns 0
 └──────────────┘
 ┌──────────────┐ sender waiting? ──yes──► take m, sender → Ready, RECV returns m
 │ Running      │ ──no──► receiver → BlockedRecv ──(SEND arrives)──► Ready, RECV returns m
 └──────────────┘
```

At most one blocked sender and one blocked receiver can exist; a second blocked sender is a v0
limitation (it is never exercised by the suites).

x86-64 — one-slot buffered (`Endpoint { full: bool, value: u64 }`): SEND first hands the value to *any*
process in `BlockedRecv` (writing its saved `rax`); otherwise it fills the slot; if the slot is full the
sender blocks with the value pending. RECV empties the slot (refilling it from one blocked sender) or
blocks. When no process is runnable and some are blocked, the kernel reports
`blocked forever on IPC -- deadlock`.

**Process states** (both architectures):

```
          spawn                         SEND/RECV must wait
  (free) ───────► Ready ◄──────────────► Running ───────────────► BlockedSend / BlockedRecv
                    ▲   schedule / yield /                              │
                    │   timer preemption                                │ peer arrives
                    └───────────────────────────────────────────────────┘
  Running ── SYS_EXIT ──► Exited          Running ── fault ──► Dead
```

### 6.3 Address-space layout (v0)

| | AArch64 | x86-64 |
|---|---|---|
| Page/granule | 4 KiB granule, 39-bit VA, user regions as 2 MiB blocks | 4 KiB pages, 4-level |
| Code base / entry | `0x8000_0000`, EL0 R-X | `USER_BASE = 0x0000_0100_0000_0000`, up to 16 pages, R-only, padded with `0xCC` |
| Data | in the stack block | `USER_BASE + 0x2_0000`, one RW page |
| Stack | block at `0x8020_0000`, top `0x8040_0000`, RW, XN | 16 pages ending at `USER_BASE + 0x4_0000` |
| Optional MMIO window | `0x8060_0000` → PA `0x0900_0000` (Device memory) when spawned with `mmio` | — |
| Max user processes | 5 + idle | table size in `pc/proc.rs` |
| Kernel stack per process | 16 KiB from the kernel heap | from the shared heap |
| Executable format | **flat binary**, entered at offset 0 | **flat binary**, entered at offset 0 |

The linker scripts place `_start` at `0x8000_0000` (`userland/*/linker.ld`) and `0x100_0000_0000`
(`linker-x86_64.ld`). There is no ELF loader in v0.

## 7. Mansa ABI v1 (Designed — not built)

### 7.1 Entry

- AArch64: unchanged (`svc #0`, `x8`, `x0..x5`, return `x0`).
- x86-64: `SYSCALL`/`SYSRET` with number in `rax`, arguments `rdi rsi rdx r10 r8 r9`, return `rax`;
  `int 0x80` MAY be kept as a slow path with the v0 register order for one release, then removed.

### 7.2 Errors

Return values are signed. `0 ≤ r < 2^63` is success; `r ∈ [-4095, -1]` is an error. Defined errors:

| Value | Name | Meaning |
|---|---|---|
| -1 | `E_PERM` | handle valid but lacks the right |
| -2 | `E_BADHANDLE` | handle out of range or empty slot |
| -3 | `E_NOSYS` | unknown syscall number |
| -4 | `E_FAULT` | a user pointer is unmapped, not user, or wraps |
| -5 | `E_INVAL` | an argument is out of range |
| -6 | `E_NOMEM` | kernel cannot allocate the object |
| -7 | `E_WOULDBLOCK` | non-blocking variant would have blocked |
| -8 | `E_PEERCLOSED` | the other end of a channel is gone |
| -9 | `E_TOOBIG` | message exceeds the channel limits |
| -10 | `E_CANCELED` | the wait was ended by a close request on the caller's window (v0.5, §7.6) |
| -11 | `E_NOROUTE` | no route on the local network: no address from the router, or the next hop did not answer (v0.5, §7.6; added with S4, for the architect's confirmation) |
| -12 | `E_NOSOURCE` | no healthy strong entropy source: the call fails closed and its buffer is left untouched (v0.5, §7.6, `random_fill`) |
| -32 to -63 | file errors | reserved for AFR-0011 §11.6: file error code c is returned as `-(31 + c)` (Designed, step V6, §7.9) |

Message payloads are delivered through user buffers, never through the return register, so a payload
can no longer collide with an error.

### 7.3 Unified call table

| # | Name | Arguments | Result |
|---|---|---|---|
| 0 | `exit` | code | — |
| 1 | `yield` | — | 0 |
| 2 | `debug_write` | ptr, len | bytes written (debug builds only) |
| 3 | `clock_get` | clock id (0 = monotonic ns, 1 = UTC s) | value |
| 4 | `sleep` | ns | ns slept |
| 8 | `handle_close` | h | 0 |
| 9 | `handle_dup` | h, rights (subset) | new handle |
| 10 | `handle_info` | h, out_ptr (16 B: type u32, rights u32, koid u64) | 0 |
| 16 | `channel_create` | out_ptr (2 × u32 handles) | 0 |
| 17 | `channel_write` | h, bytes_ptr, bytes_len, handles_ptr, handles_n | 0 |
| 18 | `channel_read` | h, bytes_ptr, bytes_cap, handles_ptr, handles_cap → (out sizes in a 2 × u32 at bytes_ptr-header, see §7.5) | 0 |
| 19 | `channel_call` | h, wr_args_ptr, rd_args_ptr, timeout_ns | 0 |
| 24 | `wait_one` | h, signals, timeout_ns | observed signals |
| 32 | `vmo_create` | size | handle |
| 33 | `vmo_map` | vmo h, offset, len, prot | user address |
| 34 | `vmo_unmap` | addr, len | 0 |
| 40 | `irq_wait` | irq h | 0 (Asili, AFR-0002) |
| 41 | `mmio_map` | mmio h | user address (Asili) |
| 42 | `dma_alloc` | size, out_ptr (device address u64) | vmo handle (Asili) |
| 48 | `process_spawn` | image vmo h, handles_ptr, handles_n | process handle |

Window, AI and speech calls leave the syscall table in v1: they become channel protocols served by
user-space services (Tonga, Asili AI, Asili voice) and declared in AfriIDL (AFR-0004). An app reaches them
only if it holds a channel handle to that service — that is what makes the permission real.

### 7.4 Rights (v1, 32-bit)

```
bit  0 READ       1 WRITE      2 EXECUTE    3 MAP
bit  4 DUPLICATE  5 TRANSFER   6 SIGNAL     7 WAIT
bit  8 SEND (≡ v0 RIGHT_SEND)   9 RECV (≡ v0 RIGHT_RECV)
bit 10 CREATE (make a name in a folder, AFR-0011 §11.2)
bit 11 LIST   (read a folder's names, AFR-0011 §11.2)
bit 12..31 reserved, MUST be 0 on input, MUST be ignored on output by v1 callers
```

`handle_dup` MUST NOT widen rights. A handle sent in a message is **moved** (it leaves the sender's table)
and MUST carry `TRANSFER`. Closing the last handle to an object destroys it; a channel peer then observes
`E_PEERCLOSED`.

**Revocation** is by closing: a service that wants revocable delegation hands out a handle to an
intermediate channel it controls and closes that channel to revoke (the Zircon model). No global revoke
syscall is defined in v1.

### 7.5 Channel message limits

- At most **65 536 bytes** and **64 handles** per message.
- `channel_read` with a too-small buffer returns `E_TOOBIG` and leaves the message queued; the required
  sizes are written to the first 8 bytes of `bytes_ptr` (u32 bytes, u32 handles, little-endian).
- A channel queue holds at most 64 messages; a write to a full queue returns `E_WOULDBLOCK`.
- Message bodies are AfriIDL-encoded (AFR-0004 §5).

### 7.6 v0.5: the Dira subset (Designed, being built, 14 Nov 2026)

The calls Dira needs to leave the kernel (Dira M3, DIRA_M3_PLAN.md; the architect's verdict, ARCHITECT_REVIEWS 14 Nov
"Dira M3"), taken from v1 ahead of the rest of it, so that v1 replaces the kernel side and nothing in a program built
on them changes. PC first (ring 3, `pc/proc.rs`); ARM with its own plan.

**Entry and errors.** The v0 entry (§4.1, §4.2: `int 0x80`, `rax`, `rdi rsi rdx rcx r8 r9`). The calls below return
the v1 errors of §7.2 (signed; `-4095..=-1`), never v0's `EPERM`. The v0 calls keep v0's single error.

**Handles.** v0.5 initially widened the v0 capability record (§6.1) to a handle table of 8 entries per process, and `SC-8b` widens the PC handle table (`N_CAPS`, §7.9) to **16 entries (`0..15`)** per process, each entry an
object kind (`ENDPOINT`, `VMO`, `CELL`, `NET`, `CONN`, `TCP_LISTENER`, `SRV_CONN`, `UDP_SOCK`, `VFS_SCOPE`, `RANDOM`, `TIME`) and v1 rights (§7.4). Handle numbers stay table indexes.
Only the kernel grants a handle at spawn, as in v0, apart from those a call below returns (a `VMO`, a `CONN`). v1
adds `handle_close`, `handle_dup`, transfer and channels on the same table. **v0.5 has no `handle_close`:** number 8
is `SYS_GETPID` on the PC in v0 (§5.2), and §9 never reuses a number within a version, so in v0.5 a `VMO` handle is
closed by its `vmo_unmap` and a `CONN` by `tcp_close`. (Correction while building S1, 14 Nov; v1's table gives 8 to
`handle_close` in the new version.) A `VMO` created but never mapped keeps its handle and its reservation against the
caps until the process exits, since nothing else can close it in v0.5; the table of 8 and the 32 MiB cap bound that,
and pc-vmo checks the reservation is back after such a process ends.

**What each program is given at spawn.** Only the kernel grants, at spawn; no call asks for a handle. A program not in
this table is spawned as today's userland, with neither CELL nor NET.

| Program | Spawned by | Handles | Rights | NET class bits |
|---|---|---|---|---|
| Dira (`userland/dira`) | the kernel's `dira` shell command only | CELL, NET, RANDOM, TIME | CELL: READ, WRITE, WAIT; NET: SEND, RECV, WAIT; RANDOM: READ; TIME: READ | 0, 1, 2 (public, private networks, link-local); bit 3 (127/8) only when the kernel is started with the test rig's flag |
| the `cell` test program (pc/proc.rs), **test-only** | the kernel's `celltest3` command, which refuses unless the test rig set fw_cfg `opt/afrisovera/test-grants` (a shipped image grants CELL to nothing but Dira) | CELL, titled "celltest3 (test)" | READ, WRITE, WAIT | none |
| rustapp, niavm and every other user program today | their shell commands, as in v0 | their v0 endpoints only | v0 SEND/RECV | none (no NET handle) |

**What `dira` gives Dira at spawn (S4), besides its handles.** All of it kernel-made, like a grant; nothing the
process writes is read back:
- a start block at the start of its data page: the mode (bit 0 text, bit 1 the test rig), which handle is the CELL
  and which the NET, the address as typed (at most 512 bytes; a longer one is refused at the shell, never cut), the
  TSC frequency (Dira reads `rdtsc` for its timings), and, written by the kernel when it ends one of Dira's waits with
  `E_CANCELED`, the TSC when it saw the stop and which stop it was (a close request, or Ctrl+C on the console);
- for `dira file NAME`, the store file's bytes (at most 16 KiB) mapped read-only and never executable at
  `USER_BASE + 0x2_4000`;
- up to 128 KiB of code (a spawn with grants; one without keeps 64 KiB). The bytes are userland/dira built by
  scripts/build-dira.sh; the kernel holds their SHA-256, the source's SHA-256 and the toolchain
  (kernel/src/pc/dira_bin.rs), records the hash in the boot's integrity manifest and starts no other bytes; suite
  dira-bin rebuilds them and fails if the committed ones differ.

A process can create a VMO (`vmo_create`) and a connection (`tcp_dial`, from a NET handle it holds); it can never
create CELL or NET.

**Memory (S1, built by the browser engineer, reviewed by the performance engineer):**

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 32 | `vmo_create` | size (bytes, a multiple of 4 KiB, at least 4 KiB) | `VMO` handle (READ, WRITE, MAP) | `E_INVAL` size; `E_NOMEM` past the caps below or no frames |
| 33 | `vmo_map` | vmo h, offset (0), len (the whole object), prot (READ\|WRITE) | user address | `E_BADHANDLE`; `E_PERM` without MAP, or prot with EXECUTE, or a CPU without NX; `E_INVAL` offset, len or prot; `E_NOMEM` no room in the map area or no frames |
| 34 | `vmo_unmap` | addr, len (as mapped) | 0, and the object's handle is closed | `E_INVAL` not a whole mapping |

**A v0.5 object's pages exist while it is mapped** (correction while building S1, 14 Nov). With one whole mapping per
object, `vmo_create` reserves the size against the caps and returns the handle; `vmo_map` takes the frames from the
frame pool, zeroes and maps them; `vmo_unmap` unmaps them, gives them back and closes the handle. So the frames an
object holds are exactly the pages of its mapping, recorded in the process's own page tables and nowhere else (no
frame list in a static), and `mmu::free_space` returns them at exit as it returns code and stack. v1, with several
mappings of one object, keeps the frames in the object from `vmo_create`; a program that creates, maps once and
unmaps (as Dira does) sees no difference.

Requirements (the architect's conditions on S1):
- every page is zeroed before it is mapped, and is never executable (NX set; a test jumps into one and must trap);
- one mapping of the whole object per `vmo_map` in v0.5 (offset 0, the whole length), in the **map area**: from
  `USER_BASE + 0x4000_0000` (`0x0000_0100_4000_0000`) up to, not including, `USER_BASE + 0x4400_0000` (64 MiB).
  That is 1 GiB above the code, data and stack of §6.3 (which end at `USER_BASE + 0x4_0000`). Mappings are placed
  first fit with one unmapped 4 KiB guard page after each. `vmo_map` never maps over code, data, stack or another
  mapping; when no gap fits, it returns `E_NOMEM`;
- the kernel's user-pointer check (`user_range`) accepts a buffer inside one of the caller's own mappings, as it
  accepts one between `USER_BASE` and the stack top today; a buffer that crosses a guard page is `E_FAULT`;
- per process at most 32 MiB in all objects, and at most 128 MiB for all processes together; past either cap
  `vmo_create` returns `E_NOMEM` and nothing is half made;
- the frames go back to the frame pool at `vmo_unmap`, when the process ends, and on every failed spawn; a `vmo_map`
  that runs out of frames gives back the ones it took and returns `E_NOMEM`, with nothing mapped;
- `ps` shows each process's object memory.

**Known limit in this release (PC):** the PC's frame pool is a 64 MiB block in the kernel image (`MAX_FRAMES` in
pc/shims.rs, `mansa_pc_frame_pool`), shared with the kernel's own page tables and heap growth. So the frames run out
before the 128 MiB total cap, and often before a process's 32 MiB: `vmo_map` then returns `E_NOMEM` with nothing
half made, as specified. The caps stay as written. Taking the pool from the free RAM the UEFI map reports (so its
size costs only the bitmap) is the performance engineer's own item, with its design to the architect first. Until
then, Dira starts at about 1 MiB a tab.

**The cell window (S2), the service calls of v0.5.** In v1 the cell window is a channel protocol to the desk
(Tonga) service; until then these five calls carry the same arguments and results as Nia's (afriui.md §25,
`cell_abi.rs`) and take the `CELL` handle the process was given at spawn. In v1 each becomes a message with the same
fields, its number is retired (§9: `E_NOSYS` forever), and the user library Dira calls (`afri_rt::cell`) changes
transport, not its function names.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 64 | `cell_open` | cell h, min_cols, min_rows | 0 (the window is the handle's) | `E_PERM` no CELL right; `E_INVAL` negative; `E_WOULDBLOCK` another owner holds it; `E_PEERCLOSED` the desk is not showing |
| 65 | `cell_put` | cell h, col, row, cells_ptr, len (bytes, even) | cells written | `E_FAULT` the buffer is not the caller's; `E_INVAL`; `E_PEERCLOSED` closed |
| 66 | `cell_cursor` | cell h, col, row, shape (0..=3) | 0 | `E_INVAL`; `E_PEERCLOSED` |
| 67 | `cell_size` | cell h | cols << 14 \| rows | `E_PEERCLOSED` |
| 68 | `cell_event` | cell h, timeout_ms (negative: no limit) | an event as `cell_abi::event` packs it; 0 for none in time | `E_PEERCLOSED` (then every call says so) |
| 69 | `cell_put_text` | cell h, col, row, buf_ptr, buf_len (at most 1,024 bytes) | cells used | `E_FAULT` the buffer is not the caller's; `E_INVAL` a malformed buffer (below); `E_PEERCLOSED` closed |

`cell_put_text` writes one row of text from a column, for any script the desk can draw (added 21 Nov 2026 with the
browser's text past Latin-1; the architect's verdict). The buffer is `nruns` (u16, 1 to 64), then `nruns` runs of
(`len` u16, `role` u16), then the text as UTF-8; the runs' lengths cover the text exactly, in bytes, each run in one
colour role as `cell_put`'s. A run boundary inside a code point's bytes is `E_INVAL`; a run boundary inside a grapheme
cluster gives the whole cluster the role of its first code point. It comes in through the uaccess door, whole or not at all. The desk decodes the text
(invalid UTF-8 becomes U+FFFD), segments it into grapheme clusters, shapes each through its face chain, and puts one
cluster per cell, two for a wide one (East Asian wide and the like); a cluster no face can draw shows the box. It
stops at the row's end and returns the cells used. Right-to-left scripts (N'Ko, Arabic, Hebrew) are drawn in logical
order, left to right, until the desk's RTL work (C2c) lands; then this call follows it. `cell_put` (65) is unchanged
for apps that draw bytes.

The pointer in `cell_put` is checked against the caller's own mappings (as `mem_range` does for Nia). The title, its
marks and "Close anyway" are the desk's; the title of a process spawned by the `dira` command is "Dira (built-in)",
set by the kernel from the spawn, never by the process.

**The network (S3), service calls of v0.5.** In v1 a network service owns these over a channel; same rule as above.
A `NET` handle carries the address classes it may reach (`ip_class`): bit 0 public (`"public"`), bit 1 private networks
(`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `"private network"`), bit 2 link-local (`169.254.0.0/16`, `"link-local"`),
bit 3 this machine (`127.0.0.0/8`, `"this machine"`), and bit 4 carrier-grade NAT (`100.64.0.0/10`, RFC 6598, `"carrier nat"`,
added in `SC-10a` on x86-64 PC). No handle reaches `0/8`, `224/3`, or `255.255.255.255`, whatever its bits. `Dira` and
`FullWan` grants include bit 4 (`1 << 4`) so applications behind Starlink or cellular CGNAT still reach ISP resolvers and
portals, while `LanOnly` grants only bits `1 | 2` (`0b00110`) and denies `100.64.0.0/10` with `E_PERM`.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 72 | `tcp_dial` | net h, IPv4 (u32, big-endian), port, timeout_ms | `CONN` handle | `E_PERM` the class is not on the handle, or never allowed; `E_WOULDBLOCK` the process has a connection open (one at a time); `E_PEERCLOSED` refused or no answer in time; `E_NOROUTE` no route on the local network |
| 73 | `tcp_send` | conn h, ptr, len (at most 512 on ARM and single-conn; up to 4,096 on PC `S3`/`SrvConn`, segmented to `<= MSS`) | bytes sent | `E_FAULT`; `E_INVAL`; `E_PEERCLOSED` |
| 74 | `tcp_recv` | conn h, ptr, cap, timeout_ms | bytes received; 0 = the peer closed | `E_FAULT`; `E_WOULDBLOCK` nothing in time; `E_TOOBIG` past 4 MiB on single-connection `Grant::Net` (lifted for `Grant::NetMulti` / `NetRelay` once bytes are delivered to ring 3) |
| 75 | `tcp_close` | conn h, how (bit 0: reset at once, for a load the person stopped; 0: FIN, then a reset after at most 200 ms) | 0 | `E_BADHANDLE` |
| 76 | `dns_a` | net h, name_ptr, name_len, timeout_ms | the IPv4 address (u32, big-endian, as a non-negative value) | `E_FAULT`; `E_INVAL` not a name; `E_PEERCLOSED` no checked answer (pc/dnscheck.rs); `E_NOROUTE` no route to the name server |

**Randomness and the clock (v0.5, added 21 Nov 2026 for Dira's TLS).** Two object kinds, `RANDOM` and `TIME`, granted
only at spawn like `CELL` and `NET`; a process can never create them. Each takes the v1 right READ and no other. In v1
they become services over channels like 64 to 76; the numbers are retired then, never reused (§9).

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 77 | `random_fill` | random h, ptr, len (1 to 256) | 0, the buffer filled | `E_BADHANDLE`; `E_PERM` not a RANDOM handle with READ; `E_INVAL` len 0 or past 256; `E_FAULT` the buffer is not the caller's writable memory; `E_NOSOURCE` no healthy strong source, the buffer untouched |
| 78 | `time_now` | time h, ptr (16 bytes) | 0, the buffer holds: seconds since 1970-01-01 UTC (u64), nanoseconds (u32, may be 0), flags (u32) | `E_BADHANDLE`; `E_PERM` not a TIME handle with READ; `E_FAULT` |

- `random_fill` is the kernel DRBG's secret output (`rng::fill_secret` on both kernels: the known-answer test passed and
  a fresh, health-tested reseed for this request). It fails closed: never a weaker fill. 256 bytes is below the DRBG's
  own per-request cap, so one call is one DRBG request.
- `time_now` reads the real-time clock (the PC's CMOS clock; ARM's PL031), UTC, no time zone. Flags bit 0: the clock
  was never set or reads before 2026-01-01, so it is not to be trusted for dates such as a certificate's. The
  monotonic clock is call 79, below.
- Both copy through the uaccess door, whole or not at all.

**The monotonic clock (v0.5, added 22 Nov 2026; the architect's verdict on CLOCK_PLAN, 21 Nov 2026).** No handle and
no right: elapsed time since boot tells a process nothing it could not measure by counting its own work. In v1 it
becomes the clock service's `monotonic`, and 79 is retired then, never reused (§9).

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 79 | `clock_monotonic` | none | nanoseconds since the kernel's timer was set up at boot (u64, as a non-negative value) | none |

- One rule for every process: the value is rounded down to a whole **microsecond** (the coarse-timer rule).
- **Never backwards:** the kernel keeps the largest value it has given out and returns at least that (`fetch_max`),
  across cores and across the rounding. A value can repeat.
- The counter: the PC's TSC at the rate measured once at boot (`timer::hz`); ARM's CNTPCT_EL0 at CNTFRQ_EL0, read by
  the kernel (what EL0 may read itself, through CNTKCTL_EL1, is unchanged). ns = (counter - t0) * 10^9 / hz, in 128
  bits. The PC's boot prints a `[timer]` line naming the rate's source and whether the TSC is invariant (CPUID
  0x80000007 EDX bit 8); where it is not, 79 still never goes backwards, but its rate may drift with power states.
  When no source answers and the rate is the assumed 1 GHz, the boot (and so the field report) prints "time source
  rate assumed, not measured".

**Test vectors for 79** (a ring-3 program `rt79`, suites `pc-rt79` and `arm-rt79`, no test-rig flag needed): 10,000
calls in a row, each at least the one before and each a whole number of microseconds; four more after 50 ms sleeps,
none backwards; two calls around a 100 ms sleep differ by 90 ms to 2 s; the frames all back. A failing control (a
job-only build that drops `fetch_max` and the rounding and takes 1 us off every second value) must fail the
backwards and the whole-microsecond checks. The Linux bridge's `clock1` program (pc-compat0) checks the same clocks
through `clock_gettime` against Linux.

**The stop rule (the kernel's job now that Dira is a process).** A close request on the process's window (the close
box, Alt+F4, Ctrl+\\ on the serial line), or the window closing, ends a blocked `tcp_dial`, `tcp_recv` or `dns_a`
within 100 ms. The call returns **`E_CANCELED` (-10)**, a new error added to §7.2's list for v0.5 and v1, and the
connection is reset at once, as at exit. The close request stays queued, so the next `cell_event` returns it
(kind 3), and the program answers it as Nia apps do. A blocked `cell_event` itself returns the close request as an
event, and after "Close anyway" kind 4 (`EV_CLOSED`) at once.

Every `tcp_dial` prints one `[net]` line with the process, the destination and the class. The kernel keeps TCP, the
route (M1b `route_open`), the DNS checks and the stop rules: when the process ends or its window closes, its
connection is reset at once. Nothing gives a process raw frames or a listening port. The rule that a public page may
not redirect into the home network stays in Dira (url.rs), which alone knows which page asked.

**What stays for v1:** `SYSCALL`/`SYSRET`, channels and handle transfer, `process_spawn` from a memory image, and the
window, AI, voice, cell and network services over channels (when they move, calls 64 to 76 are retired).

**Test vectors for 69, 77 and 78** (a ring-3 program `rt3` under the test rig's flag, suites `pc-rt3` and `arm-rt3`):
two 32-byte `random_fill`s differ and neither is all zero; len 0 and 257 are `E_INVAL`; a kernel address, a
non-canonical one and the code page are `E_FAULT`; without a RANDOM handle, and with a NET handle in its place,
`E_PERM`; a boot with no strong source gives `E_NOSOURCE` with the buffer (filled with 0xAA first) untouched.
`time_now` within 2 s of the host's UTC; flags bit 0 set when the clock is started at 2020-01-01; bad pointers
`E_FAULT`. `cell_put_text` with a row of Swahili, Yoruba (including a cluster with two combining marks, such as
U+1EB9 U+0300), Amharic and one unassigned code point: the cells used, the desk's verify line and a screenshot;
invalid UTF-8 shown as U+FFFD; runs that do not cover the text exactly `E_INVAL`; past 1,024 bytes `E_INVAL`; a run
boundary in the middle of a two-byte code point (after the first byte of U+1EB9) `E_INVAL`; a run boundary between a base
letter and its combining mark (U+1EB9 in one role, U+0300 in another) draws that cell in the first run's role.

**Test vectors (with each step):** S1: create, map, write and read back; refused EXECUTE; the jump into a mapped page
traps; the caps (`E_NOMEM`, nothing leaked: the frame pool's free count is the same before and after); exit frees;
map until the area is full (`E_NOMEM`), then check every mapping lies inside the area, none overlaps another or the
code, data and stack, and each is followed by its guard page; a buffer across a guard page is `E_FAULT`.
S2: a process without CELL is refused; a bad pointer is `E_FAULT`; the dira suite's window, against the process.
S3: the classes (refused 0/8, 224/3, 127/8 without bit 3, private without bit 1), one connection, the 4 MiB cap,
reset on exit, the `[net]` line; a close request while `tcp_recv` waits on a server that never answers: `E_CANCELED`
within 100 ms and the connection reset (in the capture); the same for `tcp_dial` and `dns_a`; pc-dira-net and dira
against the process.

### 7.7 v0.5: the Daraja subset (Designed, 14 Nov 2026; amended for stage L1.1, 21 Nov 2026; amended for stage L1.3, 26 Nov 2026; amended for stage L2b, 28 Nov 2026; amended for stage L2c, 28 Nov 2026)

The calls and rules a compatibility bridge (Daraja, docs/06) needs to run one foreign program, taken from v1 or added
beside it, so that a bridge built on them does not change when v1 lands. The plan is COMPAT_STAGE0_PLAN.md; the
architect's verdict is ARCHITECT_REVIEWS 14 Nov "compatibility stage 0". PC first (`pc/proc.rs`); ARM with its own plan.
Entry, errors and the handle table are those of §7.6. Written from: the System V AMD64 ABI (process start, auxiliary
vector), the AMD64 APM vol. 2 (SYSCALL, MSRs, IST), the ELF specification, and the Linux manual pages (`syscall(2)`,
`arch_prctl(2)`) for facts. No Linux kernel source was read.

**Personality.** Every process has a personality, fixed at spawn:

| Value | Name | Status |
|---|---|---|
| 0 | `NATIVE` | every process before this section; the Mansa call table |
| 1 | `LINUX_X86_64` | v0.5 |
| 2 | `WINDOWS_X86_64` | v0.5 (stage W0, §7.8) |
| 3 | `DARWIN_X86_64` | v0.5 (stage M0/M1, §7.11) |

The kernel never reads a foreign program's file (ELF, PE, Mach-O). The bridge loads it with the calls below.

**Entry.** `SYSCALL` is enabled (EFER.SCE, STAR, LSTAR, and SFMASK clearing IF, TF, DF and AC). One stub saves the
caller's registers into the same trap frame as `int 0x80`, then:
- **`NATIVE`:** a `syscall` instruction is handled as an invalid opcode (§4.4), exactly as before this section.
  (v1's native `SYSCALL` entry, §7.1, is a later step and dispatches on the same field.)
- **foreign:** the call is never looked up in the Mansa table. It is forwarded to the process's bridge (below).
- The return is always by `iretq`. `SYSRET` MUST NOT be used until a measured reason and its own review.
- NMI, #DB and #MC MUST have their own IST stacks before `SYSCALL` is enabled, because `SYSCALL` does not change the
  stack pointer and the stub runs briefly on a stack the user chose.
  The NMI handler MUST stay short (report, then end the process or halt): a #DB or #MC taken inside it, and that
  exception's `iretq`, re-open NMIs while IST 2 is still in use, so a second NMI would reuse the same stack. An NMI
  handler that does more needs its own plan for nested NMIs first.
- The stub uses one static scratch slot and is valid only while ring 3 runs on the boot processor. It MUST assert that
  in its own path. If ring 3 ever runs on other processors, the stub moves to per-CPU data reached with `swapgs`, and
  that change comes to the architect.
- `int 0x80` from a foreign process MUST NOT reach the Mansa table: the process ends and its bridge gets a FAULT
  message. A foreign process holds **no handles**, so no native call could act for it anyway.
- **FS and GS base** are saved and restored by the kernel on a switch to or from a foreign process. CR4.FSGSBASE stays
  off, so ring 3 cannot change them itself; they change only through `fproc_set_tls`.

**Spawn.** Only the kernel grants, at spawn (§7.6). In a test build (feature `compat0`), the shell command
`linux <name> [args]` makes an empty foreign process (a new address space with no user pages, not yet runnable,
preemptible) and its bridge, a native program, with exactly these handles:

| Handle | Kind | Rights | What it names |
|---|---|---|---|
| 0 | `FPROC` | READ, WRITE, MAP, EXECUTE, SIGNAL | that one foreign process; this handle exists only in its bridge |
| 1 | `CHANNEL` (kernel-peered) | READ, WRITE, WAIT | the foreign process's call channel; the kernel is the other end |
| 2 | `VMO` | READ, MAP | the bundle: a header (below), then a cpio "newc" archive of the program and its files |
| 3 | `TIME` | READ | the real-time clock (`time_now`, call 78) |
| 4 | `RANDOM` | READ | the kernel DRBG secret output (`random_fill`, call 77) |

Handle slots `5..7` remain free (`N_CAPS = 8`), so `VmoArena` can claim one lazy VMO handle on first write. The foreign process keeps zero handles, and `grant_private` remains `false` for every bridge grant.

The clock and entropy (CLOCK_PLAN, 21 Nov 2026; updated for L1.3, 26 Nov 2026): the bridge reads `time_now` (call 78, handle `3`) once at its start for its real-time base and `clock_monotonic` (call 79, no handle) for elapsed time, so real time moves smoothly and never steps back within a run. Linux `getrandom(2)` (`318`) calls `random_fill` (call 77, handle `4`) in chunks up to `256` bytes and fails closed on `E_NOSOURCE` (`-EAGAIN` when `GRND_NONBLOCK` is set, else `-EIO`) without falling back to any weak PRNG. The foreign process holds no handles either way.

The bundle header is per spawn, 48 bytes (the architect's layout, 15 Nov 2026): bytes 0..8 magic `DARAJA02`; 8..16
the archive's length in bytes, little-endian, written by the kernel from the bytes it copied, never from the archive;
16..32 `AT_RANDOM`, filled from `drbg::fill_secret` for that spawn and never reused (fail closed: no secret bytes, no
bridge); 32..40 the mapped page count, written by the kernel from the frames it mapped; 40..48 reserved 0. The bridge
copies the header once onto its own stack and refuses the bundle, by name, unless the magic is `DARAJA02`, bytes 40..48
are 0, and 48 + the length is at most the page count times 4096; its cpio reader is bounded by that length on every
read, and fuzz-host's `daraja_bundle` target checks it on any bytes. No `NET` or `CELL` handle is granted.

**Calls.**

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 17 | `channel_write` | ch h, bytes_ptr, bytes_len, 0, 0 | 0 | `E_PERM` no WRITE; `E_FAULT`; `E_INVAL` not a valid reply (below), or handles given; `E_PEERCLOSED` |
| 18 | `channel_read` | ch h, bytes_ptr, bytes_cap, 0, 0 | 0 | `E_PERM` no READ; `E_FAULT`; `E_TOOBIG` as §7.5; `E_WOULDBLOCK` empty; `E_PEERCLOSED` empty and the foreign process gone |
| 24 | `wait_one` | h, signals (bit 0 READABLE, bit 2 PEER_CLOSED), timeout_ns (negative: no limit) | observed signals; 0 when the time ran out | `E_BADHANDLE`; `E_PERM` no WAIT |
| 49 | `fproc_map` | fproc h, foreign addr, len, prot (bit 0 READ, 1 WRITE; READ or READ\|WRITE) | 0 | `E_PERM` no MAP right, or this CPU has no NX; `E_INVAL` EXECUTE asked, prot not R or RW, not page-aligned, outside the foreign area, or overlapping a mapping; `E_NOMEM` past the caps, no frames, or no free range entry (nothing half made) |
| 50 | `fproc_unmap` | fproc h, foreign addr, len | 0 | `E_INVAL` not page-aligned, or a page in the run not mapped; `E_NOMEM` no free range entry for the split (nothing changed) |
| 51 | `fproc_read` | fproc h, foreign addr, my ptr, len | bytes copied | `E_FAULT` any page on either side not mapped (all checked before the first byte moves) |
| 52 | `fproc_write` | fproc h, foreign addr, my ptr, len | bytes copied | `E_FAULT` as 51, or any foreign page in the range not WRITE (so never one that is EXECUTE, or sealed) |
| 53 | `fproc_start` | fproc h, rip, rsp | 0 | `E_INVAL` already started, rip not in an EXECUTE mapping, or rsp not in a WRITE mapping |
| 54 | `fproc_set_tls` | fproc h, which (0 FS, 1 GS), value | 0 | `E_INVAL` which, or value not canonical or not in the foreign area |
| 55 | `fproc_kill` | fproc h, exit code | 0 | `E_BADHANDLE` |
| 56 | `fproc_protect` | fproc h, foreign addr, len, prot (0 none, READ, or READ\|EXECUTE) | 0 | `E_PERM` EXECUTE without the right; after `fproc_start`, any right a page in the run does not have now (RW to RX included, and anything from none); `E_INVAL` WRITE asked, not page-aligned, a page in the run not mapped, or before the start EXECUTE on a page that is not currently RW; `E_NOMEM` no free range entry for the split (nothing changed) |

Channel numbers and their semantics are v1's (§7.3, §7.5). In v0.5 they act only on the kernel-peered call channel,
and any other handle kind is `E_BADHANDLE`. When v1 channels land, nothing a bridge calls changes.

**Number 24 on the PC (the architect's ruling, 14 Nov 2026).** On the PC under v0.5, number 24 is `wait_one` for a
bridge process and `WIN_GETKEY` (§5.2) for every other process. A process is a bridge from its spawn and stays one.
Bridges have no v0 window calls (20 to 23 are `E_NOSYS`). At v1 the window calls leave and 24 is `wait_one` for all.
Test vectors: a bridge's 24 after its foreign process has ended gives PEER_CLOSED; a plain process's 24 is still
`WIN_GETKEY` (pc-ring3 and pc-userland unchanged); a bridge's 20 gives `E_NOSYS`.

**Memory.**
- The **foreign area** is PML4 slot 2, `USER_BASE` (`0x0000_0100_0000_0000`) up to `USER_BASE + 2^40`. A foreign
  process has none of §6.3's native layout.
- **Foreign memory is not a VMO** (amended 14 Nov 2026 to fit §7.6 as built, where a VMO holds frames only while
  it is mapped). `fproc_map` takes fresh zeroed frames and maps them into the foreign process only, R or RW, never
  EXECUTE. The bridge fills them with `fproc_write`, then `fproc_protect` drops WRITE. The bridge holds no handle for
  foreign memory; the bundle (handle 2) is a VMO mapped only in the bridge, never in the foreign process.
- **Counting:** the frames are counted on the **foreign process's own** §7.6 count (`vmo_pages`, and the total), so
  the foreign process ending gives the frames and the reservation back together, as for any process. The per-process
  cap (32 MiB) applies to the bridge and its foreign process together, checked at both doors: the bridge's
  `vmo_map` counts its foreign process's pages too, and `fproc_map` counts the bridge's. They go back to the frame pool when the
  foreign process ends, and pc-daraja checks that the frame pool's used count and the total reservation are back at
  their starting values with the foreign process dead and the bridge still alive.
- **No NX, no foreign memory:** on a CPU without NX, `fproc_map` is `E_PERM`, as `vmo_map` is (§7.6).
- **Write or execute, never both, and the seal is one way, per page.** A page is RW (no-execute), R (no-execute), RX,
  or none. Before the start, `fproc_protect` may turn RW into R or RX. Nothing ever turns R or RX back into WRITE:
  `fproc_map` never maps over an existing page, and no call adds WRITE. `fproc_write` refuses any page that is not WRITE.
- **EXECUTE only before the start.** `fproc_protect` may add EXECUTE only before `fproc_start`. Stage 0 and L1 need no
  code generated at run time; a program that needs a JIT is its own plan, because "write, then execute" is what W^X
  exists to stop.
- **After the start, rights are only removed** (amended 21 Nov 2026 for L1.1, the architect's verdict on
  COMPAT_L1_PLAN section 9). The new rights must be a subset of every covered page's rights now: RW to R, RW or R or RX
  to none, RX to R. Adding any right is `E_PERM`, RW to RX included (it adds EXECUTE). A bridge answers a program's
  `mprotect` with these rules, and its own refusal (EACCES) for anything they forbid.
- **None frees the frames.** Rights 0 gives the pages' frames back at once (they leave the process's count), and the
  pages keep rights 0 in their range, so a later unmap or protect of them still answers as for mapped pages. A page
  with rights 0 never gains a right again (`E_PERM`); the way back is unmap, then a fresh `fproc_map` (zeroed frames).
  This differs from Linux, which keeps the contents under PROT_NONE; a bridge says so by name rather than give zeroed
  pages where a program expects its old data. Keeping frames under rights 0 is its own plan if a program that matters
  needs it.
- **Ranges.** The kernel keeps up to 128 ranges per foreign process (a range: a run of pages with one set of rights).
  `fproc_map` that starts exactly where a range with the same rights ends grows that range instead of taking a new
  entry. `fproc_unmap` and `fproc_protect` act on any page-aligned run inside mapped pages: the kernel splits ranges at
  the run's two ends, checking for room first, so a full table is `E_NOMEM` with nothing changed. A bridge's
  `MAP_FIXED` is `fproc_unmap` then a fresh `fproc_map`, never a map over pages.
- **Stale TLB entries.** When `fproc_protect` or `fproc_unmap` changes a page of a foreign address space, including
  every split, no TLB entry may keep the old permission. On one core the bridge is running during its call, so the
  foreign space is not the loaded one, and the next CR3 load into it drops its non-global entries (user pages are never
  global). The kernel still runs `invlpg` on each changed page when the foreign root is the loaded one, so this stays
  true if that ever changes (another core, or a call made with the foreign space loaded).
- **The limit:** the low 1 TiB (slot 0, the kernel's 1:1 map) cannot hold foreign pages. Programs linked at fixed low
  addresses (non-PIE, for example at `0x400000`) cannot run under v0.5. Position-independent programs, and ours
  linked high, can. Lifting this is its own plan to the architect before stage L1 claims "programs as downloaded".

**The call message** (kernel to bridge, on the call channel), 96 bytes, little-endian:

| Offset | Size | Field | Value |
|---|---|---|---|
| 0 | 2 | version | 1 |
| 2 | 2 | kind | 1 CALL; 2 FAULT (the process is already stopped); 3 EXITED (ended by the kernel, e.g. `fproc_kill` or a refusal) |
| 4 | 2 | personality | as above |
| 6 | 2 | thread | 0 (one thread in v0.5) |
| 8 | 8 | seq | starts at 1, one more per message for this process |
| 16 | 8 | nr | CALL: `rax`; FAULT: the vector; EXITED: the exit code |
| 24 | 48 | args[6] | CALL: `rdi rsi rdx r10 r8 r9`; FAULT: error code, then the faulting address (CR2) for #PF; otherwise 0 |
| 72 | 8 | rip | of the call or fault |
| 80 | 8 | rsp | of the call or fault |
| 88 | 8 | reserved | 0 |

**The reply** (bridge to kernel, `channel_write`), exactly 24 bytes: u16 version 1, u16 kind (1 RESULT: `value` goes
in `rax` and the process runs on; 2 EXIT: the process ends with `value` as its code), u32 reserved 0, u64 seq (that of
the CALL waiting), u64 value. A reply of another size, kind or version, with a reserved field not 0, with the wrong
seq, or with no CALL waiting, is `E_INVAL` and changes nothing. The kernel consumes a valid reply at once; replies never
queue. FAULT and EXITED messages take no reply.

**Rules.**
- One CALL in flight per foreign process. While it waits, the process is blocked and is not scheduled.
- A foreign process's fault is always a FAULT message to its bridge, never a kernel panic and at most one console line.
- **The bridge ending ends its foreign process** (the call channel's peer is gone); the foreign process ending gives
  the bridge a last EXITED or FAULT message, then `E_PEERCLOSED`. Both are freed as any process is (kernel stack,
  address space, VMOs), and the frame pool's free count returns to its starting value.
- Each foreign process's start and end is one `[daraja]` console line: the process, its bridge, the personality, the
  exit code or the fault.
- **Per-call lines only when asked** (amended 21 Nov 2026 for L1.1). The kernel's per-call `[daraja]` line, and the
  bridge's, appear only for a pair spawned with the trace flag. In the test build the shell's `linux <name>` sets it
  when the bundle holds the file `daraja/trace` (the shell reads the archive's names; the kernel never reads a
  foreign program's file). It is off by default, because per-call lines at 115200 baud dominate a real program's run
  time. pc-daraja and pc-compat0 keep one traced run, where the call order is compared.

**Test vectors (suite `pc-daraja`, with each step).** A foreign process that runs `int 0x80` ends, with the refusal
line and a FAULT to its bridge. `fproc_map` with EXECUTE is `E_INVAL`; `fproc_protect` adding EXECUTE to a page that is
not RW is `E_INVAL`, asking for WRITE is `E_INVAL`, and adding EXECUTE after `fproc_start` is `E_PERM`. `fproc_write`
into an R or RX page is `E_FAULT`; after the seal, `fproc_map` over an R or RX page is `E_INVAL` (the other half of
"nothing returns to WRITE"); `fproc_read` across the end of a mapping is `E_FAULT` and copies nothing. With the
foreign process dead and the bridge alive, the frame pool's used count and the total reservation are back at their
starting values. A reply with the wrong seq is `E_INVAL`, the process still waits, and the right reply then works. Killing the
bridge while its process waits ends both and returns every frame. A native program's `syscall` ends as an invalid
opcode (`pc-ring3` unchanged). A foreign `syscall` with TF set does not single-step the kernel. The IST entries for
NMI, #DB and #MC are set at boot. The end-to-end proof: `hello0` and `fault0`, built from source with musl 1.2.5, give
the same stdout, stderr and exit code on Linux and through the bridge, and the forwarded call numbers equal `strace`'s
list.

**Test vectors for the L1.1 amendment (pc-daraja, one case per point).**
- A second `fproc_map` that starts where an RW range ends grows it: the range count stays the same.
- Unmapping the middle page of a three-page range leaves two ranges, and both still read through `fproc_read`.
- Protecting part of a range to R, then the whole range to R, works; a write to the R page by the started program
  faults (a FAULT message, vector 14), which shows no stale TLB entry kept WRITE.
- After the start: R to RW, and RW to RX, are both `E_PERM`, and nothing changes.
- Protecting a run to none gives its frames back: the pair's page count drops by the run's pages; protecting it back
  to R is `E_PERM`; unmapping it works.
- With the range table full, a split by `fproc_unmap` or `fproc_protect` is `E_NOMEM`, and the ranges and pages are
  exactly as before.
- End to end: `mprot0` (rights only removed) gives the same output as Linux; `mprot1` (rights added after the start)
  is refused with EACCES on all three tries through the bridge, and allowed on Linux, each side graded on its own.

**Stage L2b: pre-sealed multi-`.so` `DT_NEEDED` contract (28 Nov 2026, `0` kernel changes).**
- **ELF dynamic table parsing (`afri-elf::dynamic_needed`):** parses bounded `PT_DYNAMIC` entries (`MAX_DYN_ENTRIES = 256`, `16` bytes per `Elf64_Dyn`), locates `DT_STRTAB` (`5`) and `DT_STRSZ` (`10`) strictly inside a file-backed `PT_LOAD` segment via checked `vaddr`-to-`offset` translation (refusing missing, overflowing, or out-of-file string tables when `DT_NEEDED` is present with `Error::BadDynamic`), and extracts up to `MAX_NEEDED = 16` `DT_NEEDED` (`1`) NUL-terminated sonames. Any `DT_NEEDED` soname that is empty, unterminated within `DT_STRSZ`, or contains `'/'`, `'\\'`, `".."`, NUL, or control/non-ASCII bytes (`0x00..=0x1F`, `>= 0x7F`) is refused with `Error::BadDynamic`.
- **Pre-entry breadth-first resolution (`daraja-linux`):** before `fproc_start`, walks `DT_NEEDED` breadth-first starting from the main executable and optional `PT_INTERP` (`MAX_SHARED_LIBS = 16`, `MAX_SO_DEPTH = 4`, with visited-soname deduplication breaking `DT_NEEDED` cycles). Each bare `<soname>` is resolved strictly as `lib/<soname>` inside the sealed `DARAJA02` bundle; `"ld-musl-x86_64.so.1"`, `"libc.musl-x86_64.so.1"`, and `"libc.so"` alias directly to the already-mapped `PT_INTERP` at `INTERP_BIAS`. Every loaded `.so` MUST be `ET_DYN` without `PT_INTERP`. Any violation or missing library stops with `fproc_kill(127)` before `fproc_start`.
- **Pre-entry bias placement, `MAX_MAPS`, & `W^X` seal:** `daraja-linux` tracks up to `MAX_MAPS = 128` ranges (matching `foreign.rs` `RANGES_PER = 128`). Shared libraries advance dynamically from `SO_BIAS_BASE = USER_BASE + 0x2200_0000` (`align_up(prev_so_end + PAGE, 0x20_0000)`, verifying `end_page <= mmap_floor`) and all `PF_X` pages are sealed `PROT_RX` (and read-only segments `PROT_R`) via `fproc_protect` strictly before `fproc_start`.
- **Post-start `--rosegment` `mmap` reconciliation:** `PreloadedLibs` records each pre-loaded `/lib/<soname>` (`fd` opened read-only) with its `so_base`, total span, and sealed segment layout. On the initial `addr == 0, offset == 0` reservation `mmap` for a pre-loaded `/lib/<soname>` `fd`, `daraja-linux` matches whether `prot` is `PROT_READ` (`-z separate-code` / `--rosegment` `PT_LOAD[0]`) or `PROT_READ | PROT_EXEC` (verifying `len` covers the library span and returning `so_base`). On subsequent `MAP_FIXED` slices, `PROT_R` and `PROT_RX` slices verify exact `(addr, len, offset, prot)` alignment with the pre-sealed segment without mutating executable permissions, while `PROT_RW` `.data`/`.bss` slices remap fresh writable pages so `ld-musl` performs GOT/PLT relocations and `PT_GNU_RELRO` `mprotect(RW -> R)` sealing cleanly. Any post-start anonymous, non-preloaded, or mismatched `PROT_EXEC` `mmap` and any `mprotect` adding `PROT_EXEC` or `PROT_WRITE` returns `-EACCES`.

**Stage L2c: Persistent Scoped `/work` VFS and Single-Threaded Polyglot Syscalls (28 Nov 2026).**
- **Per-cell kernel-bound `ScopeKind::AppWork { app: [u8; 32], app_len: u8 }`:** when a Daraja `L2c` bridge runs for an app cell `<cell>` (validated at spawn to `1..=32` bytes of `[a-z0-9_-]`), slot `5` in its capability table (`N_CAPS = 16`) holds `Grant::VfsScope { scope: ScopeKind::AppWork { app, app_len } }` (`R_READ | R_WRITE`, `grant_private = true`). Ring-0 `vfs.rs` binds every `work` operation strictly under `/srv/apps/<app>/work` on mounted `afrifs` V3, enforcing trial read-only refusal (`E_ROFS`), `heap_ok`, the mandatory `25%` free-space floor (`E_NOSPC`), zero symlinks/hardlinks, and `fs.sync()` CoW durability.
- **Guest path confinement (`daraja-linux`):** every path-taking Linux syscall normalizes paths via `cpio::normalise` before dispatching. Only `tmp/*` (`8 MiB` ephemeral `VmoArena`), `work/*` (routed to `ScopeKind::AppWork` via calls `85`, `86`, `89`, `90`, `91`, `92`, `93` when `AppWork` is granted, or ephemeral `VmoArena` when ungranted in standalone `compat0` tests), and read-only bundle `data/*` / `lib/*` are reachable. Any normalized path resolving to `/system`, `/etc`, `/srv`, `daraja/*`, or other ungranted roots returns `-EACCES` immediately without calling `vfs_stat` (`0` existence leak). `O_APPEND`, `O_CREAT`, `O_TRUNC`, and `O_EXCL` preserve Linux byte parity on `/work`. `linkat` and `symlinkat` are refused (`-EPERM` / `-ENOSYS`).
- **Single-threaded polyglot runtime syscalls (`daraja-linux`, binary cap `<= 65,536` B):** `set_tid_address` (`218`) stores `tidptr` and returns `1`; `rt_sigprocmask` (`14`) maintains a `u64` `sigmask` (`SIG_BLOCK = 0`, `SIG_UNBLOCK = 1`, `SIG_SETMASK = 2`) validating `sigsetsize == 8` (`-EINVAL` otherwise); `futex` (`202`) strips `FUTEX_PRIVATE_FLAG (128) | FUTEX_CLOCK_REALTIME (256)` to decode `WAIT (0)` / `WAKE (1)`, validates 4-byte alignment and readability of `uaddr` (`-EINVAL` / `-EFAULT`) and optional `timespec`, returns `-EAGAIN` when `*uaddr != val`, returns `-ETIMEDOUT` (zero timeout) or `-EDEADLK` (non-zero/infinite single-threaded self-wait) cleanly without hanging, returns `0` on `WAKE`, and refuses PI/other ops with `-ENOSYS`.

### 7.8 v0.5: Daraja Personality 2 (Windows x86-64, stages W0, W1a, and W1b, Designed 26 Nov 2026; amended 28 Nov 2026)

Stages `W0` and `W1a` (`Daraja-Dirisha`) run relocatable 64-bit PE32+ console executables under Personality 2
(`PERS_WINDOWS_X86_64 = 2`) using the Stage 0 `SYSCALL` hook (`0` new kernel system calls). Written from: Microsoft
Learn PE/COFF format specification, Microsoft x64 ABI calling convention, and Win32 / C runtime API public documentation
(`GetStdHandle`, `WriteFile`, `CreateFileW`, `ReadFile`, `CloseHandle`, `GetCommandLineW`, `GetLastError`, `ExitProcess`,
`GetProcessHeap`, `HeapAlloc`, `HeapReAlloc`, `HeapFree`, `HeapSize`, `VirtualAlloc`, `VirtualProtect`, `VirtualFree`,
`VirtualQuery`, `GetEnvironmentStringsW`, `FreeEnvironmentStringsW`, `GetEnvironmentVariableW`, `SetFilePointerEx`,
`DeleteFileW`, `GetFileAttributesW`, `TlsAlloc`/`TlsGetValue`/`TlsSetValue`/`TlsFree`, and `msvcrt.dll` startup/CRT
contracts). No Wine, ReactOS, Darling, or Windows SDK source or binary disassembly was read.

**Kernel Contract.**
- `spawn_pair` and `spawn_as` accept `PERS_WINDOWS_X86_64 = 2` while continuing to refuse `3` (`DARWIN_X86_64`),
  unknown personalities, and any foreign handle, grant, or start block.
- Every `CALL`, `FAULT`, and `EXITED` message emitted on the call channel (including kernel-initiated termination via
  `fproc_kill` or `REPLY_EXIT`) carries `msg[4..6] = 2`.
- `fproc_set_tls(1, teb_va)` binds `GS` base for the foreign process; `CR4.FSGSBASE` stays off.
- `W1a` uses the existing `TIME` (`3`), `RANDOM` (`4`), and `clock_monotonic` (`79`) capabilities granted to the bridge
  with zero kernel changes (`32 MiB` `VMO_PROC_PAGES` pair cap and `128` `RANGES_PER` cap unchanged).

**Foreign Address-Space Layout and Guard Rules (`daraja-win`, `<= 65,536` bytes).**
- **PE32+ image area (`PE_AREA`):** `0x0000_0100_0000_0000..0x0000_0100_2FFF_F000`. The page `0x0000_0100_2FFF_F000..0x0000_0100_3000_0000`
  is left unmapped as a guard page so a 2-byte `syscall` (`0F 05`) cannot sit across the `STUB_DLL_RANGE` lower boundary.
- **Sealed stub DLL area (`STUB_DLL_RANGE`):** `0x0000_0100_3000_0000..0x0000_0100_3010_0000`.
  - **Code pages (`<= 64 KiB` at `0x0000_0100_3000_0000..0x0000_0100_3001_0000`):** mapped `PROT_RW` during load,
    populated with clean-room `kernel32.dll` / `ntdll.dll` / `msvcrt.dll` trampolines and entry trampoline, and sealed
    one-way to `PROT_RX` before `fproc_start`. On every `KIND_CALL`, `daraja-win` verifies `rip >= STUB_DLL_RANGE.start + 2 && rip <= stub_code_end`
    AND `rip == common_ret_va` (because `SYSCALL` delivers `insn_addr + 2` in `rcx` / `msg.rip`). Any `syscall` outside
    `common_ret_va` is refused immediately with `fproc_kill(127)` and `[daraja-win] raw syscall refused outside stub DLLs`.
  - **Synthetic DLL data page (`STUB_DLL_DATA_VA = 0x0000_0100_3008_0000`, `4 KiB`, `PROT_RW`):** holds writable
    `msvcrt.dll` data exports (`_commode`, `_fmode`, `__initenv`, `_environ`, `__argc`, `__argv`, `_errno`, `localeconv`
    table, synthetic `FILE` descriptors, and default `.tls` pointer slot) under strict `W^X` (never executable).
- **Split `TEB` and `PEB`:** Writable `TEB` sits at `0x0000_0100_3010_0000` (`PROT_RW`, bound to `GS`, holding `+0x08`
  `NtTib.StackBase`, `+0x10` `NtTib.StackLimit`, `+0x30` `NtTib.Self`, `+0x58` `ThreadLocalStoragePointer`, `+0x60` `PEB`
  pointer, and `+0x68` `LastErrorValue: u32`). Read-only `PEB`, `RTL_USER_PROCESS_PARAMETERS`, UTF-16LE `CommandLine`
  (`PEB_VA + 0x200`), and ANSI `CommandLineA` (`PEB_VA + 0x800`) sit on a separate page at `0x0000_0100_3010_1000` sealed
  `PROT_R` before `fproc_start` (`PEB + 0x10` `ImageBaseAddress`, `PEB + 0x30` `ProcessHeap = 0x0001_0000`,
  `ProcessParameters + 0x80` `Environment = ENV_VA`). `daraja-win` tracks authoritative state in its own stack memory
  and never trusts pointers read back from writable `TEB` or guest-writable pages.
- **Environment block (`ENV_VA`):** `0x0000_0100_3010_2000..0x0000_0100_3010_4000` (`8 KiB`, sealed `PROT_R` before
  `fproc_start`). Page 0 (`0x100_3010_2000`) holds the UTF-16LE double-NUL environment block (`KEY=VAL\0...\0\0`) parsed
  from bundle `daraja/env` (or empty `\0\0`). Page 1 (`0x100_3010_3000`) holds the matching ANSI/UTF-8 environment
  strings and `char *envp[]` / `char *argv[]` pointer arrays (`MAX_ENV = 63` at `ENVP_OFF = 0xC00`, `MAX_ARGS = 63` at `ARGV_OFF = 0xE00`, reserving slot `64` for the terminating `NULL` pointer) for `mingw-w64` CRT startup (`__getmainargs`, `getenv`).
- **Dynamic guest allocation area (`WIN_ALLOC_AREA`):** `0x0000_0100_3020_0000..0x0000_0100_3FE0_0000`:
  - **`ProcessHeap` (`0x100_3020_0000..0x100_3220_0000`):** grows contiguously upward in `PROT_RW` page chunks so
    `foreign.rs` merges adjacent heap pages into `1` range entry (preserving `RANGES_PER = 128` for `VirtualAlloc` /
    `VirtualProtect` splits). **Bridge-side metadata rule:** ALL heap block headers, allocation tables, and free lists
    live exclusively inside `daraja-win` bridge memory, never inside guest-writable pages, so a guest buffer overflow
    cannot corrupt allocator metadata.
  - **`VirtualAlloc` region (`0x100_3220_0000..0x100_3FE0_0000`):** `64 KiB`-aligned VA reservations (`MEM_RESERVE`
    allocates `0` physical frames until `MEM_COMMIT`), `4 KiB`-granular commits (`MEM_COMMIT`), `E_NOMEM` translated cleanly
    to `NULL` (`0`) with `ERROR_NOT_ENOUGH_MEMORY` (`8`).
  - **Strict Post-Start `W^X` Rule (`VirtualAlloc` / `VirtualProtect`):** Because `VirtualAlloc` and `VirtualProtect`
    execute after `fproc_start` (`foreign.rs` refuses `PROT_RX` with `E_PERM`), `VirtualAlloc` and `VirtualProtect` MUST
    refuse ALL executable protections (`PAGE_EXECUTE = 0x10`, `PAGE_EXECUTE_READ = 0x20`, `PAGE_EXECUTE_READWRITE = 0x40`,
    `PAGE_EXECUTE_WRITECOPY = 0x80`), returning `NULL` (`0`) / `FALSE` (`0`) and setting `LastError = ERROR_ACCESS_DENIED (5)`.
    Only `PAGE_NOACCESS (0x01)`, `PAGE_READONLY (0x02)`, and `PAGE_READWRITE (0x04)` are permitted, and `VirtualProtect`
    enforces one-way removal-only sealing (`PAGE_READWRITE` -> `PAGE_READONLY` or `PAGE_NOACCESS`, `PAGE_READONLY` ->
    `PAGE_NOACCESS`; attempting to re-add `WRITE` or `READ` returns `0` with `ERROR_ACCESS_DENIED = 5`).
- **Stack + Guard:** `1 MiB` `PROT_RW` stack at `0x100_3FEF_F000..0x100_3FFF_F000` with a `4 KiB` unmapped guard page below.
- **Microsoft x64 ABI trampolines:** Export stubs save and restore callee-saved `rdi` and `rsi` in the caller's 32-byte
  shadow space (`[rsp + 0x08]`, `[rsp + 0x10]`) without modifying `rsp`, keeping stack arguments `[rsp + 0x28]` (arg 5),
  `[rsp + 0x30]` (arg 6), and `msg.rsp + 0x38` (arg 7) at exact offsets while forwarding arguments `(rcx, rdx, r8, r9, [rsp + 0x28], [rsp + 0x30])`
  into `(rdi, rsi, rdx, r10, r8, r9)` with `rax = win_nr`. Varargs stubs (`printf`, `fprintf`, `sprintf`, `snprintf`)
  spill volatile register arguments into the caller's shadow space so `daraja-win` reads a contiguous `va_list` from the
  guest stack.

**Personality 2 `W0` Calls (`kernel32.dll`).**

| `win_nr` | Win32 Export | Behavior and Error Rules |
|---|---|---|
| `0x2001` | `GetStdHandle` | Maps `-10` -> `1`, `-11` -> `2`, `-12` -> `3`; other inputs return `INVALID_HANDLE_VALUE` (`-1`) with `ERROR_INVALID_PARAMETER` (`87`). |
| `0x2002` | `WriteFile` | Non-null `lpOverlapped` fails (`0`, `87`). Stdout/stderr emit `[daraja] out1/out2 <hex>`; `/tmp` and `/work` files write atomically within the `8 MiB` cap (`ERROR_DISK_FULL = 112` on overflow). |
| `0x2003` | `CreateFileW` | Validates `hTemplateFile == 0` at `msg.rsp + 0x38` (`87` otherwise). Decodes UTF-16LE strictly (rejecting unpaired surrogates with `ERROR_INVALID_NAME = 123`), rejects drive letters (`:`), UNC/device prefixes (`\\`), control bytes `0x01..=0x1F`, `< > " \| ? *`, and embedded NULs, converts `\` to `/` before `cpio::normalise` (`ERROR_PATH_NOT_FOUND = 3` on `..` escape, `ERROR_ACCESS_DENIED = 5` on bundle writes), and supports `CREATE_NEW` (`1`), `CREATE_ALWAYS` (`2`), `OPEN_EXISTING` (`3`), `OPEN_ALWAYS` (`4`), and `TRUNCATE_EXISTING` (`5`). |
| `0x2004` | `ReadFile` | Non-null `lpOverlapped` fails (`0`, `87`). Synchronous EOF on a file or `daraja/stdin` returns `1` (`TRUE`) with `*lpNumberOfBytesRead = 0`. |
| `0x2005` | `CloseHandle` | Closes handle `>= 4` (`ERROR_INVALID_HANDLE = 6` if invalid); standard handles return `1`. |
| Stub | `GetCommandLineW` | Returns the read-only UTF-16LE `CommandLine` address inside the `PEB` page (`CMDLINE_VA`). |
| `0x2007` | `ExitProcess` | Emits `[daraja] exit <code & 0xFF>` and ends the foreign process via `REPLY_EXIT`. |
| Stub | `GetLastError` | Reads `gs:[0x68]` (`LastErrorValue`). Succeeding calls leave `LastErrorValue` untouched except `CreateFileW` `CREATE_ALWAYS`/`OPEN_ALWAYS` (`ERROR_ALREADY_EXISTS = 183` on existing, `0` on new). |

**Personality 2 `W1a` Calls (`kernel32.dll`, `0x2008..0x2015` and CRT Runtime Support).**

| `win_nr` | Win32 / CRT Export | Behavior and Error Rules |
|---|---|---|
| `0x2008` | `GetProcessHeap` | Returns `PROCESS_HEAP_HANDLE = 0x0001_0000` (also recorded at `PEB + 0x30`). |
| `0x2009` | `HeapAlloc(hHeap, dwFlags, dwBytes)` | Validates `hHeap == PROCESS_HEAP_HANDLE` (`0` + `87` otherwise); aligns block to `16` B in bridge-tracked `HEAP_BASE` contiguous `PROT_RW` chunks; zeroes when `HEAP_ZERO_MEMORY` (`0x08`) is set; returns `0` (`ERROR_NOT_ENOUGH_MEMORY = 8`) on `E_NOMEM` or table cap. |
| `0x200A` | `HeapReAlloc(hHeap, dwFlags, lpMem, dwBytes)` | Supports `lpMem == 0` (alloc), `HEAP_REALLOC_IN_PLACE_ONLY` (`0x10`), in-place shrink/tail grow, and copy-grow + zero tail (`HEAP_ZERO_MEMORY`). |
| `0x200B` | `HeapFree(hHeap, dwFlags, lpMem)` | Validates `lpMem` against bridge-side block table (`lpMem == 0` returns `1`; unknown pointer returns `0` + `87`); zeroes freed payload, coalesces adjacent free blocks, and returns `1`. |
| `0x200C` | `HeapSize(hHeap, dwFlags, lpMem)` | Returns exact allocated byte count or `usize::MAX` (`-1`) with `ERROR_INVALID_PARAMETER` (`87`). |
| `0x200D` | `VirtualAlloc(lpAddr, dwSize, flAllocType, flProtect)` | Supports `MEM_COMMIT` (`0x1000`), `MEM_RESERVE` (`0x2000`), and `MEM_COMMIT \| MEM_RESERVE` (`0x3000`). **Strict `W^X`:** refuses `PAGE_EXECUTE*` (`0x10`, `0x20`, `0x40`, `0x80`) returning `0` with `ERROR_ACCESS_DENIED` (`5`). Accepts `PAGE_NOACCESS` (`0x01`), `PAGE_READONLY` (`0x02`), and `PAGE_READWRITE` (`0x04`). `MEM_RESERVE` reserves `64 KiB`-aligned VA (`0` frames); `MEM_COMMIT` maps `4 KiB`-rounded pages via `fproc_map` (`E_NOMEM` -> `0` + `ERROR_NOT_ENOUGH_MEMORY = 8`). |
| `0x200E` | `VirtualProtect(lpAddr, dwSize, flNewProtect, lpflOldProtect)` | Refuses `PAGE_EXECUTE*` (`0x10`, `0x20`, `0x40`, `0x80`) and any attempt to re-add `WRITE` or `READ` (`0`, `ERROR_ACCESS_DENIED = 5`). Enforces one-way removal-only sealing via `fproc_protect` and writes previous `PAGE_*` mask to `*lpflOldProtect`. |
| `0x200F` | `VirtualFree(lpAddr, dwSize, dwFreeType)` | `MEM_RELEASE` (`0x8000`) requires `dwSize == 0` and exact reservation base (`0`, `87` otherwise), unmapping all committed pages via `fproc_unmap`; `MEM_DECOMMIT` (`0x4000`) unmaps committed pages in the run while preserving the VA reservation. |
| `0x2010` / Stub | `GetEnvironmentStringsW` | Returns `ENV_VA` (`PROT_R` UTF-16LE `KEY=VAL\0...\0\0`). |
| `0x2011` / Stub | `FreeEnvironmentStringsW` | Validates pointer `== ENV_VA` (`1` on match, `0` + `87` otherwise). |
| `0x2012` | `GetEnvironmentVariableW(lpName, lpBuffer, nSize)` | Searches `ENV_VA` case-insensitively on ASCII keys; returns char count excluding NUL, or required buffer size in chars including NUL if too small, or `0` (`ERROR_ENVVAR_NOT_FOUND = 203`). |
| `0x2013` | `SetFilePointerEx(hFile, liDist, lpNewFilePointer, dwMoveMethod)` | Validates `dwMoveMethod` in `0..=2` (`FILE_BEGIN`, `FILE_CURRENT`, `FILE_END`), rejects negative target position (`0`, `131` `ERROR_NEGATIVE_SEEK`), updates `OpenFile.pos`, and writes `i64` result if `lpNewFilePointer != 0`. |
| `0x2014` | `DeleteFileW(lpFileName)` | Normalizes UTF-16LE via `winpath::normalise_utf16`; refuses read-only bundle paths (`ERROR_ACCESS_DENIED = 5`); deletes `/tmp` or `/work` file (`ERROR_FILE_NOT_FOUND = 2` if absent; `ERROR_SHARING_VIOLATION = 32` or deferred unlink if open handle remains). |
| `0x2015` | `GetFileAttributesW(lpFileName)` | Returns `FILE_ATTRIBUTE_READONLY` (`0x01`) / `FILE_ATTRIBUTE_DIRECTORY` (`0x10`) for bundle entries, `FILE_ATTRIBUTE_NORMAL` (`0x80`) / `0x10` for `/tmp`/`/work`, or `INVALID_FILE_ATTRIBUTES` (`0xFFFF_FFFF`, `ERROR_FILE_NOT_FOUND = 2`). |
| `0x2016..0x202A` / Stubs | `kernel32.dll` CRT runtime (`VirtualQuery`, `GetEnvironmentVariableA`, `GetCommandLineA`, `SetLastError`, `TlsAlloc`/`TlsGetValue`/`TlsSetValue`/`TlsFree`, `GetModuleHandleW`/`A`, `GetModuleFileNameW`/`A`, `QueryPerformanceCounter`/`Frequency`, `GetSystemTimeAsFileTime`, `GetTickCount64`, `Sleep`, `MultiByteToWideChar`, `WideCharToMultiByte`, `GetFileType`, `CreateFileA`, `DeleteFileA`, `GetFileAttributesA`, critical section no-ops, `EncodePointer`/`DecodePointer`, `SetUnhandledExceptionFilter`, `IsDebuggerPresent`) | Clean-room runtime support backed by `clock_monotonic` (`79`), `time_now` (`78`), `SYS_SLEEP` (`15`), bridge-held `64`-slot TLS table, and sandboxed file/env helpers. |
| `0x202B` | `GetFileSizeEx(hFile, lpFileSize)` | Validates writable `8`-byte `LARGE_INTEGER` at `lpFileSize` (`0` + `ERROR_INVALID_PARAMETER = 87` on null/unwritable pointer); rejects standard handles (`1..=3`) and invalid handle `0` or closed handles with `0` (`FALSE`) + `ERROR_INVALID_HANDLE = 6`; writes exact `i64` byte length of open bundle, `/tmp`, `/work`, or capability-scoped VFS file and returns `1` (`TRUE`). |
| `0x2030..0x204E` / Stubs | `msvcrt.dll` CRT startup & stdio/stdlib (`__getmainargs`, `__iob_func`, `malloc`, `calloc`, `realloc`, `free`, `exit`, `_exit`, `_amsg_exit`, `abort`, `getenv`, `fopen`, `fclose`, `fread`, `fwrite`, `fseek`, `ftell`, `fflush`, `fputc`, `fputs`, `puts`, `printf`, `vprintf`, `fprintf`, `vfprintf`, `sprintf`, `snprintf`, `vsnprintf`, `remove`, `strerror`, `feof`, `ferror`, `fgets`, `_initterm`, `_initterm_e`, `_onexit`, `_cexit`, `_errno`, `localeconv`, `___lc_codepage_func`, `___mb_cur_max_func`, `__C_specific_handler`, `memcpy`/`memmove`/`memset`/`memcmp`/`strlen`/`strcmp`/`strncmp`/`strcpy`/`strncpy`/`wcslen`) | Bridges `mingw-w64` C console binaries without `-nostdlib` onto `ProcessHeap`, `ENV_VA`, `Files` / `VmoArena`, and `[daraja] out1/out2` streams; writable CRT globals (`_commode`, `_fmode`, `__initenv`, `_environ`, `__argc`, `__argv`) live in `STUB_DLL_DATA_VA` (`PROT_RW`). |

**Personality 2 `W1b` Capability-Scoped Path & File Confinement Rules (28 Nov 2026).**
- **Win32/CRT Path Normalization (`winpath::normalise_utf16` / `normalise_utf8`):** enforced across all path-taking Win32 and CRT calls (`CreateFileW`, `CreateFileA`, `DeleteFileW`, `DeleteFileA`, `GetFileAttributesW`, `GetFileAttributesA`, `fopen`, `remove`). Embedded NULs, control chars `0x01..=0x1F`, drive letters or ADS colons (`:`), UNC or device prefixes (`\\`, `//`), `< > " | ? *`, and unpaired UTF-16 surrogates return failure (`INVALID_HANDLE_VALUE` / `0` / `INVALID_FILE_ATTRIBUTES`) with `ERROR_INVALID_NAME = 123`. Any `..` root-escape traversal returns failure with `ERROR_PATH_NOT_FOUND = 3`.
- **Capability Namespace Allowlist (checked BEFORE bundle/VFS lookup):** allowed normalized roots are strictly `tmp` (`tmp/<rel>`), `work` (`work/<rel>`), any explicitly granted app scope root, and read-only bundle data (`data` / `data/<rel>`, excluding `daraja/<rel>` control files). Any normalized path outside the granted roots (such as `/system/secret`, `/etc/<path>`, `/srv/<path>`, sibling app folders, or `daraja/<rel>`), as well as any write, create, or truncate flags against a read-only bundle entry, deterministically returns `INVALID_HANDLE_VALUE` (`-1`) / `FALSE` (`0`) with `ERROR_ACCESS_DENIED = 5` without probing or leaking path existence via `ERROR_FILE_NOT_FOUND = 2`.

### 7.9 v0.5: AfriHost Inbound Server Sockets and Scoped VFS (`SC-8a`, Designed 26 Nov 2026; `SC-8b`, Designed 28 Nov 2026; `L2c / AfriGate`, Designed 28 Nov 2026)

Stage `SC-8a` adds unprivileged ring-3 inbound server socket and scoped read-only VFS capabilities on x86-64 PC so
`userland/afri-httpd` (HTTP/1.1 + ACME HTTP-01) and `userland/afri-dns` (authoritative-only UDP DNS) execute outside
ring 0. Stage `SC-8b` widens the PC handle table (`N_CAPS = 16`, slots `0..15`), adds ring-3 TLS 1.3 termination (`:443`)
alongside `:80` (`SRV_MAX_LISTENERS >= 4`, `SRV_MAX_CONNS >= 8`), and adds capability-scoped `afri-drive` object storage
over `afrifs` V3. HTTP/1.1 parsing, URL canonicalization, ACME challenge validation, WebDAV/REST `/drive/` parsing, DNS
wire decoding, and zone lookup run strictly in ring 3 (`#![forbid(unsafe_code)]` protocol crates); ring 0 never parses
HTTP, WebDAV, TLS, or DNS wire bytes.

**Error Codes (using §7.2 file error range `-32 to -63`, mapped from AFR-0011 §11.6 `-(31 + c)`).**
- `-32` (`E_NOENT`): requested path does not exist inside the granted VFS scope.
- `-33` (`E_NOTFILE`): target is a directory or non-regular entry rather than `KIND_FILE`.
- `-37` (`E_NOSPC`): `afrifs` volume free blocks or mandatory `25%` free-space floor exhausted.
- `-39` (`E_ROFS`): read-only volume, trial boot (`vfs::is_trial_ro() || trial::on_trial()`), or read-only file/scope.
- `-41` (`E_IO`): disk or filesystem I/O failure during VFS operation or `fs.sync()`.

**Inbound Port-Scoped `Grant::Net`, `EgressPolicy`, and `AfriWall` (`SC-8a` + `SC-10a`).**
- `Grant::Net` carries outbound address-class bits (`classes: u8`, as §7.6 including bit 4 for `100.64.0.0/10` CGNAT)
  alongside explicit inbound permissions: `listen_ports: [u16; 4]` (authorized TCP listening ports such as `443`,
  `80`, `4401`, `0` for unused slots) and `udp_port: u16` (authorized UDP bound port, `0` for none).
- `Grant::NetMulti` (and `NetRelay`) permit concurrent multi-socket S3 connections, lift the `4 MiB` `CONN_MAX_IN`
  cumulative byte cutoff on long-lived multiplexed streams (preserving the `4 MiB` cap on single-connection `Grant::Net`),
  and allow `tcp_send` (`73`) buffers up to `4,096` bytes, segmented on the wire to `<= MSS` (`1,460` B, or
  `<= 1,452` B when `afrilink_is_pppoe(out_if)` is active) inside interrupt-open `srv_wait`/`net_wait`.
- `EgressPolicy` (`Offline`, `LanOnly`, `AllowlistCidrs`, `FullWan`) composes with `Grant::Net` at both the syscall
  capability boundary (`tcp_dial` call `72`, `dns_a` call `76`, `udp_send_to` call `84`) and the `AfriWall` L3/L4
  forwarder (`kernel/src/pc/afriwall.rs`):
  - `Offline`: `classes == 0`; refuses `tcp_dial` and `dns_a` with `E_PERM` and drops L3/L4 egress.
  - `LanOnly`: permits private (`10/8`, `172.16/12`, `192.168/16`) and link-local (`169.254/16`) destinations only
    (`classes = 0b00110`), refusing `100.64.0.0/10` CGNAT (bit 4) and public WAN (bit 0) with `E_PERM`.
  - `AllowlistCidrs`: permits only explicitly listed `(CidrV4, port_min..=port_max, proto_mask)` destinations;
    all other outbound destinations return `E_PERM`.
  - `FullWan`: permits LAN, CGNAT (`100.64.0.0/10`, bit 4), and public WAN (`classes` includes `0b1_0111`), creating
    stateful outbound conntrack entries.
- Outbound operations (`tcp_dial` call `72` and `dns_a` call `76`) require `classes != 0` and an `EgressPolicy` match
  (and for `tcp_dial`, the destination IP class bit present in `classes`). An inbound-only server daemon granted
  `classes == 0` MUST be refused both `tcp_dial` and `dns_a` with `E_PERM`.
- Inbound TCP listening (`tcp_listen`, call `80`) requires `port != 0` and `listen_ports.contains(&port)` (`E_PERM`
  otherwise). Inbound UDP binding (`udp_bind`, call `82`) requires `port != 0 && port == udp_port` (`E_PERM` otherwise).
  When `AfriWall` is active on `Zone::Wan`, unsolicited inbound frames are denied by default except established/related
  conntrack replies, capability-registered local `SrvListener`/`SrvUdpSock`/`4401` ports, and explicit `DNAT` rules,
  with BCP 38 anti-spoofing, RFC 1858 tiny-fragment refusal, `802.1Q` single-tag parsing (dropping nested QinQ tags),
  per-source token-bucket rate limiting, fail-closed `SipHash-2-4` SYN-cookies keyed from `rng::fill_secret`, bounded
  O(1) conntrack (`MAX_CONNTRACK = 4096`, `<= 8` probes per packet, lazy allocation), and `AfriRoute` SNAT/DNAT/Hairpin
  NAT (`192.168.50.1` gateway rewrite on separate-host `DNAT`, `PassLocal` on local listeners, UDP `0x0000` to `0xFFFF`
  fold, and `ttl <= 1` drop before decrement).
- `Grant::VfsScope { scope }` grants access strictly confined to one kernel-mapped directory root on mounted `afrifs` V3 (`v1()`):
  - `ScopeKind::Www`: read-only (`R_READ`, `grant_private = false`) `/srv/www`.
  - `ScopeKind::AcmeChallenge`: read-only (`R_READ`, `grant_private = false`) `/srv/acme-challenge` (for `afri-httpd`).
  - `ScopeKind::AcmeWrite`: read/write (`R_READ | R_WRITE`, `grant_private = false`) `/srv/acme-challenge` (held only by the ACME controller/provisioner, never by `afri-httpd`).
  - `ScopeKind::Zones`: read-only (`R_READ`, `grant_private = false`) `/etc/afrihost/zones`.
  - `ScopeKind::TlsKeys`: read-only (`R_READ`, `grant_private = true`) `/etc/afrihost/tls` (domain leaf certificate chain and private key; never reachable from `/srv/www` or `/srv/drive`).
  - `ScopeKind::Drive`: read/write (`R_READ | R_WRITE`, `grant_private = true`) `/srv/drive` (bucket paths `/srv/drive/<bucket>/...`, subject to the mandatory `25%` free-space floor and trial-boot read-only refusal).
  - `ScopeKind::Mail`: read/write (`R_READ | R_WRITE`, `grant_private = true`) `/srv/mail` (per-domain/user Maildir tree `<domain>/<user>/{tmp,new,cur}/<msg_id>`, subject to the mandatory `25%` free-space floor, trial-boot read-only refusal, and `fs.sync()` on delivery and `EXPUNGE`).
  - `ScopeKind::MailKeys`: read-only (`R_READ`, `grant_private = true`) `/etc/afrihost/mail` (mail TLS chain/key, DKIM `Ed25519` seed, domain config, and salted iterated HMAC-SHA256 `users.auth` verifiers). `vfs_list` (`91`) MUST refuse `ScopeKind::TlsKeys`, `ScopeKind::MailKeys`, `ScopeKind::Relay`, `ScopeKind::ClusterKeys`, and `ScopeKind::ClusterKeysWrite` with `E_PERM` (`-1`).
  - `ScopeKind::ClusterKeys`: read-only (`R_READ`, `grant_private = true`) `/etc/afrihost/cluster` (pinned peer static X25519 keys `peers.db`, local `node.sk`, and optional backup seal key; granted to `afri-sync` and `afri-ai-cluster` with `R_READ` ONLY, never `R_WRITE`, and refused with `E_PERM` in `vfs_list` `91`).
  - `ScopeKind::ClusterKeysWrite`: read/write (`R_READ | R_WRITE`, `grant_private = true`) `/etc/afrihost/cluster` (granted strictly to `afri-pair`, refused with `E_PERM` in `vfs_list` `91`, and restricted to `peers.db`, `epoch.dat`, `cluster.conf`, and create-once `node.sk`).
  - `ScopeKind::AiModels`: read-only (`R_READ`, `grant_private = false`) `/srv/ai/models` (B1 `AFRIW001` `.afriw` quantized model files; granted to `afri-ai-cluster` with `R_READ` ONLY, never `R_WRITE`).
  - `ScopeKind::DriveSync`: read/write (`R_READ | R_WRITE`, `grant_private = true`) `/srv/drive` (granted ONLY to `afri-sync` and NEVER to `afri-httpd`). Permits dot-segments strictly when segment index `0` is a valid bucket name and segment index `1` is `.sync_tmp` (`<bucket>/.sync_tmp`, `<bucket>/.sync_tmp/epochs.db`, or `<bucket>/.sync_tmp/<hex_id>` with `16..=64` lowercase hex digits), while rejecting `.tokens.db` and every other dotfile across all read, stat, write, delete, mkdir, rename, and list operations.
  - `ScopeKind::AppWork { app: [u8; 32], app_len: u8 }`: read/write (`R_READ | R_WRITE`, `grant_private = true`) `/srv/apps/<app>/work` (`<app>` validated to `1..=32` bytes of `[a-z0-9_-]`), subject to trial-boot read-only refusal, `heap_ok`, the mandatory `25%` free-space floor, zero symlinks/hardlinks, and `fs.sync()` durability.
  No symlink traversal or `..` escape exists. On normal/release boots without `opt/afrisovera/test-grants`, an unmounted `v1()` MUST return `E_NOENT` (compiled-in fallback fixtures are restricted to `test-grants` boots).
- **Webmail Loopback Capability Separation (`SC-8c`, Designed 29 Nov 2026):**
  - When `/webmail` mode is active (`afrihost webmail`, `afrimail host`, `afrisync serve host`), `afri-httpd` receives `Grant::NetMulti` with `classes: 0b01000` (`127.0.0.0/8` loopback ONLY, bit 3; WAN, LAN, link-local, and CGNAT bits MUST remain `0`), `listen_ports: [80, 443, 0, 0]`, `udp_port: 0`, and `egress: EgressPolicy::allowlist(&[CidrRule::new([127, 0, 0, 1], 32, 465, 465, PROTO_MASK_TCP), CidrRule::new([127, 0, 0, 1], 32, 993, 993, PROTO_MASK_TCP)])`.
  - `proc::dns_a` (`76`) and `proc::dns_mx` (`94`) MUST return `E_PERM` immediately whenever `(classes & !0b01000) == 0` so a loopback-only handle can never initiate outbound DHCP/ARP or DNS UDP queries.
  - `afri-httpd` NEVER holds `ScopeKind::Mail` or `ScopeKind::MailKeys`; public-only `mail_cert.sha256` (`32`-byte SHA-256 of `/etc/afrihost/mail/cert.der`) is provisioned inside `ScopeKind::TlsKeys` for strict TLS 1.3 leaf pinning on `127.0.0.1:465` and `:993`.
- **AfriCloud AI Cluster Job Router (`SC-5`, Designed 29 Nov 2026):**
  - `afri-ai-cluster` runs in ring 3 as a `ZL-1` background workload (`set_bg_workload(pid, true)`) holding ONLY `Grant::NetMulti` (`listen_ports: [51823, 0, 0, 0]`, `EgressPolicy::LanOnly` or peer-IP allowlist), `ScopeKind::AiModels` (`R_READ` ONLY), `ScopeKind::ClusterKeys` (`R_READ` ONLY, `vfs_list` `E_PERM`), `Grant::Random`, and `Grant::Time`.
  - Every `AI_JOB_REQ` MUST stream and verify the `64`-byte `AFRIW001` `.afriw` header and payload SHA-256 before inference, enforce `max_tokens <= 512` and `timeout_ms` (`100..=10_000`) via `SYS_CLOCK_MONOTONIC` (`79`), and zero scratch buffers via `zeroize`.

**Handle Kinds.**
- `TcpListener { id: u32, port: u16 }` (`READ | WRITE | WAIT`, created by `tcp_listen`, closed by `tcp_close`).
- `UdpSock { id: u32, port: u16 }` (`READ | WRITE | WAIT`, created by `udp_bind`, closed by `tcp_close`).
- `VfsScope { scope }` (`READ` or `READ | WRITE`, granted at spawn only).
- `GateSpawn` (`EXECUTE | WAIT`, granted at spawn only to `afri-httpd`, authorizing `SYS_AFRIGATE_CALL` `95`).
- Accepted connections from `tcp_accept` produce `Kind::Conn { id }` (`READ | WRITE | WAIT`), compatible with `tcp_send`,
  `tcp_recv`, and `tcp_close`. Closing a `TcpListener`, `UdpSock`, or `Conn` via `tcp_close` (call `75`) releases its
  kernel socket slot and clears the process handle entry; exiting or faulting releases all kernel sockets held by `pid`.

**Calls (`80..=86`).**

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 80 | `tcp_listen` | `net_h, port, backlog` | `listener_h` | `E_BADHANDLE`; `E_PERM` (`net_h` wrong kind/rights or `port` not in `listen_ports`); `E_INVAL` (`port == 0` or `port > 65535` or `backlog == 0`); `E_WOULDBLOCK` (port already bound); `E_NOMEM` (handle or listener table full) |
| 81 | `tcp_accept` | `listener_h, peer_out_ptr, timeout_ms` | `conn_h` | `E_BADHANDLE`; `E_PERM` (wrong kind/rights); `E_FAULT` (`peer_out_ptr` 8-byte range not writable user memory); `E_WOULDBLOCK` (deadline expired); `E_CANCELED` (window close requested); `E_NOMEM` (handle table full); `E_NOROUTE` (no active NIC/lease). Writes `[ipv4: [u8; 4], port_be: [u8; 2], 0, 0]` to `peer_out_ptr` via `uaccess` and yields with interrupts enabled while waiting |
| 82 | `udp_bind` | `net_h, port` | `udp_h` | `E_BADHANDLE`; `E_PERM` (`net_h` wrong kind/rights or `port != udp_port`); `E_INVAL` (`port == 0` or `port > 65535`); `E_WOULDBLOCK` (port already bound); `E_NOMEM` |
| 83 | `udp_recv_from` | `udp_h, buf_ptr, cap, addr_out_ptr, timeout_ms` | `nbytes` | `E_BADHANDLE`; `E_PERM`; `E_INVAL` (`cap == 0`); `E_FAULT` (`buf_ptr[..min(cap, 512)]` or `addr_out_ptr[..8]` not writable user memory, checked before wait); `E_TOOBIG` (datagram exceeds `cap`); `E_WOULDBLOCK` (timeout); `E_CANCELED`; `E_NOROUTE`. Writes `[src_ip: [u8; 4], src_port_be: [u8; 2], 0, 0]` and payload via `uaccess` |
| 84 | `udp_send_to` | `udp_h, buf_ptr, len, addr_ptr` | `nbytes` | `E_BADHANDLE`; `E_PERM`; `E_INVAL` (`len == 0`, `len > 512`, or `dst_port == 0`); `E_FAULT` (`buf_ptr[..len]` or `addr_ptr[..8]` not readable user memory); `E_NOROUTE` (no NIC/ARP). Reads `[dst_ip: [u8; 4], dst_port_be: [u8; 2], 0, 0]` and payload via `uaccess` |
| 85 | `vfs_stat` | `scope_h, rel_ptr, rel_len, size_out_ptr` | `0` | `E_BADHANDLE`; `E_PERM` (`scope_h` not `VfsScope` with `READ`); `E_INVAL` (`rel_len == 0 || rel_len > 128`, non-UTF-8, NUL, `\`, control bytes, leading/trailing `/`, `.` or `..` segments); `E_FAULT` (`rel_ptr` not readable or `size_out_ptr[..8]` not writable); `E_NOENT`; `E_NOTFILE`. Writes exact `u64` little-endian file size via `uaccess` |
| 86 | `vfs_read` | `scope_h, rel_ptr, rel_len, offset, buf_ptr, cap` | `nbytes` | `E_BADHANDLE`; `E_PERM`; `E_INVAL` (bad relative path or `cap == 0 || cap > 4096`); `E_FAULT` (`rel_ptr` not readable or `buf_ptr[..cap]` not writable); `E_NOENT`; `E_NOTFILE`. Streams `<= 4096` bytes via uncached storage read (`Fs::read_at_uncached`) and copies via `uaccess` |

Every pointer passed to `81`, `83`, `84`, `85`, `86`, `87`, `88`, `89`, `90`, `91`, `92`, `93`, `94`, `95`, `96`, and `97` MUST be validated with `user_range` and `user_pages_ok` and
copied through `pc/uaccess.rs` inside SMAP bounds, and MUST be covered in `proc_prog_uptr` and `scripts/pc-userptr-test.sh`.

**Narrow LAN DHCPv4 and Router Advertisement Capability (`Grant::LanDhcpRa`, `SC-11b`, Designed 27 Nov 2026).**
- `Grant::LanDhcpRa` spawns ring-3 `userland/afri-dhcpd` with a scoped `Kind::Net` handle (`classes = 0`,
  `listen_ports = [0, 0]`, `udp_port = 67`, `egress = EgressPolicy::Offline`, `lan_dhcp_ra = true`).
- **Zero raw WAN access and zero ambient filesystem authority:** `tcp_dial` (`72`), `dns_a` (`76`), and `tcp_listen`
  (`80`) MUST return `E_PERM`; `udp_bind` (`82`) permits only port `67` (`E_PERM` otherwise) and accepts client
  requests exclusively from `Zone::Lan`, `Zone::Guest`, and `Zone::IoT` (or tagged `802.1Q` VLANs on LAN trunk
  interfaces, never `Zone::Wan`).
- `udp_recv_from` (`83`) writes `[src_ip: [u8; 4], src_port_be: [u8; 2], vlan_id_be: [u8; 2]]` to `addr_out_ptr`
  when the socket was bound from `Grant::LanDhcpRa` (`vlan_id == 0` for untagged LAN; non-zero for `802.1Q` VID).
- `udp_send_to` (`84`) reads `[dst_ip: [u8; 4], dst_port_be: [u8; 2], vlan_id_be: [u8; 2]]`, permits only
  `dst_port == 68` (or `546`) and `dst_ip == 255.255.255.255` or RFC 1918 LAN/VLAN targets (`E_PERM` for WAN,
  CGNAT `100.64.0.0/10`, `127/8`, or `0/8`), and transmits strictly on LAN/VLAN interfaces (tagged `0x8100` when
  `vlan_id > 1`, never on `Zone::Wan`).
- Additional calls for `Grant::LanDhcpRa`:

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 87 | `lan_ra_send` | `net_h, vlan_id, ra_ptr, ra_len` | `0` | `E_BADHANDLE`; `E_PERM` (`net_h` not `Grant::LanDhcpRa`); `E_INVAL` (`vlan_id > 4094`, `ra_len < 16 || ra_len > 512`, or payload not ICMPv6 `type == 134, code == 0`); `E_FAULT` (`ra_ptr[..ra_len]` not readable user memory); `E_NOROUTE` (no LAN interface). Sends an IPv6 link-local (`fe80::1 -> ff02::1`, hop limit `255`) ICMPv6 Router Advertisement onto LAN/VLAN interfaces only |
| 88 | `lan_pd_get` | `net_h, out_ptr` | `0` | `E_BADHANDLE`; `E_PERM` (`net_h` not `Grant::LanDhcpRa`); `E_FAULT` (`out_ptr[..24]` not writable user memory). Writes `[pd_prefix: [u8; 16], pd_len: u8, active: u8, reserved: [u8; 2], dns_ip: [u8; 4]]` via `uaccess` from the active `AfriLink` `/56` `DHCPv6 IA_PD` state and LAN DNS IP |

**Scoped Write, Delete, and List Calls (`89..=91`, `SC-8b`, Designed 28 Nov 2026).**
- Calls `89` and `90` require a `VfsScope` handle with `R_WRITE` (`ScopeKind::Drive` or `ScopeKind::AcmeWrite`), refuse trial boots (`vfs::is_trial_ro() || trial::on_trial() || fs.is_read_only()`) with `E_ROFS` (`-39`), enforce the mandatory `25%` `afrifs` V3 free-space floor (`info.free_blocks * 4 > info.area_blocks` plus `vfs::heap_ok`, returning `E_NOSPC` `-37`), and call `fs.sync()` on committed mutations for power-cut CoW durability.
- Call `91` (`vfs_list`) requires `R_READ` on `VfsScope`, accepts `rel_len == 0` (scope root) or `1..=128` (subdirectory), and writes newline-delimited `F\t<name>\t<size>\n` or `D\t<name>\t0\n` records via `uaccess`.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 89 | `vfs_write_at` | `scope_h, rel_ptr, rel_len, offset, buf_ptr, len` | `nbytes` | `E_BADHANDLE`; `E_PERM` (not `VfsScope` with `R_WRITE`); `E_INVAL` (bad relative path, `len > 4096`, `len == 0 && offset != 0`, or `offset + len > 16 MiB`); `E_FAULT` (`rel_ptr` or `buf_ptr[..len]` not readable user memory); `E_ROFS`; `E_NOSPC`; `E_NOTFILE`; `E_IO`. Offset `0` creates missing parent folders inside scope and truncates/creates the file before writing `len` bytes and calling `fs.sync()`; `offset > 0` writes at `offset <= size` and calls `fs.sync()` |
| 90 | `vfs_delete` | `scope_h, rel_ptr, rel_len` | `0` | `E_BADHANDLE`; `E_PERM` (not `VfsScope` with `R_WRITE`); `E_INVAL` (bad relative path); `E_FAULT` (`rel_ptr` not readable user memory); `E_ROFS`; `E_NOENT`; `E_NOTFILE`; `E_IO`. Unlinks regular file inside scope and calls `fs.sync()` |
| 91 | `vfs_list` | `scope_h, rel_ptr, rel_len, buf_ptr, cap` | `nbytes` | `E_BADHANDLE`; `E_PERM` (not `VfsScope` with `R_READ`, or `ScopeKind::TlsKeys` / `ScopeKind::MailKeys` / `ScopeKind::Relay`); `E_INVAL` (`rel_len > 128`, bad relative path, or `cap == 0 || cap > 4096`); `E_FAULT` (`rel_ptr` not readable when `rel_len > 0`, or `buf_ptr[..cap]` not writable user memory); `E_NOENT`; `E_NOTFILE` |

**AfriHost SC-8c Mail Directory, Atomic Rename, and DNS MX Calls (`92..=94`, Designed 28 Nov 2026).**
- `SRV_MAX_LISTENERS` is widened from `4` to `8` and `SRV_MAX_CONNS` from `12` to `16` so `afri-httpd` (`:80`, `:443`) and `afri-mail` (`:25` SMTP+`STARTTLS`, `:465` SMTPS, `:993` IMAPS) co-host concurrently inside `afrihost_run`.
- Every pointer passed to `92`, `93`, and `94` MUST pass `user_range` and `uaccess::user_pages_ok` / `from_user` / `to_user` (`pc-userptr` and `uaccess-audit.sh`).

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 92 | `vfs_mkdir` | `scope_h, rel_ptr, rel_len` | `0` | `E_BADHANDLE`; `E_PERM` (not `VfsScope` with `R_WRITE`); `E_INVAL` (`rel_len == 0 \|\| rel_len > 128` or bad relative path); `E_FAULT` (`rel_ptr` not readable user memory); `E_ROFS` (`is_trial_ro()`); `E_NOSPC` (`heap_ok` or `25%` free-space floor); `E_NOTFILE`; `E_IO`. Creates missing parent folders and target directory inside scope (idempotent if directory already exists) and commits via `fs.sync()` |
| 93 | `vfs_rename` | `scope_h, old_ptr, old_len, new_ptr, new_len` | `0` | `E_BADHANDLE`; `E_PERM` (not `VfsScope` with `R_WRITE`); `E_INVAL` (bad relative paths or `old == new`); `E_FAULT` (`old_ptr` or `new_ptr` not readable user memory); `E_ROFS`; `E_NOSPC`; `E_NOENT`; `E_NOTFILE`; `E_NOTEMPTY` (`-36` on non-empty target directory overwrite); `E_IO`. Atomically moves a file or empty directory within the same `VfsScope` and commits via `fs.sync()` |
| 94 | `dns_mx` | `net_h, name_ptr, name_len, out_ptr, out_cap, timeout_ms` | `nbytes` | `E_BADHANDLE`; `E_PERM` (not `Kind::Net`, `classes == 0`, or `EgressPolicy` denies DNS/`Offline`); `E_INVAL` (`name_len == 0 \|\| name_len > 253`, invalid DNS hostname, or `out_cap == 0`); `E_FAULT` (`name_ptr` not readable or `out_ptr[..min(out_cap, 253)]` not writable user memory); `E_TOOBIG` (selected MX hostname exceeds `out_cap`); `E_WOULDBLOCK` (existing single-socket `Grant::Net` open); `E_CANCELED`; `E_NOROUTE`; `E_PEERCLOSED`. Queries UDP `53` `QTYPE = MX (15)`, checks reply via `pc/dnscheck.rs`, and writes the lowest-preference valid ASCII MX target hostname (`<= 253` B) into `out_ptr` via `uaccess` |

**AfriGate Dynamic App Execution (`95`, `L2c`, Designed 28 Nov 2026).**
- `Grant::GateSpawn` (slot `7` in `afri-httpd`'s handle table, `grant_private = false`) authorizes `SYS_AFRIGATE_CALL` (`95`).
- Non-reentrant execution contract: `SYS_AFRIGATE_CALL` validates `req_ptr[..req_len]` (`<= 8 KiB`) and `resp_ptr[..resp_cap]` (`<= 16 KiB`, writable via `user_pages_ok(..., true)`) before loading `/srv/apps/<cell>/` via `on_vfs` (returning to the caller's `KSTACK` with `NET_ON == false` prior to spawning). For Daraja `L2c` cells (`DARAJA02` bundle), the kernel checks `foreign::pair().is_none()` (`E_WOULDBLOCK` if busy), spawns `(bridge_slot, foreign_slot)` inside the widened `8`-slot `PROCS` table (`N = 8`, with `ps` preserving `6` slots when extra slots `5..8` are `Free`) with `ScopeKind::AppWork { app, app_len }` and `0` `Grant::Net` (`EgressPolicy::Offline`, `32 MiB` memory cap), redirects worker `fd 1` stdout into a heap-boxed `GateJob` (`<= 16 KiB`), transitions the caller to `State::WaitGate`, and yields via `switch(f)` in the top-level `run_all()` loop. For `.nia` WASM cells, the kernel runs the bounded interpreter with interrupts open (`<= 32 MiB` cap, `timeout_ms.clamp(1, 5000)`).
- On worker completion or deadline expiry (`monotonic_ns() >= GateJob.deadline_ns` or `Ctrl+C`), the kernel immediately terminates and reaps ONLY `(foreign_slot, bridge_slot)` (freeing `CR3`, frames, `VMO_RESERVED`, `KSTACKS`, and `foreign::forget`), switches to the caller's `root` (`mmu::switch_to`) to copy `GateJob.stdout_buf` into `resp_ptr` via `uaccess::to_user` (or `E_WOULDBLOCK` on timeout), volatile-wipes `GateJob` via `drbg::wipe`, writes `procs()[caller_pid].frame.rax`, and transitions the caller back to `State::Runnable`.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 95 | `afrigate_call` | `gate_h, req_ptr, req_len, resp_ptr, resp_cap, timeout_ms` | `resp_len` | `E_BADHANDLE`; `E_PERM` (`gate_h` not `GateSpawn`); `E_INVAL` (`req_len == 0 || req_len > 8192`, `resp_cap == 0 || resp_cap > 16384`, bad serialized header/cell name); `E_FAULT` (`req_ptr[..req_len]` not readable or `resp_ptr[..resp_cap]` not writable user memory); `E_NOENT` (unknown `<cell>` under `/srv/apps/<cell>/`); `E_WOULDBLOCK` (worker pair busy or `timeout_ms.clamp(1, 5000)` deadline exceeded); `E_NOMEM` (slot/frame/VMO exhaustion); `E_IO` |

**AfriCloud SC-2 Node Pairing, Cluster Key Scoping, & Local Network Query (`96`, `W15-1`, Designed 29 Nov 2026).**
- `AfriWall::MAX_LOCAL_PORTS` is widened from `8` to `16`, `SRV_MAX_LISTENERS` from `8` to `12`, `SRV_MAX_CONNS` from `16` to `20`, and `SRV_MAX_UDP` from `2` to `4` so `userland/afri-pair` binds UDP `:51821` and TCP `:4400` concurrently alongside existing AfriHost services.
- `ScopeKind::ClusterKeys` (`R_READ` only) and `ScopeKind::ClusterKeysWrite` (`R_READ | R_WRITE`, granted strictly to `afri-pair`) both resolve to `/etc/afrihost/cluster`, both require private-scope protection in `grant_private`, and BOTH are refused with `E_PERM` in `vfs_list` (`91`) alongside `TlsKeys`, `MailKeys`, and `Relay`. Ring-3 writes, deletes, and renames under `ClusterKeysWrite` are limited to single-segment names `peers.db`, `epoch.dat`, and `cluster.conf`, plus create-once `node.sk` (`off == 0`, `32` or `64` bytes when absent); once `node.sk` exists on `v1()`, any subsequent write, delete, or rename targeting `node.sk` MUST return `E_ROFS` (`ScopeErr::RoFs`).
- UDP `:51821` capability scoping: a `Grant::Net` or `Grant::NetMulti` socket with `udp_port == 51821` and `EgressPolicy::LanOnly` (or `FullWan`, never `Offline`) permits `Zone::Lan` unicast and broadcast (`255.255.255.255` and directed RFC 1918 LAN subnet broadcast) RX and TX through `AfriWall` while strictly dropping `:51821` broadcast on `Zone::Wan`, `Zone::Guest` (`VLAN 20`), and `Zone::IoT` (`VLAN 30`), and refusing `0.0.0.0`.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 96 | `net_local_ip` | `net_h, out_ptr` | `0` | `E_BADHANDLE`; `E_PERM` (`net_h` not `Kind::Net` with `R_READ`); `E_FAULT` (`out_ptr[..16]` fails `user_range` or `user_pages_ok(..., true)`). Writes `[local_ip: [u8; 4], subnet_mask: [u8; 4], gateway_ip: [u8; 4], flags: u32]` (`flags` bit `0` = LAN link up, bit `1` = WAN link up, bits `2..31` = `0`) via `uaccess::to_user` |

**AfriSync Volume Free-Space Query (`97`, `SC-3`, `W15-2`, Designed 29 Nov 2026).**
- Call `97` (`vfs_statfs`) requires a `Kind::VfsScope` handle carrying `R_READ` and validates `out_ptr[..16]` via `user_range` + `uaccess::user_pages_ok(out_ptr, 16, true)` + `uaccess::to_user` (`pc-userptr` and `uaccess-audit.sh`). Returns `[area_blocks: u64le, free_blocks: u64le]` (`4 KiB` blocks from `v1().fs_info()`), or `E_NOENT` (`-32`) if `v1()` is unmounted.

| # | Name | Arguments | Result | Errors |
|---|---|---|---|---|
| 97 | `vfs_statfs` | `scope_h, out_ptr` | `0` | `E_BADHANDLE`; `E_PERM` (`scope_h` not `VfsScope` with `R_READ`); `E_FAULT` (`out_ptr[..16]` not writable user memory); `E_NOENT` (`v1()` unmounted). Writes `[area_blocks: u64le, free_blocks: u64le]` via `uaccess` |

### 7.10 v0.5: Cell display list and image upload (`W16-B` G0, Designed 30 Nov 2026, not built)

Chief Architect: OK WITH CHANGES on the Wave 16 plan (30 Nov 2026), which approved reserving `98` and `99`. PC only. ARM
keeps its 64 to 68 cell calls and refuses `98` and `99` with `E_NOSYS`. Every pointer is validated with `user_range` and
`user_pages_ok` and read with `uaccess::from_user()` (suites `pc-userptr`, `uaccess-audit.sh`). Both calls take the Cell handle
that `cell_open` gave, checked with `cell_handle()` exactly as for calls 64 to 69: `E_BADHANDLE` (bad slot), `E_PERM` (not a Cell
handle), `E_PEERCLOSED` (the window is closed or another process holds it). A call never blocks.

**Display list (`98`, `SYS_CELL_DRAW`).** Arguments `(cell_h, ptr, len)`; `len` is 1 to 65,536. The kernel copies the stream
into a kernel buffer, validates all of it, and only then paints; one bad command rejects the whole stream and paints
nothing (`E_INVAL`). Result `0`. The stream is a list of commands, little-endian, each starting with `op: u8`, `pad: u8`,
`n: u16` (the command's total size in bytes, 8 or more and a multiple of 4). Coordinates are `u16` in LOGICAL window content
pixels (the desk's pixels before the scale S, so 1920 physical at S = 2 is 960) with the origin at the content's top left.
`SYS_CELL_DRAW(cell_h, 0, 0)` (`len = 0`) paints nothing and returns the content size, `w | (h << 16)`, in logical pixels
(call 67 `cell_size` still returns text columns and rows only). Every command is clipped to the window content rectangle and to the
current `CLIP`; nothing a page sends can reach the window chrome or any other window.

| op | Name | Body after the 4-byte head |
|---|---|---|
| 1 | CLIP | `x, y, w, h: u16` (an empty clip hides later commands; `0,0,0xFFFF,0xFFFF` resets to the content rectangle) |
| 2 | FILL | `x, y, w, h: u16`, `rgba: u32` (`0xAARRGGBB`, alpha blends) |
| 3 | BORDER | `x, y, w, h: u16`, `thick: u8, 0, 0, 0`, `rgba: u32` |
| 4 | TEXT | `x, y: u16`, `nbytes: u16`, `face: u8` (0 Latin, 1 Arabic, 2 Devanagari; above 2 is `E_INVAL`), `cap: u8` (clamped to the face's 4 to 45), `rgba: u32` (so the 16-byte head keeps `rgba` aligned), then `nbytes` (1 to 1,024) of UTF-8 padded with zero bytes to a multiple of 4 |
| 5 | IMAGE | `id: u16, 0, 0`, `x, y: u16`, `sx, sy: u16`, `sw, sh: u16` (source rectangle; destination size equals source size, no scaling in v0.5) |

Every pad and reserved byte must be 0. An unknown `op`, a size that does not match the op, text that is not valid UTF-8 (refused, not repaired), a missing
image id, or a source rectangle outside the image (checked with `u32` arithmetic for `sx + sw` and `sy + sh`) is `E_INVAL`. At most 4,096 commands per call.

**Image upload (`99`, `SYS_CELL_IMAGE`).** Five arguments, so no sixth register is needed:
`(cell_h, id_row, wh, ptr, len)` where `id_row = id | (row_start << 16)` (`id` 1 to 32, `row_start` a `u16`) and
`wh = w | (h << 16)` with `w` and `h` each 1 to 1,024.
- `row_start = 0` with `len > 0` creates the image (zero filled, RGBX, 4 bytes per pixel, `0x00RRGGBB`) and copies the
  first strip. A later call with the next `row_start` copies the next strip. `len` is a whole number of rows
  (`len % (4 * w) == 0`), at most 65,536, and `row_start + len / (4 * w) <= h`; otherwise `E_INVAL`. A strip may be sent
  again to overwrite its rows. Strips exist so one call never holds interrupts masked for long (`tick_gap_max_us`).
- `len = 0` frees `id` and `wh` may then be 0 (freeing an id that does not exist is `E_NOENT`).
- A strip with `row_start > 0` for an id not yet created by `row_start = 0` is `E_NOENT`; a strip whose `w` or `h` differs from the
  created image's is `E_INVAL`.
- Limits: `4 * w * h` at most 4 MiB per image, 8 MiB live per window, 32 live ids per window; over a limit is
  `E_NOMEM` and nothing is created. The store is frame-backed pages allocated on first upload (PC only, never static
  `.bss`), so idle RAM does not change while Dira is closed.
- All live images of a window are freed on `EV_CLOSED`, when the window closes, and when the owning process exits.
  A parked process's images stay (they are kernel pages, not its VMOs).

The kernel keeps the validated command stream (64 KiB at most) in a PC-only heap or frame-backed desk buffer, never on the
16 KiB trap stack, and marks the window's damage; the desk then paints it inside the window's content box in z-order, so a
window in front is never painted over.

**Events.** New kinds in `cell_abi.rs`, in bits 28 to 30 as before: `EV_POINTER = 5`, `EV_SCROLL = 6`. Payload bits 0 to 27:
- `EV_POINTER`: bits 0 to 10 `x`, bits 11 to 21 `y` (content pixels, 0 to 2,047, clamped), bits 22 to 23 `button`
  (0 none, 1 left, 2 right, 3 middle), bits 24 to 26 `action` (0 move, 1 down, 2 up), bit 27 reserved 0. Moves are
  coalesced to the latest per poll. Sent only to the focused window under the pointer, and only after the app has called
  `98` or `99` once (so an old text-grid app never sees them).
- `EV_SCROLL`: bits 0 to 15 a signed 16-bit count of wheel notches (positive is down), bits 16 to 27 reserved 0.
  `uart.rs` sends a notch to the cell window when the pointer is over it and the app has called `98` or `99` once; otherwise it goes to
  `desk::term_wheel()` as today.

**Test vectors (to join `pc-userptr` and a new `pc-celldraw` suite).** Each negative case is a kernel address, a
non-canonical address, a wrap past `u64::MAX`, a pointer into an unmapped page, `len` 0 and 65,537 for `98`, an unknown
op, a command size that overruns `len`, bad UTF-8, a strip past `h`, a 4 MiB plus 4 byte image, the 33rd id, the 8 MiB
limit, a free of a missing id, a stale handle after `EV_CLOSED` (`E_PEERCLOSED`), a non-Cell handle (`E_PERM`), a bad slot (`E_BADHANDLE`), `face` 3, a nonzero pad byte,
a strip before the image exists, a strip with a different `w` or `h`, and a call from a process that has no Cell handle.
Each needs a planted-fault control (the check removed must fail the suite). A clip test proves a FILL sent at the
window edge never changes a chrome pixel. `uaccess-audit.sh` lists both new handlers.

### 7.11 v0.5 Extension: Personality 3 (Daraja-Mac CLI, Wave 17 `W17-A`)

Personality `3` (`PERS_DARWIN_X86_64`) extends §7.7's foreign-process hook so relocatable x86-64 / Universal Mach-O
command-line binaries run sandboxed inside the foreign address-space slot (`USER_BASE..USER_BASE + 2^40`) through the
unprivileged `daraja-mac` bridge:
- **Zero new kernel syscalls:** Uses §7.7 calls `17` (`channel_write`), `18` (`channel_read`), `24` (`wait_one`),
  `49..=56` (`fproc_*`), `77` (`random_fill`), `78` (`time_now`), and `79` (`clock_monotonic`).
- **Clean-room Mach-O parsing (`afri-macho`):** All Mach-O `MH_MAGIC_64` / Fat header validation, slice selection,
  `LC_SEGMENT_64` bounds checks, `LC_MAIN` entry resolution, and `LC_DYLD_CHAINED_FIXUPS` / `LC_DYLD_INFO_ONLY` rebase
  and import binding execute strictly inside the sandboxed ring-3 `daraja-mac` server under `W^X` (`fproc_protect` RW
  -> R or RX before `fproc_start`, zero `PROT_EXEC | PROT_WRITE` mappings).
- **Trapped syscalls & stub discipline:** Every `syscall` instruction executed inside `PERS_DARWIN_X86_64` traps at
  `LSTAR` and forwards over the channel to `daraja-mac`, which accepts only calls originating from the bridge-installed
  clean-room `libSystem` trampoline (`common_ret_va`); raw inline `syscall` instructions inside foreign user code are
  terminated with exit code `127`.
- **Fail-closed security:** `spawn_pair` holds the existing capability invariant (`caps.is_empty() && grants.is_empty()`,
  NX required, hardware DRBG required). Code signatures are parsed strictly for inspection/diagnostics while AfriSovera
  capabilities enforce file, heap (`<= 32 MiB` combined cap), clock, and syscall bounds.

## 8. Security considerations

### 8.1 What v0 already guarantees

- User code runs at EL0/CPL 3; kernel memory is mapped EL1-only (ARM) / supervisor-only (x86).
- ARM user code pages are not writable and the stack is execute-never.
- A fault in user mode kills only that process (suites `fault`, `pc-ring3`).
- SEND/RECV check the handle and right on every call (suites `pc-ipc`; ARM Phase 0 demo).

### 8.2 Known gaps in v0 (each tracked in (a private engineering record))

1. **ARM `SYS_AI` and `SYS_SPEAK` dereference user pointers without a range check.** A process can pass a
   kernel virtual address and have the kernel read (AI, SPEAK) or write (AI reply, up to 256 bytes) it.
   This is a privilege-escalation primitive. Required fix: the x86 `user_range()` check — the whole range
   in `[USER_ENTRY, USER_STACK_TOP)`, no overflow, every page user-mapped in the caller's tables — before
   any access. **Severity: high.**
2. **x86 user pages and NX: closed.** `mmu::map_user_in` marks every writable ring-3 page NX (bit 63) once
   EFER.NXE is set at boot, so stack, data and v0.5 memory objects are not executable; pc-vmo jumps into an object
   and the CPU faults. On a CPU without NX (none made since about 2004) the boot line says so, and those pages are
   writable but not guaranteed non-executable, and `vmo_map` refuses every v0.5 object there (`E_PERM`, never `E_NOMEM`: freeing memory cannot help), so §7.6's
   "never executable" holds wherever an object is mapped. (Corrected 14 Nov with S1; it said user pages were never NX.)
3. Window, AI, speech, time and putc calls are **ambient** — any process may call them. In v1 they are
   capability-gated by moving behind channels (§7.3).
4. x86 SEND ignores the endpoint the handle names (one global endpoint, and a blocked receiver is matched
   regardless of endpoint). Harmless with one endpoint, wrong as soon as there are two.
5. A message value of `u64::MAX` is indistinguishable from EPERM.
6. Diagnostic SGI syscalls 16/17 are callable by any ARM process.

### 8.3 Rules for v1 implementers

- Every user pointer MUST be validated (range, overflow, mapping, permission) before the first access, and
  accessed with fault-safe copy routines; TOCTOU on shared buffers MUST be assumed.
- A syscall MUST NOT leak kernel addresses or uninitialised kernel memory in results.
- Rights MUST be checked as "all requested bits present".
- Handle values SHOULD be randomised per process so that a stale handle is unlikely to name a new object.

## 9. Versioning

- The ABI version is a single integer. v0 is the code today; v1 is §7.
- From v1 on, a process image declares its ABI version in its header; the kernel MUST refuse an image that
  declares a version it does not implement, with `E_NOSYS` from `process_spawn`.
- Syscall numbers are never reused for a different meaning. A removed call returns `E_NOSYS` forever.
- New calls take new numbers; new arguments to an existing call require a new number.
- Within one ABI version, reserved rights bits and reserved fields MUST be zero on input.

## 10. Test vectors

### 10.1 v0 (each is exercised by the named suite or can be added to it)

| # | Arch | Setup | Call | Expected |
|---|---|---|---|---|
| V0-1 | both | caps[0] = {endpoint 0, SEND} | SEND(h=0, 42) with a receiver blocked on caps RECV | returns 0; receiver's RECV returns 42 (`pc-ipc`) |
| V0-2 | both | caps[0] = {endpoint 0, RECV} only | SEND(h=0, 1) | EPERM (`0xFFFFFFFFFFFFFFFF`) |
| V0-3 | both | — | SEND(h=4, 1) (h ≥ N_CAPS) | EPERM |
| V0-4 | both | caps[1] empty | RECV(h=1) | EPERM |
| V0-5 | ARM | — | x8 = 99 | EPERM |
| V0-6 | x86 | — | rax = 99 | EPERM |
| V0-7 | x86 | — | SYS_AI(prompt_ptr = 0xFFFF_8000_0000_0000, 4, …) | EPERM, kernel survives |
| V0-8 | both | — | user writes to its code page | process killed, others continue (`fault`, `pc-ring3`) |
| V0-9 | x86 single-task | — | SYS_WHOAMI | 3 |
| V0-10 | both | — | SLEEP(100) | returns ≥ 100 and ≤ 5000 (`sleep-syscall`) |
| V0-11 | ARM | — | SYS_AI(prompt_ptr = kernel VA, …) | **today: kernel reads it (gap §8.2-1). Required: EPERM.** |

### 10.2 v1 conformance (to be written with the implementation)

| # | Call | Expected |
|---|---|---|
| V1-1 | `handle_dup(h, rights ∪ {bit not held})` | `E_PERM` |
| V1-2 | `channel_write` of a handle without `TRANSFER` | `E_PERM`, handle still in sender's table |
| V1-3 | `channel_write` of a handle with `TRANSFER` | sender's slot empty; receiver gets a new handle naming the same koid |
| V1-4 | `channel_read` with bytes_cap = 0 on a 10-byte message | `E_TOOBIG`; first 8 bytes of buffer = `0A 00 00 00 00 00 00 00`; message still queued |
| V1-5 | close one end; `channel_read` the other | `E_PEERCLOSED` once the queue is empty |
| V1-6 | any call with a pointer `0xFFFF_FFFF_FFFF_FFF0`, len 32 | `E_FAULT` (overflow) |
| V1-7 | `handle_info` on a channel handle | type = 2 (channel), rights as granted |

## 11. References

- ADR 0001, ADR 0004; docs/01-kernel-mansa.md; docs/10-security-model.md.
- seL4 Reference Manual (capabilities, IPC); Fuchsia Zircon syscall and handle documentation (the v1
  channel/VMO/rights model is deliberately close to Zircon's so its literature applies).
- AMD64 APM vol. 2 §6.1 (SYSCALL/SYSRET register use); Arm ARM D1.10 (exception entry, ESR_EL1.EC).
- System V Application Binary Interface, AMD64 Architecture Processor Supplement (process start, auxiliary
  vector); the ELF specification; Linux manual pages `syscall(2)`, `arch_prctl(2)` (facts only, §7.7).
