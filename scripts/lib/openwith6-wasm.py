#!/usr/bin/env python3
"""Write the A8 grant's test apps for A6's calls (claude/nia-grant6, the architect's request of 22 Nov for the SDK's
OpenedFile): apps WITHOUT `file` (they list print, putc and input) that use the per-file grant through file_size,
file_read_at and the write stream (file_open_write, file_append, file_commit).

  openwith6-wasm.py DIR      writes DIR/ow4.wasm, ow5.wasm, ow6.wasm and prints one line per app: NAME CALL

Three apps, not nine: the VFS holds 24 files and the kernel writes 12 at boot, so the disk image keeps room for b.csv
and its sidecar. Each app: n = opened(64, 32), print(n); k = getkey() picks the THIRD name (1 other.txt, 2
b.csv.long, 3 c.csv.fmt); then CALL on the opened name, print; CALL on the name + ".fmt", print; then CALL on the
third name, print. They run after ow1 has written b.csv ("1,2") and b.csv.fmt ("1,2"), so opened with b.csv the prints
are 5 3 3 and the third name is refused (DENIED, TRAP): its print never comes. For the stream, CALL is
file_open_write, then file_append of "1,2" and file_commit, whose result (3) is printed; the third name is refused at
file_open_write. Started without a file: opened gives 0 and the first CALL is refused.
  ow4  file_size      ow5  file_read_at      ow6  the stream (file_open_write)
"""
import os
import sys

END = b'\x0B'


def uleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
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


def name(s):
    return uleb(len(s)) + s


def sec(i, b):
    return bytes([i]) + uleb(len(b)) + b


def vec(xs):
    return uleb(len(xs)) + b''.join(xs)


C = lambda v: b'\x41' + sleb(v)
CALL = lambda i: b'\x10' + uleb(i)
GET = lambda i: b'\x20' + uleb(i)
SET = lambda i: b'\x21' + uleb(i)
ADD, SUB, MUL = b'\x6a', b'\x6b', b'\x6c'
DROP = b'\x1a'
LOAD8 = b'\x2d\x00\x00'
OPENED, PRINT, SIZE, READ_AT, OPEN, APPEND, COMMIT, GETKEY = range(8)
THIRDS = [b'other.txt', b'b.csv.long', b'c.csv.fmt']
CALLS = ['file_size', 'file_read_at', 'file_open_write']
T_BASE, T_STEP, T_LEN = 400, 16, 460  # third name k-1 at 400 + 16 * (k-1); its length byte at 460 + (k-1)


def use(call, ptr, ln):
    """CALL on the name at ptr (length code ln), leaving one i32 to print."""
    if call == 'file_size':
        return ptr + ln + CALL(SIZE)
    if call == 'file_read_at':
        return ptr + ln + C(0) + C(300) + C(10) + CALL(READ_AT)
    # the stream: open, append "1,2", commit
    return ptr + ln + CALL(OPEN) + DROP + C(1) + C(200) + C(3) + CALL(APPEND) + DROP + C(1) + CALL(COMMIT)


def app(call):
    types = [b'\x60\x02\x7f\x7f\x01\x7f', b'\x60\x01\x7f\x00', b'\x60\x05\x7f\x7f\x7f\x7f\x7f\x01\x7f', b'\x60\x00\x00',
             b'\x60\x03\x7f\x7f\x7f\x01\x7f', b'\x60\x01\x7f\x01\x7f', b'\x60\x00\x01\x7f']
    imps = [(b'opened', 0), (b'print', 1), (b'file_size', 0), (b'file_read_at', 2), (b'file_open_write', 0),
            (b'file_append', 4), (b'file_commit', 5), (b'getkey', 6)]
    imps = [name(b'afri') + name(n) + b'\x00' + uleb(t) for n, t in imps]
    # locals: 0 = n (the opened name's length), 1 = j (the key minus '1', 0..2)
    third_ptr = C(T_STEP) + GET(1) + MUL + C(T_BASE) + ADD
    third_len = GET(1) + C(T_LEN) + ADD + LOAD8
    third_use = (third_ptr + third_len + CALL(OPEN) + CALL(PRINT)) if call == 'file_open_write' \
        else use(call, third_ptr, third_len) + CALL(PRINT)
    body = (C(64) + C(32) + CALL(OPENED) + SET(0) + GET(0) + CALL(PRINT)
            + CALL(GETKEY) + C(0x31) + SUB + C(3) + b'\x70' + SET(1)          # j = (key - '1') rem_u 3
            + use(call, C(64), GET(0)) + CALL(PRINT)
            + GET(0) + C(64) + ADD + C(0x746d662e) + b'\x36\x02\x00'          # ".fmt" after the name
            + use(call, C(64), GET(0) + C(4) + ADD) + CALL(PRINT)
            + third_use)
    func = vec([b'\x02\x7f']) + body + END
    data = bytearray(b'1,2' + bytes(T_LEN + 3 - 200 - 3))  # "1,2" at 200
    for i, t in enumerate(THIRDS):
        o = T_BASE - 200 + T_STEP * i
        data[o:o + len(t)] = t
        data[T_LEN - 200 + i] = len(t)
    m = b'\0asm\x01\x00\x00\x00' + sec(1, vec(types)) + sec(2, vec(imps)) + sec(3, vec([b'\x03']))
    m += sec(5, vec([b'\x00\x01'])) + sec(7, vec([name(b'run') + b'\x00' + uleb(len(imps))]))
    m += sec(10, vec([uleb(len(func)) + func]))
    m += sec(11, vec([b'\x00' + C(200) + END + uleb(len(data)) + bytes(data)]))
    m += sec(0, name(b'afri.permissions') + b'\x03' + name(b'print') + name(b'putc') + name(b'input'))
    return m


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    d = sys.argv[1]
    os.makedirs(d, exist_ok=True)
    for k, call in enumerate(CALLS):
        n = 'ow%d' % (k + 4)
        open(os.path.join(d, n + '.wasm'), 'wb').write(app(call))
        print(n, call)


if __name__ == '__main__':
    main()
