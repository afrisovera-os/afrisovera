#!/usr/bin/env python3
"""Write the nia-memcap modules (claude/nia-memcap, NIA_MEMORY_CAP_PLAN.md and the architect's OK of 22 Nov): the
per-app memory cap, a custom section `afri.memory` whose body is one uleb, the cap in bytes.

  memcap-wasm.py DIR      writes DIR/NAME.wasm and prints one line per module: NAME KIND EXPECT
                          KIND cap    -> print(1), then "[nia] TRAP: out of bounds memory access (past the app's
                                         afri.memory cap)" and the line "[nia] past the app's memory cap of 8 KiB
                                         (afri.memory)"; print(2) never runs
                          KIND runs   -> print(1) and print(2), no TRAP
                          KIND parse  -> "[nia] parse error: EXPECT"
  memcap-wasm.py --rust   prints m1, m1nocap, m2, m3 and m10 as Rust arrays for the host test

Every module imports afri.print, declares one 64 KiB memory, exports run and lists print and putc (m9 adds draw),
so it runs as an unverified disk app would. The afri.memory section comes after the data section, where LLVM puts
custom sections, so the load rules are checked after every section.
  m1       cap 8 KiB: store at 8188 (fine), print 1, store at 8192 (TRAP on the cap), print 2 never runs
  m1nocap  the same code with no section: prints 1 and 2 (the control: the cap is what stops m1)
  m2       a data segment ending at 8193, cap 8 KiB: refused at load
  m3       global 0 (a mutable i32, the stack pointer) starting at 12288, cap 8 KiB: refused at load
  m4       two afri.memory sections: refused
  m5..m7   cap 5000 (not a multiple of 4 KiB), cap 0, cap 131072 (past 64 KiB): refused
  m8       a uleb of six bytes: refused
  m9       cap 8 KiB, lists draw: win_text_run with a buffer at 8190 of length 4 runs past the cap: TRAP, through
           the same check every host call's buffer uses
  m10      the edges that load: cap 8 KiB, a data segment ending at exactly 8192, global 0 at exactly 8192, a
           store at 8188: prints 1 and 2
"""
import os
import sys

I32 = 0x7F
CAP = 8192
TRAP_TEXT = "out of bounds memory access (past the app's afri.memory cap)"
CAP_LINE = "[nia] past the app's memory cap of 8 KiB (afri.memory)"
BAD_SECTION = 'bad afri.memory section'
OFF_GRID = 'afri.memory cap must be a multiple of 4 KiB, from 4 to 64 KiB'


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


def custom(nm, body):
    return section(0, name(nm) + body)


def memsec(body):
    return custom(b'afri.memory', body)


def cap(n):
    return memsec(uleb(n))


def permlist(perms):
    return custom(b'afri.permissions', uleb(len(perms)) + b''.join(name(p) for p in perms))


def c(v):
    return b'\x41' + sleb(v)


def functype(params, results):
    return b'\x60' + uleb(len(params)) + bytes(params) + uleb(len(results)) + bytes(results)


def module(code, imports=((b'print', 0),), extra_types=(), data=b'', globals_=b'', tail=b'', perms=(b'print', b'putc')):
    """types: 0 = (i32) -> (), 1 = () -> (), then extra_types. Imports from afri, then one function `run`."""
    types = [functype([I32], []), functype([], [])] + list(extra_types)
    m = b'\0asm\x01\0\0\0'
    m += section(1, uleb(len(types)) + b''.join(types))
    m += section(2, uleb(len(imports)) + b''.join(name(b'afri') + name(n) + b'\x00' + uleb(t) for n, t in imports))
    m += section(3, b'\x01\x01')
    m += section(5, b'\x01\x00\x01')  # one memory, min 1 page, no max
    if globals_:
        m += section(6, globals_)
    m += section(7, b'\x01' + name(b'run') + b'\x00' + uleb(len(imports)))
    body = b'\x00' + code + b'\x0B'
    m += section(10, b'\x01' + uleb(len(body)) + body)
    if data:
        m += section(11, data)
    m += permlist(list(perms))
    return m + tail


def store(addr, v):
    return c(addr) + c(v) + b'\x36\x02\x00'  # i32.store align=2 offset=0


def pr(v):
    return c(v) + b'\x10\x00'


M1_CODE = store(CAP - 4, 5) + pr(1) + store(CAP, 6) + pr(2)
ONE_BYTE_AT = lambda off: b'\x01\x00' + c(off) + b'\x0B' + b'\x01\x2A'  # one active segment, one byte
SP_AT = lambda v: b'\x01\x7F\x01' + c(v) + b'\x0B'  # one global: mutable i32 = v

MODULES = [
    ('m1', 'cap', '', module(M1_CODE, tail=cap(CAP))),
    ('m1nocap', 'runs', '', module(M1_CODE)),
    ('m2', 'parse', "data segment past the app's memory cap (afri.memory)",
     module(pr(1) + pr(2), data=ONE_BYTE_AT(CAP), tail=cap(CAP))),
    ('m3', 'parse', "stack pointer past the app's memory cap (afri.memory)",
     module(pr(1) + pr(2), globals_=SP_AT(12288), tail=cap(CAP))),
    ('m4', 'parse', 'two afri.memory sections', module(pr(1) + pr(2), tail=cap(CAP) + cap(CAP))),
    ('m5', 'parse', OFF_GRID, module(pr(1) + pr(2), tail=cap(5000))),
    ('m6', 'parse', OFF_GRID, module(pr(1) + pr(2), tail=cap(0))),
    ('m7', 'parse', OFF_GRID, module(pr(1) + pr(2), tail=cap(131072))),
    ('m8', 'parse', BAD_SECTION, module(pr(1) + pr(2), tail=memsec(b'\x80\x80\x80\x80\x80\x00'))),
    ('m9', 'cap', '',
     module(pr(1) + c(0) + c(0) + c(0) + c(CAP - 2) + c(4) + c(0) + b'\x10\x01' + pr(2),
            imports=((b'print', 0), (b'win_text_run', 2)), extra_types=[functype([I32] * 6, [])],
            perms=(b'print', b'putc', b'draw'), tail=cap(CAP))),
    ('m10', 'runs', '',
     module(store(CAP - 4, 7) + pr(1) + pr(2), data=ONE_BYTE_AT(CAP - 1), globals_=SP_AT(CAP), tail=cap(CAP))),
]


def rust(nm, b):
    out = ['pub const %s: &[u8] = &[' % nm.upper()]
    for i in range(0, len(b), 16):
        out.append('    ' + ', '.join('0x%02X' % x for x in b[i:i + 16]) + ',')
    out.append('];')
    return '\n'.join(out)


def main():
    if len(sys.argv) == 2 and sys.argv[1] == '--rust':
        for n, _, _, b in MODULES:
            if n in ('m1', 'm1nocap', 'm2', 'm3', 'm9', 'm10'):
                print(rust(n, b))
        return
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    d = sys.argv[1]
    os.makedirs(d, exist_ok=True)
    for n, kind, expect, b in MODULES:
        with open(os.path.join(d, n + '.wasm'), 'wb') as f:
            f.write(b)
        print(n, kind, expect)


if __name__ == '__main__':
    main()
