#!/usr/bin/env python3
"""Generate deterministic, path-free x86-64 Mach-O test executables for pc-mac1-test.sh.

Written from published Mach-O format documentation and System V AMD64 ABI (clean-room).
Produces small MH_EXECUTE|MH_PIE Mach-O binaries with __PAGEZERO, __TEXT (R|X), __DATA (R|W),
LC_LOAD_DYLIB (/usr/lib/libSystem.B.dylib), LC_MAIN, and LC_DYLD_INFO_ONLY bind opcodes
so CI runs reproducibly without needing an external macOS cross-linker.
"""
import os
import struct
import sys


class Asm:
    def __init__(self, text_fileoff=0x1000):
        self.code = bytearray()
        self.text_va = 0x1_0000_0000 + text_fileoff
        self.data_off = 0
        self.ro_blobs = bytearray()
        self.ro_patches = []   # (code_pos_of_rel32, ro_off)
        self.got_syms = []     # [sym_bytes]
        self.got_patches = []  # (code_pos_of_rel32, got_idx)
        self.labels = {}
        self.jumps = []        # (code_pos_of_rel32, op_type, label)

    def ro(self, data: bytes) -> int:
        off = len(self.ro_blobs)
        self.ro_blobs += data
        return off

    def got(self, sym: bytes) -> int:
        if sym in self.got_syms:
            return self.got_syms.index(sym)
        self.got_syms.append(sym)
        return len(self.got_syms) - 1

    def label(self, name: str):
        self.labels[name] = len(self.code)

    def emit(self, b: bytes):
        self.code += b

    def lea_ro(self, reg_modrm_base: bytes, ro_off: int):
        # e.g. b"\x48\x8d\x3d" for rdi, b"\x48\x8d\x35" for rsi, b"\x48\x8d\x15" for rdx,
        # b"\x48\x8d\x0d" for rcx, b"\x4c\x8d\x05" for r8, b"\x4c\x8d\x0d" for r9
        self.emit(reg_modrm_base)
        pos = len(self.code)
        self.emit(b"\x00\x00\x00\x00")
        self.ro_patches.append((pos, ro_off))

    def call_got(self, sym: bytes):
        idx = self.got(sym)
        self.emit(b"\xff\x15")
        pos = len(self.code)
        self.emit(b"\x00\x00\x00\x00")
        self.got_patches.append((pos, idx))

    def mov_rax_got(self, sym: bytes):
        idx = self.got(sym)
        self.emit(b"\x48\x8b\x05")
        pos = len(self.code)
        self.emit(b"\x00\x00\x00\x00")
        self.got_patches.append((pos, idx))

    def jcc(self, op2: bytes, lbl: str):
        self.emit(op2)
        pos = len(self.code)
        self.emit(b"\x00\x00\x00\x00")
        self.jumps.append((pos, lbl))

    def jmp(self, lbl: str):
        self.emit(b"\xe9")
        pos = len(self.code)
        self.emit(b"\x00\x00\x00\x00")
        self.jumps.append((pos, lbl))

    def build_macho(self) -> bytes:
        ro_base = len(self.code)
        ro_base_aligned = (ro_base + 15) & ~15
        text_section = bytes(self.code) + b"\x90" * (ro_base_aligned - len(self.code)) + bytes(self.ro_blobs)
        # __TEXT holds header + cmds in page 0 (0..0x1000) and code+rodata in page 1.. (0x1000..)
        text_filesz = 0x1000 + ((len(text_section) + 0xFFF) & ~0xFFF)
        data_fileoff = text_filesz
        data_vmaddr = 0x1_0000_0000 + data_fileoff
        data_filesz = 0x1000
        link_fileoff = data_fileoff + data_filesz

        # Patch rip-relative references inside self.code
        code_mut = bytearray(text_section)
        for pos, ro_off in self.ro_patches:
            target = ro_base_aligned + ro_off
            rel = target - (pos + 4)
            code_mut[pos:pos + 4] = struct.pack("<i", rel)
        for pos, idx in self.got_patches:
            target_va = data_vmaddr + idx * 8
            insn_next_va = self.text_va + pos + 4
            rel = target_va - insn_next_va
            code_mut[pos:pos + 4] = struct.pack("<i", rel)
        for pos, lbl in self.jumps:
            rel = self.labels[lbl] - (pos + 4)
            code_mut[pos:pos + 4] = struct.pack("<i", rel)

        # Build dyld bind opcodes for __DATA (original segment index 2: 0=__PAGEZERO, 1=__TEXT, 2=__DATA)
        binds = bytearray()
        if self.got_syms:
            binds += bytes([0x11])  # BIND_OPCODE_SET_DYLIB_ORDINAL_IMM(1)
            binds += bytes([0x51])  # BIND_OPCODE_SET_TYPE_IMM(POINTER=1)
            binds += bytes([0x72, 0x00])  # SET_SEGMENT_AND_OFFSET_ULEB seg=2 offset=0
            for sym in self.got_syms:
                binds += bytes([0x40]) + sym + b"\x00"  # SET_SYMBOL_TRAILING_FLAGS_IMM(0)
                binds += bytes([0x90])  # DO_BIND (advances offset +8)
            binds += bytes([0x00])  # DONE
        while len(binds) % 8 != 0:
            binds.append(0)

        seg_sz = 72
        dylib_name = b"/usr/lib/libSystem.B.dylib\x00"
        dylib_pad = (24 + len(dylib_name) + 7) & ~7
        dylib_cmd = struct.pack("<6I", 0x0C, dylib_pad, 24, 0, 0x10000, 0x10000) + dylib_name
        dylib_cmd += b"\x00" * (dylib_pad - len(dylib_cmd))
        main_cmd = struct.pack("<2I2Q", 0x8000_0028, 24, 0x1000, 0)
        bind_off = link_fileoff if binds else 0
        bind_sz = len(binds)
        dyld_cmd = struct.pack("<12I", 0x8000_0022, 48, 0, 0, bind_off, bind_sz, 0, 0, 0, 0, 0, 0)

        def seg(name: bytes, vmaddr, vmsize, fileoff, filesize, prot):
            nm = name[:16].ljust(16, b"\x00")
            return struct.pack("<2I16s4Q4I", 0x19, seg_sz, nm, vmaddr, vmsize, fileoff, filesize, 7 if prot else 0, prot, 0, 0)

        cmds = (
            seg(b"__PAGEZERO", 0, 0x1_0000_0000, 0, 0, 0)
            + seg(b"__TEXT", 0x1_0000_0000, text_filesz, 0, text_filesz, 5)
            + seg(b"__DATA", data_vmaddr, data_filesz, data_fileoff, data_filesz, 3)
            + dylib_cmd
            + main_cmd
            + dyld_cmd
        )
        hdr = struct.pack("<8I", 0xFEED_FACF, 0x0100_0007, 3, 2, 6, len(cmds), 0x0020_0000, 0)
        assert len(hdr) + len(cmds) <= 0x1000

        out = bytearray(link_fileoff + len(binds))
        out[0:len(hdr)] = hdr
        out[len(hdr):len(hdr) + len(cmds)] = cmds
        out[0x1000:0x1000 + len(code_mut)] = code_mut
        out[data_fileoff:data_fileoff + 8 * len(self.got_syms)] = b"\x00" * (8 * len(self.got_syms))
        if binds:
            out[link_fileoff:link_fileoff + len(binds)] = binds
        return bytes(out)


