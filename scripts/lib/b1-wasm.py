#!/usr/bin/env python3
"""Write b1test.wasm, Wave 9 B1's multi-MiB neural weight streaming test app (test-apps feature only).

  b1-wasm.py DIR           writes DIR/b1test.wasm and prints expected checksums / SHA-256
  b1-wasm.py --rust        prints it as the Rust array kernel/src/nia.rs embeds under test-apps

Modes (first key from getkey):
  w  stream 2,097,216 B (.afriw 64 B header + 2 MiB deterministic payload) to model.afriw in 16 KiB chunks, commit,
     check file_size
  r  stream model.afriw back via file_read_at in 16 KiB chunks, check total bytes, rolling checksum, EOF (0), and
     negative offset (-3)
  t  stream bad.afriw with 1 payload byte flipped at ~1 MiB against the original SHA-256 header (tamper control)
  a  open aborted.afriw, append 160 KiB, then TRAP mid-stream (must clean .tmp.aborted.afriw and restore dirty_cap)
  o  stream over.afriw past the 25% free-space floor until file_append returns -3, then commit (-3) and size (-1)
"""
import hashlib
import struct
import sys

I32 = 0x7F
END = b'\x0B'
DROP = b'\x1A'


def uleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def sleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if (n == 0 and not b & 0x40) or (n == -1 and b & 0x40):
            out.append(b)
            return bytes(out)
        out.append(b | 0x80)


def section(sid, body):
    return bytes([sid]) + uleb(len(body)) + body


def name(b):
    return uleb(len(b)) + b


def c(v):
    return b'\x41' + sleb(v)


def call(f):
    return b'\x10' + uleb(f)


def lg(i):
    return b'\x20' + uleb(i)


def ls(i):
    return b'\x21' + uleb(i)


def functype(params, results):
    return b'\x60' + uleb(len(params)) + bytes(params) + uleb(len(results)) + bytes(results)


BLOCK, LOOP, IF = b'\x02\x40', b'\x03\x40', b'\x04\x40'
BR, BR_IF, RET = b'\x0C', b'\x0D', b'\x0F'
ADD, MUL, AND, XOR, EQ, LT_S, GE_U = b'\x6A', b'\x6C', b'\x71', b'\x73', b'\x46', b'\x48', b'\x4F'
LOAD8_U, STORE8 = b'\x2D\x00', b'\x3A\x00'

T_V_I, T_I, T_VV, T_II_V, T_II_I, T_I_I, T_III_I, T_IIIII_I = range(8)
TYPES = [
    functype([I32], []),
    functype([], [I32]),
    functype([], []),
    functype([I32, I32], []),
    functype([I32, I32], [I32]),
    functype([I32], [I32]),
    functype([I32, I32, I32], [I32]),
    functype([I32] * 5, [I32]),
]
IMPORTS = [
    (b'print', T_V_I),
    (b'getkey', T_I),
    (b'file_size', T_II_I),
    (b'file_read_at', T_IIIII_I),
    (b'file_open_write', T_II_I),
    (b'file_append', T_III_I),
    (b'file_commit', T_I_I),
]
PRINT, GETKEY, SIZE, READ_AT, OPEN, APPEND, COMMIT = range(7)
RUN, FILL, SUM_STEP = 7, 8, 9
PERMS = [b'print', b'putc', b'input', b'file']

CHUNK = 16384
CHUNKS = 128  # 128 * 16 KiB = 2 MiB (2,097,152 B) payload
PAYLOAD_LEN = CHUNK * CHUNKS
HDR_LEN = 64
TOTAL_LEN = HDR_LEN + PAYLOAD_LEN

HDR_AT = 64
WBUF = 4096
RBUF = 24576
NAMES = {
    b'model.afriw': 0,
    b'bad.afriw': 16,
    b'aborted.afriw': 32,
    b'over.afriw': 48,
}


def nm(n):
    return c(NAMES[n]) + c(len(n))


def build_payload():
    out = bytearray(PAYLOAD_LEN)
    for ch in range(CHUNKS):
        base = ch * CHUNK
        v = ch * 13 + 1
        for i in range(CHUNK):
            out[base + i] = (i * 7 + v) & 255
    return bytes(out)


def build_header(payload_sha256):
    return (
        b'AFRIW001'
        + struct.pack('<IIQ', 1, 0, PAYLOAD_LEN)
        + payload_sha256
        + b'\x00' * 8
    )


