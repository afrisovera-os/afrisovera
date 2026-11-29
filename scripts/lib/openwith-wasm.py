#!/usr/bin/env python3
"""Write A8's test apps (claude/nia-a8, OPEN_WITH_PLAN.md section 7): apps WITHOUT `file` (they list print and putc
only) that use the per-file grant of the file they were opened with.

  openwith-wasm.py DIR      writes DIR/ow1.wasm, ow2.wasm, ow3.wasm
  openwith-wasm.py --rust   prints the three as Rust arrays (fuzz-host's host test embeds them)

Each app: n = opened(64, 32), print(n); file_write(name, "1,2") print; file_read(name) print; then name + ".fmt":
file_write print; then a THIRD name, file_read print. Opened with b.csv the prints are 5 3 3 3 and the third name is
refused (DENIED, TRAP), so its print never comes. The third name is:
  ow1  other.txt    (another file)
  ow2  b.csv.long   (a longer name that starts with the opened name: no prefix matching)
  ow3  c.csv.fmt    (another file's sidecar)
Started without a file: opened gives 0 and the first file_write is refused.
"""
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
ADD = b'\x6a'
OPENED, PRINT, READ, WRITE = range(4)
THIRD = {'ow1': b'other.txt', 'ow2': b'b.csv.long', 'ow3': b'c.csv.fmt'}


def app(third):
    types = [b'\x60\x02\x7f\x7f\x01\x7f', b'\x60\x01\x7f\x00', b'\x60\x04\x7f\x7f\x7f\x7f\x01\x7f', b'\x60\x00\x00']
    imps = [name(b'afri') + name(b'opened') + b'\x00\x00', name(b'afri') + name(b'print') + b'\x00\x01',
            name(b'afri') + name(b'file_read') + b'\x00\x02', name(b'afri') + name(b'file_write') + b'\x00\x02']
    body = (C(64) + C(32) + CALL(OPENED) + SET(0) + GET(0) + CALL(PRINT)
            + C(64) + GET(0) + C(200) + C(3) + CALL(WRITE) + CALL(PRINT)
            + C(64) + GET(0) + C(300) + C(10) + CALL(READ) + CALL(PRINT)
            + GET(0) + C(64) + ADD + C(0x746d662e) + b'\x36\x02\x00'          # ".fmt" after the name
            + C(64) + GET(0) + C(4) + ADD + C(200) + C(3) + CALL(WRITE) + CALL(PRINT)
            + C(400) + C(len(third)) + C(300) + C(10) + CALL(READ) + CALL(PRINT))
    func = vec([b'\x01\x7f']) + body + END
    data = b'1,2' + bytes(197) + third  # "1,2" at 200, the third name at 400
    m = b'\0asm\x01\x00\x00\x00' + sec(1, vec(types)) + sec(2, vec(imps)) + sec(3, vec([b'\x03']))
    m += sec(5, vec([b'\x00\x01'])) + sec(7, vec([name(b'run') + b'\x00\x04'])) + sec(10, vec([uleb(len(func)) + func]))
    m += sec(11, vec([b'\x00' + C(200) + END + uleb(len(data)) + data]))
    m += sec(0, name(b'afri.permissions') + b'\x02' + name(b'print') + name(b'putc'))
    return m


def main():
    if sys.argv[1:] == ['--rust']:
        for k, third in THIRD.items():
            b = app(third)
            rows = [' '.join('0x%02X,' % x for x in b[i:i + 16]) for i in range(0, len(b), 16)]
            print('// scripts/lib/openwith-wasm.py --rust: %s.wasm (third name %s)' % (k, third.decode()))
            print('const %s: &[u8] = &[\n%s\n];' % (k.upper(), '\n'.join('    ' + r for r in rows)))
        return
    import os
    os.makedirs(sys.argv[1], exist_ok=True)
    for k, third in THIRD.items():
        open(os.path.join(sys.argv[1], k + '.wasm'), 'wb').write(app(third))
    print('ow1.wasm ow2.wasm ow3.wasm')


if __name__ == '__main__':
    main()