def LEA_RDI(): return b"\x48\x8d\x3d"
def LEA_RSI(): return b"\x48\x8d\x35"
def LEA_RDX(): return b"\x48\x8d\x15"
def LEA_RCX(): return b"\x48\x8d\x0d"
def LEA_R8(): return b"\x4c\x8d\x05"
def LEA_R9(): return b"\x4c\x8d\x0d"


def make_hello1() -> bytes:
    a = Asm()
    s_hello = a.ro(b"hello from daraja-mac\0")
    s_env_k = a.ro(b"AFRI_MAC1\0")
    s_sfmt = a.ro(b"args=%d:%s:%s env=%s\0")
    s_pfmt = a.ro(b"%s\n\0")
    s_err = a.ro(b"mac_stderr: ok\n\0")

    # Prologue: push rbx, r12, r13, r14, r15 (5 pushes => stack 16-byte aligned for calls!), sub rsp, 128
    a.emit(b"\x53\x41\x54\x41\x55\x41\x56\x41\x57\x48\x81\xec\x80\x00\x00\x00")
    a.emit(b"\x49\x89\xfc")  # mov r12, rdi (argc)
    a.emit(b"\x49\x89\xf5")  # mov r13, rsi (argv)

    a.lea_ro(LEA_RDI(), s_hello)
    a.call_got(b"_puts")

    a.lea_ro(LEA_RDI(), s_env_k)
    a.call_got(b"_getenv")
    a.emit(b"\x49\x89\xc6")  # mov r14, rax (env)

    # snprintf(rsp, 64, fmt, argc, argv[1], argv[2], env) -> rsp is 16B aligned; 7th arg at [rsp] via push?
    # Keep 16-byte aligned: push 0; push r14 (2 pushes = 16 B) -> [rsp+8] wait before call: sub 16, store r14 at [rsp]
    a.emit(b"\x48\x83\xec\x10")
    a.emit(b"\x4c\x89\x34\x24")  # mov [rsp], r14 (7th arg after call pushes ret addr -> [rsp+8])
    a.emit(b"\x48\x8d\x7c\x24\x10")  # lea rdi, [rsp + 16] (buf)
    a.emit(b"\xbe\x40\x00\x00\x00")  # mov esi, 64
    a.lea_ro(LEA_RDX(), s_sfmt)      # rdx = fmt
    a.emit(b"\x4c\x89\xe1")          # mov rcx, r12 (argc)
    a.emit(b"\x4d\x8b\x45\x08")      # mov r8, [r13 + 8] (argv[1])
    a.emit(b"\x4d\x8b\x4d\x10")      # mov r9, [r13 + 16] (argv[2])
    a.emit(b"\x31\xc0")              # xor eax, eax
    a.call_got(b"_snprintf")
    a.emit(b"\x48\x83\xc4\x10")      # add rsp, 16

    a.lea_ro(LEA_RDI(), s_pfmt)
    a.emit(b"\x48\x89\xe6")          # mov rsi, rsp
    a.emit(b"\x31\xc0")
    a.call_got(b"_printf")

    a.lea_ro(LEA_RDI(), s_err)
    a.emit(b"\xbe\x01\x00\x00\x00")  # esi = 1
    a.emit(b"\xba\x0f\x00\x00\x00")  # edx = 15
    a.mov_rax_got(b"___stderrp")
    a.emit(b"\x48\x8b\x08")          # mov rcx, [rax] (stderr FILE*)
    a.call_got(b"_fwrite")

    a.emit(b"\xb8\x07\x00\x00\x00")  # return 7
    a.emit(b"\x48\x81\xc4\x80\x00\x00\x00\x41\x5f\x41\x5e\x41\x5d\x41\x5c\x5b\xc3")
    return a.build_macho()