def rolling_sum(b):
    h = 0
    for x in b:
        h = (h * 31 + x) & 0xFFFFFFFF
    return h - (1 << 32) if h >= (1 << 31) else h


PAYLOAD = build_payload()
PAYLOAD_SHA = hashlib.sha256(PAYLOAD).digest()
PAYLOAD_SHA_HEX = PAYLOAD_SHA.hex()
HDR = build_header(PAYLOAD_SHA)
FULL_BLOB = HDR + PAYLOAD
WHOLE_SHA_HEX = hashlib.sha256(FULL_BLOB).hexdigest()
SUM_FULL = rolling_sum(FULL_BLOB)

# fill(buf, chunk_idx): writes CHUNK bytes of ((i * 7 + chunk_idx * 13 + 1) & 255). Locals: 2 i.
FILL_BODY = (
    b'\x01\x01\x7F'
    + c(0) + ls(2)
    + BLOCK + LOOP
    + lg(2) + c(CHUNK) + GE_U + BR_IF + uleb(1)
    + lg(0) + lg(2) + ADD
    + lg(2) + c(7) + MUL + lg(1) + c(13) + MUL + ADD + c(1) + ADD + c(255) + AND
    + STORE8 + uleb(0)
    + lg(2) + c(1) + ADD + ls(2)
    + BR + uleb(0)
    + END + END + END
)

# sum_step(h, buf, len) -> updated rolling hash. Locals: 3 i.
SUM_BODY = (
    b'\x01\x01\x7F'
    + c(0) + ls(3)
    + BLOCK + LOOP
    + lg(3) + lg(2) + GE_U + BR_IF + uleb(1)
    + lg(0) + c(31) + MUL + lg(1) + lg(3) + ADD + LOAD8_U + uleb(0) + ADD + ls(0)
    + lg(3) + c(1) + ADD + ls(3)
    + BR + uleb(0)
    + END + END
    + lg(0) + END
)


def p(expr):
    return expr + call(PRINT)


def mode(key, body):
    return lg(0) + c(ord(key)) + EQ + IF + body + RET + END


# Locals in run(): 0 key, 1 i, 2 r, 3 h, 4 total
WRITE_MODEL = (
    p(nm(b'model.afriw') + call(OPEN))
    + p(c(1) + c(HDR_AT) + c(HDR_LEN) + call(APPEND))
    + c(0) + ls(1) + c(0) + ls(2)
    + BLOCK + LOOP
    + lg(1) + c(CHUNKS) + GE_U + BR_IF + uleb(1)
    + c(WBUF) + lg(1) + call(FILL)
    + c(1) + c(WBUF) + c(CHUNK) + call(APPEND) + ls(2)
    + lg(1) + c(1) + ADD + ls(1)
    + BR + uleb(0)
    + END + END
    + p(lg(2))
    + p(c(1) + call(COMMIT))
)

READ_MODEL = (
    p(nm(b'model.afriw') + call(SIZE))
    + c(0) + ls(1)  # off = 0
    + c(0) + ls(3)  # h = 0
    + c(0) + ls(4)  # total = 0
    + BLOCK + LOOP
    + nm(b'model.afriw') + lg(1) + c(RBUF) + c(CHUNK) + call(READ_AT) + ls(2)
    + lg(2) + c(1) + LT_S + BR_IF + uleb(1)
    + lg(3) + c(RBUF) + lg(2) + call(SUM_STEP) + ls(3)
    + lg(4) + lg(2) + ADD + ls(4)
    + lg(1) + lg(2) + ADD + ls(1)
    + BR + uleb(0)
    + END + END
    + p(lg(4))
    + p(lg(3))
    + p(nm(b'model.afriw') + c(TOTAL_LEN) + c(RBUF) + c(64) + call(READ_AT))
    + p(nm(b'model.afriw') + c(-1) + c(RBUF) + c(16) + call(READ_AT))
)