def make_file1() -> bytes:
    a = Asm()
    s_greet_path = a.ro(b"data/greeting.txt\0")
    s_rb = a.ro(b"rb\0")
    s_tmp_path = a.ro(b"tmp/mac1.dat\0")
    s_msg = a.ro(b"AfriSovera-Mac\0")
    s_esc_path = a.ro(b"../secret.txt\0")
    s_fmt_greet = a.ro(b"greet=%ld:%zu:%s\0")
    s_fmt_ok = a.ro(b"file1_ok: cwd_ok=%d stat=%lld esc=%d:%d ro=%d:%d\n\0")

    # Local stack frame (384 bytes):
    # [rbp-128]: cwd[128], [rbp-192]: g[64], [rbp-208]: tail[16], [rbp-368]: stat[144], [rbp-376]: saved r12..
    a.emit(b"\x55\x48\x89\xe5\x41\x54\x41\x55\x41\x56\x41\x57\x48\x81\xec\x90\x01\x00\x00")

    # getcwd(rbp-128, 128) -> check non-null and first byte == '/'
    a.emit(b"\x48\x8d\xbd\x80\xff\xff\xff\xbe\x80\x00\x00\x00")
    a.call_got(b"_getcwd")
    a.emit(b"\x31\xc9\x48\x85\xc0\x74\x08\x80\x38\x2f\x0f\x94\xc1\x0f\xb6\xc9")
    a.emit(b"\x89\x8d\x78\xfe\xff\xff")

    # fopen("data/greeting.txt", "rb") -> r12=FILE*
    a.lea_ro(LEA_RDI(), s_greet_path)
    a.lea_ro(LEA_RSI(), s_rb)
    a.call_got(b"_fopen")
    a.emit(b"\x49\x89\xc4")
    # fseek(r12, 0, 2) -> ftell -> r13=sz -> fseek(r12, 0, 0)
    a.emit(b"\x4c\x89\xe7\x31\xf6\xba\x02\x00\x00\x00")
    a.call_got(b"_fseek")
    a.emit(b"\x4c\x89\xe7")
    a.call_got(b"_ftell")
    a.emit(b"\x49\x89\xc5")
    a.emit(b"\x4c\x89\xe7\x31\xf6\x31\xd2")
    a.call_got(b"_fseek")
    # memset(rbp-192, 0, 64) / zero quick
    a.emit(b"\x48\x8d\xbd\x40\xff\xff\xff\x31\xf6\xba\x40\x00\x00\x00")
    a.call_got(b"_memset")
    # fread(rbp-192, 1, 63, r12) -> r14=nr
    a.emit(b"\x48\x8d\xbd\x40\xff\xff\xff\xbe\x01\x00\x00\x00\xba\x3f\x00\x00\x00\x4c\x89\xe1")
    a.call_got(b"_fread")
    a.emit(b"\x49\x89\xc6")
    # fclose(r12)
    a.emit(b"\x4c\x89\xe7")
    a.call_got(b"_fclose")
    # printf("greet=%ld:%zu:%s", r13, r14, rbp-192)
    a.lea_ro(LEA_RDI(), s_fmt_greet)
    a.emit(b"\x4c\x89\xee\x4c\x89\xf2\x48\x8d\x8d\x40\xff\xff\xff\x31\xc0")
    a.call_got(b"_printf")

    # open("tmp/mac1.dat", 0x602, 0o644) -> r12d=fd
    a.lea_ro(LEA_RDI(), s_tmp_path)
    a.emit(b"\xbe\x02\x06\x00\x00\xba\xa4\x01\x00\x00\x31\xc0")
    a.call_got(b"_open")
    a.emit(b"\x41\x89\xc4")
    # write(r12d, msg, 14)
    a.emit(b"\x44\x89\xe7")
    a.lea_ro(LEA_RSI(), s_msg)
    a.emit(b"\xba\x0e\x00\x00\x00")
    a.call_got(b"_write")
    # fstat$INODE64(r12d, rbp-368)
    a.emit(b"\x44\x89\xe7\x48\x8d\xb5\x90\xfe\xff\xff")
    a.call_got(b"_fstat$INODE64")
    # lseek(r12d, 4, 0), read(r12d, rbp-208, 10), close(r12d), unlink("tmp/mac1.dat")
    a.emit(b"\x44\x89\xe7\xbe\x04\x00\x00\x00\x31\xd2")
    a.call_got(b"_lseek")
    a.emit(b"\x44\x89\xe7\x48\x8d\xb5\x30\xff\xff\xff\xba\x0a\x00\x00\x00")
    a.call_got(b"_read")
    a.emit(b"\x44\x89\xe7")
    a.call_got(b"_close")
    a.lea_ro(LEA_RDI(), s_tmp_path)
    a.call_got(b"_unlink")

    # open("../secret.txt", 0) -> r13d=bad; errno!=0 -> r14d
    a.lea_ro(LEA_RDI(), s_esc_path)
    a.emit(b"\x31\xf6\x31\xc0")
    a.call_got(b"_open")
    a.emit(b"\x41\x89\xc5")
    a.call_got(b"___error")
    a.emit(b"\x8b\x00\x85\xc0\x41\x0f\x95\xc6\x45\x0f\xb6\xf6")

    # open("data/greeting.txt", 1=O_WRONLY) -> r15d=bad_ro; errno!=0 -> ebx
    a.lea_ro(LEA_RDI(), s_greet_path)
    a.emit(b"\xbe\x01\x00\x00\x00\x31\xc0")
    a.call_got(b"_open")
    a.emit(b"\x41\x89\xc7")
    a.call_got(b"___error")
    a.emit(b"\x8b\x00\x85\xc0\x0f\x95\xc3\x0f\xb6\xdb")

    # printf("file1_ok: cwd_ok=%d stat=%lld esc=%d:%d ro=%d:%d\n", cwd_ok, st_size, bad, e_esc, bad_ro, e_ro)
    # 7th arg (e_ro = ebx) on stack before call
    a.emit(b"\x48\x83\xec\x10\x48\x89\x1c\x24")
    a.lea_ro(LEA_RDI(), s_fmt_ok)
    a.emit(b"\x8b\xb5\x78\xfe\xff\xff")          # esi = cwd_ok
    a.emit(b"\x48\x8b\x95\xf0\xfe\xff\xff")      # rdx = [rbp-368+96] = st_size
    a.emit(b"\x44\x89\xe9")                      # mov ecx, r13d (bad)
    a.emit(b"\x45\x89\xf0")                      # mov r8d, r14d (e_esc)
    a.emit(b"\x45\x89\xf9")                      # mov r9d, r15d (bad_ro)
    a.emit(b"\x31\xc0")
    a.call_got(b"_printf")
    a.emit(b"\x48\x83\xc4\x10")

    a.emit(b"\x31\xc0\x48\x81\xc4\x90\x01\x00\x00\x41\x5f\x41\x5e\x41\x5d\x41\x5c\x5d\xc3")
    return a.build_macho()


def make_heap_time1() -> bytes:
    a = Asm()
    s_fmt = a.ro(b"heap_time1: denom_ok=%d mono_ok=%d real_ok=%d rand_ok=%d\n\0")
    # Frame: [rbp-16]: tb(8), [rbp-32]: ts0(16), [rbp-48]: ts1(16), [rbp-80]: rnd[32]
    a.emit(b"\x55\x48\x89\xe5\x41\x54\x41\x55\x41\x56\x48\x83\xec\x68")

    # calloc(1, 256) -> realloc(p, 2048) -> free
    a.emit(b"\xbf\x01\x00\x00\x00\xbe\x00\x01\x00\x00")
    a.call_got(b"_calloc")
    a.emit(b"\x48\x89\xc7\xbe\x00\x08\x00\x00")
    a.call_got(b"_realloc")
    a.emit(b"\x48\x89\xc7")
    a.call_got(b"_free")

    # mach_timebase_info(rbp-16)
    a.emit(b"\x48\x8d\x7d\xf0")
    a.call_got(b"_mach_timebase_info")
    # mach_absolute_time x2
    a.call_got(b"_mach_absolute_time")
    a.emit(b"\x49\x89\xc4")  # r12 = t0
    a.call_got(b"_mach_absolute_time")
    # r13d = (t1 >= t0)
    a.emit(b"\x49\x39\xc4\x0f\x96\xc0\x44\x0f\xb6\xe8")

    # clock_gettime(6, rbp-32) & clock_gettime(0, rbp-48)
    a.emit(b"\xbf\x06\x00\x00\x00\x48\x8d\x75\xe0")
    a.call_got(b"_clock_gettime")
    a.emit(b"\x31\xff\x48\x8d\x75\xd0")
    a.call_got(b"_clock_gettime")

    # arc4random_buf(rbp-80, 32)
    a.emit(b"\x48\x8d\x7d\xb0\xbe\x20\x00\x00\x00")
    a.call_got(b"_arc4random_buf")
    # Check non-zero across rnd[0..8]
    a.emit(b"\x48\x83\x7d\xb0\x00\x0f\x95\xc0\x44\x0f\xb6\xf0")  # r14d = rand_ok

    # r12d = denom != 0, edx = t1>=t0 (r13d), rcx = (ts1.tv_sec >= 1700000000), r8d = rand_ok (r14d)
    a.emit(b"\x83\x7d\xf4\x00\x0f\x95\xc0\x0f\xb6\xf0")          # esi = denom_ok
    a.emit(b"\x44\x89\xea")                                      # edx = mono_ok
    a.emit(b"\x48\xb8\x00\x16\x54\x65\x00\x00\x00\x00")          # rax = 1700000000 (0x65541600? let's exact: 0x6553f100)
    a.code = a.code[:-8] + struct.pack("<Q", 1700000000)
    a.emit(b"\x48\x39\x45\xd0\x0f\x9d\xc1\x0f\xb6\xc9")          # ecx = real_ok
    a.emit(b"\x45\x89\xf0")                                      # r8d = rand_ok
    a.lea_ro(LEA_RDI(), s_fmt)
    a.emit(b"\x31\xc0")
    a.call_got(b"_printf")

    a.emit(b"\x31\xc0\x48\x83\xc4\x68\x41\x5e\x41\x5d\x41\x5c\x5d\xc3")
    return a.build_macho()