WRITE_TAMPER = (
    p(nm(b'bad.afriw') + call(OPEN))
    + p(c(1) + c(HDR_AT) + c(HDR_LEN) + call(APPEND))
    + c(0) + ls(1) + c(0) + ls(2)
    + BLOCK + LOOP
    + lg(1) + c(CHUNKS) + GE_U + BR_IF + uleb(1)
    + c(WBUF) + lg(1) + call(FILL)
    + lg(1) + c(64) + EQ + IF
    + c(WBUF) + c(WBUF) + LOAD8_U + uleb(0) + c(1) + XOR + STORE8 + uleb(0)
    + END
    + c(1) + c(WBUF) + c(CHUNK) + call(APPEND) + ls(2)
    + lg(1) + c(1) + ADD + ls(1)
    + BR + uleb(0)
    + END + END
    + p(lg(2))
    + p(c(1) + call(COMMIT))
)

ABORT_TRAP = (
    p(nm(b'aborted.afriw') + call(OPEN))
    + c(WBUF) + c(0) + call(FILL)
    + c(0) + ls(1) + c(0) + ls(2)
    + BLOCK + LOOP
    + lg(1) + c(10) + GE_U + BR_IF + uleb(1)
    + c(1) + c(WBUF) + c(CHUNK) + call(APPEND) + ls(2)
    + lg(1) + c(1) + ADD + ls(1)
    + BR + uleb(0)
    + END + END
    + p(lg(2))
    + p(c(1) + c(65500) + c(1024) + call(APPEND))  # past 64 KiB WASM_MEM -> TRAP
)

OVER_BUDGET = (
    p(nm(b'over.afriw') + call(OPEN))
    + c(WBUF) + c(0) + call(FILL)
    + c(0) + ls(1) + c(0) + ls(2)
    + BLOCK + LOOP
    + lg(1) + c(1024) + GE_U + BR_IF + uleb(1)
    + c(1) + c(WBUF) + c(CHUNK) + call(APPEND) + ls(2)
    + lg(2) + c(0) + LT_S + BR_IF + uleb(1)
    + lg(1) + c(1) + ADD + ls(1)
    + BR + uleb(0)
    + END + END
    + p(lg(1))
    + p(lg(2))
    + p(c(1) + call(COMMIT))
    + p(nm(b'over.afriw') + call(SIZE))
)

RUN_BODY = (
    b'\x01\x04\x7F'
    + call(GETKEY) + ls(0)
    + mode('w', WRITE_MODEL)
    + mode('r', READ_MODEL)
    + mode('t', WRITE_TAMPER)
    + mode('a', ABORT_TRAP)
    + mode('o', OVER_BUDGET)
    + END
)


def b1test():
    data = bytearray(128)
    for n, at in NAMES.items():
        data[at:at + len(n)] = n
    data[HDR_AT:HDR_AT + HDR_LEN] = HDR
    bodies = [RUN_BODY, FILL_BODY, SUM_BODY]
    ftypes = [T_VV, T_II_V, T_III_I]
    code = uleb(len(bodies)) + b''.join(uleb(len(x)) + x for x in bodies)
    return (
        b'\x00asm\x01\x00\x00\x00'
        + section(1, uleb(len(TYPES)) + b''.join(TYPES))
        + section(2, uleb(len(IMPORTS)) + b''.join(name(b'afri') + name(n) + b'\x00' + uleb(t) for n, t in IMPORTS))
        + section(3, uleb(len(ftypes)) + b''.join(uleb(t) for t in ftypes))
        + section(5, b'\x01\x00\x01')
        + section(7, b'\x01' + name(b'run') + b'\x00' + uleb(RUN))
        + section(10, code)
        + section(11, b'\x01\x00' + c(0) + END + uleb(len(data)) + bytes(data))
        + section(0, name(b'afri.permissions') + uleb(len(PERMS)) + b''.join(name(x) for x in PERMS))
    )


def main():
    t = b1test()
    if sys.argv[1:] == ['--rust']:
        print('// scripts/lib/b1-wasm.py --rust (%d bytes)' % len(t))
        print('static WASM_B1TEST: [u8; %d] = [' % len(t))
        for k in range(0, len(t), 16):
            print('    ' + ' '.join('0x%02X,' % b for b in t[k:k + 16]))
        print('];')
        return
    import os
    os.makedirs(sys.argv[1], exist_ok=True)
    open(os.path.join(sys.argv[1], 'b1test.wasm'), 'wb').write(t)
    print(
        'b1test.wasm %d bytes TOTAL %d PAYLOAD_SHA %s WHOLE_SHA %s SUM_FULL %d'
        % (len(t), TOTAL_LEN, PAYLOAD_SHA_HEX, WHOLE_SHA_HEX, SUM_FULL)
    )


if __name__ == '__main__':
    main()