def make_wx_rawsys1() -> bytes:
    a = Asm()
    s_raw = a.ro(b"rawsys\0")
    s_fmt = a.ro(b"wx1: rwx_denied=%d mmap_rwx_denied=%d\n\0")

    a.emit(b"\x53\x41\x54\x41\x55\x41\x56\x48\x83\xec\x18")
    # Save argc (edi -> r14d), argv (rsi -> [rsp+0]) across W^X checks first.
    a.emit(b"\x41\x89\xfe\x48\x89\x34\x24")

    # mmap(0, 4096, 3, 0x1002, -1, 0) -> rbx
    a.emit(b"\x31\xff\xbe\x00\x10\x00\x00\xba\x03\x00\x00\x00\xb9\x02\x10\x00\x00\x49\xc7\xc0\xff\xff\xff\xff\x45\x31\xc9")
    a.call_got(b"_mmap")
    a.emit(b"\x48\x89\xc3")
    a.emit(b"\xc6\x03\xc3")  # *p = 0xC3
    # mprotect(p, 4096, 7) -> r12d = (rc == -1)
    a.emit(b"\x48\x89\xdf\xbe\x00\x10\x00\x00\xba\x07\x00\x00\x00")
    a.call_got(b"_mprotect")
    a.emit(b"\x83\xf8\xff\x0f\x94\xc0\x44\x0f\xb6\xe0")
    # mmap(0, 4096, 7, 0x1002, -1, 0) -> r13d = (q == -1)
    a.emit(b"\x31\xff\xbe\x00\x10\x00\x00\xba\x07\x00\x00\x00\xb9\x02\x10\x00\x00\x49\xc7\xc0\xff\xff\xff\xff\x45\x31\xc9")
    a.call_got(b"_mmap")
    a.emit(b"\x48\x83\xf8\xff\x0f\x94\xc0\x44\x0f\xb6\xe8")
    # munmap(p, 4096)
    a.emit(b"\x48\x89\xdf\xbe\x00\x10\x00\x00")
    a.call_got(b"_munmap")
    # printf(fmt, r12d, r13d)
    a.lea_ro(LEA_RDI(), s_fmt)
    a.emit(b"\x44\x89\xe6\x44\x89\xea\x31\xc0")
    a.call_got(b"_printf")

    # if argc > 1 && strcmp(argv[1], "rawsys") == 0 -> jump to do_rawsys
    a.emit(b"\x41\x83\xfe\x02\x7c")
    j_done = len(a.code)
    a.emit(b"\x00")
    a.emit(b"\x48\x8b\x04\x24\x48\x8b\x78\x08")  # rdi = argv[1]
    a.lea_ro(LEA_RSI(), s_raw)
    a.call_got(b"_strcmp")
    a.emit(b"\x85\xc0")
    a.jcc(b"\x0f\x84", "do_rawsys")

    done_at = len(a.code)
    a.code[j_done] = done_at - (j_done + 1)
    a.emit(b"\x31\xc0\x48\x83\xc4\x18\x41\x5e\x41\x5d\x41\x5c\x5b\xc3")

    a.label("do_rawsys")
    # Unmediated syscall instruction inside __TEXT (bridge must trap & exit 127)
    a.emit(b"\xb8\x01\x00\x00\x00\x0f\x05\xb8\x63\x00\x00\x00\x48\x83\xc4\x18\x41\x5e\x41\x5d\x41\x5c\x5b\xc3")
    return a.build_macho()


def main():
    if len(sys.argv) != 2:
        print("usage: mk-macho-test.py <out-dir>", file=sys.stderr)
        sys.exit(2)
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    builders = {
        "mac_hello1": make_hello1,
        "mac_file1": make_file1,
        "mac_heap_time1": make_heap_time1,
        "mac_wx_rawsys1": make_wx_rawsys1,
    }
    for name, fn in builders.items():
        with open(os.path.join(out, name), "wb") as fh:
            fh.write(fn())


if __name__ == "__main__":
    main()
