#![forbid(unsafe_code)]
#![allow(dead_code)]
//! Native x86-64 AOT code generator for `CompiledModule` (Wave 18 W18-C1).
//!
//! Translates validated, pre-decoded `nia_bc::Inst` streams into position-independent System V
//! x86-64 machine code with ZERO SIMD/XMM instructions and strict runtime checks:
//! - Hardware `W^X`: callers map emitted bytes writable + NX first (`RW`), then flip one-way to `RX`.
//! - Linear memory accesses check 64-bit `ea + width <= mem_end` (`TRAP_OOB`) and `<= mem_cap` (`TRAP_CAP_OOB`).
//! - Call frame depth checks `depth < MAX_CALL_DEPTH`, operand stack checks `r14 + max_frame*8 <= stack_end`.
//! - Backward loop edges (`BrTarget.is_loop`) invoke `ctx.poll_fn` on iteration 0 and every 256 iterations
//!   thereafter, guaranteeing responsive Ctrl+C, Close Anyway, and 500 ms Studio deadline enforcement.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

use super::bc::{CompiledModule, Inst};
use super::{MAX_CALL_DEPTH, MAX_GLOBALS, MEM_SIZE};

pub const MAX_AOT_CODE: usize = 65536;

pub const TRAP_OK: u32 = 0;
pub const TRAP_OOB: u32 = 1;
pub const TRAP_CAP_OOB: u32 = 2;
pub const TRAP_DIV_ZERO: u32 = 3;
pub const TRAP_POLL: u32 = 4;
pub const TRAP_UNREACHABLE: u32 = 5;
pub const TRAP_STACK: u32 = 6;
pub const TRAP_DEPTH: u32 = 7;
pub const TRAP_HOST: u32 = 8;
pub const TRAP_BRANCH: u32 = 9;

pub type PollFn = unsafe extern "sysv64" fn(ctx: *mut AotCtx) -> u32;
pub type HostFn = unsafe extern "sysv64" fn(ctx: *mut AotCtx, fidx: u32, nargs: u32, nresults: u32, depth: u32) -> u32;

/// Shared execution context passed as `rdi` (`r12` inside native AOT code).
#[repr(C)]
pub struct AotCtx {
    pub stack: *mut i64,
    pub stack_end: *mut i64,
    pub globals: *mut i64,
    pub mem: *mut u8,
    pub mem_end: u64,
    pub mem_cap: u64,
    pub poll_fn: PollFn,
    pub host_fn: HostFn,
    pub user: *mut c_void,
    pub ticks: u64,
    pub depth: u32,
    pub _pad: u32,
    pub host_args: [i64; 8],
    pub host_ret: i64,
    pub entry_rsp: u64,
}

const OFF_STACK: i32 = 0;
const OFF_STACK_END: i32 = 8;
const OFF_GLOBALS: i32 = 16;
const OFF_MEM: i32 = 24;
const OFF_MEM_END: i32 = 32;
const OFF_MEM_CAP: i32 = 40;
const OFF_POLL_FN: i32 = 48;
const OFF_HOST_FN: i32 = 56;
const OFF_TICKS: i32 = 72;
const OFF_DEPTH: i32 = 80;
const OFF_HOST_ARGS: i32 = 88;
const OFF_HOST_RET: i32 = 152;
const OFF_ENTRY_RSP: i32 = 160;

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSP: u8 = 4;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R12: u8 = 12;
const R13: u8 = 13;
const R14: u8 = 14;
const R15: u8 = 15;

#[derive(Clone, Copy)]
enum RelocTarget {
    Pc(usize),
    Fn(usize),
    Trap(u32),
    FnRet(usize),
}

struct Reloc {
    disp_off: usize,
    target: RelocTarget,
}

struct Asm {
    code: Vec<u8>,
    relocs: Vec<Reloc>,
}

impl Asm {
    fn new() -> Self {
        Self { code: Vec::with_capacity(2048), relocs: Vec::with_capacity(128) }
    }

    fn here(&self) -> usize {
        self.code.len()
    }

    fn emit(&mut self, b: u8) -> bool {
        if self.code.len() >= MAX_AOT_CODE {
            return false;
        }
        self.code.push(b);
        true
    }

    fn emit_slice(&mut self, s: &[u8]) -> bool {
        if self.code.len() + s.len() > MAX_AOT_CODE {
            return false;
        }
        self.code.extend_from_slice(s);
        true
    }

    fn emit_u32(&mut self, v: u32) -> bool {
        self.emit_slice(&v.to_le_bytes())
    }

    fn emit_u64(&mut self, v: u64) -> bool {
        self.emit_slice(&v.to_le_bytes())
    }

    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8) -> bool {
        let mut p = 0x40u8;
        if w { p |= 8; }
        if r >= 8 { p |= 4; }
        if x >= 8 { p |= 2; }
        if b >= 8 { p |= 1; }
        if p != 0x40 { self.emit(p) } else { true }
    }

    fn modrm_reg(&mut self, reg: u8, rm: u8) -> bool {
        self.emit(0xC0 | ((reg & 7) << 3) | (rm & 7))
    }

    fn modrm_disp(&mut self, reg: u8, base: u8, disp: i32) -> bool {
        let r3 = reg & 7;
        let b3 = base & 7;
        let (mod_bits, kind) = if disp == 0 && b3 != 5 {
            (0u8, 0u8)
        } else if (-128..=127).contains(&disp) {
            (1u8, 1u8)
        } else {
            (2u8, 2u8)
        };
        if !self.emit((mod_bits << 6) | (r3 << 3) | b3) {
            return false;
        }
        if b3 == 4 && !self.emit(0x24) {
            return false;
        }
        match kind {
            0 => true,
            1 => self.emit(disp as i8 as u8),
            _ => self.emit_u32(disp as u32),
        }
    }

    fn push(&mut self, r: u8) -> bool {
        if r >= 8 && !self.emit(0x41) { return false; }
        self.emit(0x50 + (r & 7))
    }

    fn pop(&mut self, r: u8) -> bool {
        if r >= 8 && !self.emit(0x41) { return false; }
        self.emit(0x58 + (r & 7))
    }

    fn ret(&mut self) -> bool { self.emit(0xC3) }

    fn mov_rr64(&mut self, dst: u8, src: u8) -> bool {
        self.rex(true, src, 0, dst) && self.emit(0x89) && self.modrm_reg(src, dst)
    }

    fn mov_rr32(&mut self, dst: u8, src: u8) -> bool {
        self.rex(false, src, 0, dst) && self.emit(0x89) && self.modrm_reg(src, dst)
    }

    fn mov_ri32(&mut self, dst: u8, imm: i32) -> bool {
        self.rex(false, 0, 0, dst) && self.emit(0xB8 + (dst & 7)) && self.emit_u32(imm as u32)
    }

    fn mov_ri64(&mut self, dst: u8, imm: u64) -> bool {
        self.rex(true, 0, 0, dst) && self.emit(0xB8 + (dst & 7)) && self.emit_u64(imm)
    }

    fn movsxd_rr(&mut self, dst: u8, src: u8) -> bool {
        self.rex(true, dst, 0, src) && self.emit(0x63) && self.modrm_reg(dst, src)
    }

    fn load64(&mut self, dst: u8, base: u8, disp: i32) -> bool {
        self.rex(true, dst, 0, base) && self.emit(0x8B) && self.modrm_disp(dst, base, disp)
    }

    fn load32(&mut self, dst: u8, base: u8, disp: i32) -> bool {
        self.rex(false, dst, 0, base) && self.emit(0x8B) && self.modrm_disp(dst, base, disp)
    }

    fn load32s64(&mut self, dst: u8, base: u8, disp: i32) -> bool {
        self.rex(true, dst, 0, base) && self.emit(0x63) && self.modrm_disp(dst, base, disp)
    }

    fn store64(&mut self, base: u8, disp: i32, src: u8) -> bool {
        self.rex(true, src, 0, base) && self.emit(0x89) && self.modrm_disp(src, base, disp)
    }

    fn store32(&mut self, base: u8, disp: i32, src: u8) -> bool {
        self.rex(false, src, 0, base) && self.emit(0x89) && self.modrm_disp(src, base, disp)
    }

    fn store_imm64(&mut self, base: u8, disp: i32, imm: i32) -> bool {
        self.rex(true, 0, 0, base) && self.emit(0xC7) && self.modrm_disp(0, base, disp) && self.emit_u32(imm as u32)
    }

    fn add_ri64(&mut self, dst: u8, imm: i32) -> bool {
        if !self.rex(true, 0, 0, dst) { return false; }
        if (-128..=127).contains(&imm) {
            self.emit(0x83) && self.modrm_reg(0, dst) && self.emit(imm as i8 as u8)
        } else {
            self.emit(0x81) && self.modrm_reg(0, dst) && self.emit_u32(imm as u32)
        }
    }

    fn sub_ri64(&mut self, dst: u8, imm: i32) -> bool {
        if !self.rex(true, 0, 0, dst) { return false; }
        if (-128..=127).contains(&imm) {
            self.emit(0x83) && self.modrm_reg(5, dst) && self.emit(imm as i8 as u8)
        } else {
            self.emit(0x81) && self.modrm_reg(5, dst) && self.emit_u32(imm as u32)
        }
    }

    fn add_rr64(&mut self, dst: u8, src: u8) -> bool {
        self.rex(true, src, 0, dst) && self.emit(0x01) && self.modrm_reg(src, dst)
    }

    fn lea_disp64(&mut self, dst: u8, base: u8, disp: i32) -> bool {
        self.rex(true, dst, 0, base) && self.emit(0x8D) && self.modrm_disp(dst, base, disp)
    }

    fn cmp_rm64(&mut self, reg: u8, base: u8, disp: i32) -> bool {
        self.rex(true, reg, 0, base) && self.emit(0x3B) && self.modrm_disp(reg, base, disp)
    }

    fn cmp_rr64(&mut self, a: u8, b: u8) -> bool {
        self.rex(true, b, 0, a) && self.emit(0x39) && self.modrm_reg(b, a)
    }

    fn cmp_rr32(&mut self, a: u8, b: u8) -> bool {
        self.rex(false, b, 0, a) && self.emit(0x39) && self.modrm_reg(b, a)
    }

    fn cmp_ri32(&mut self, a: u8, imm: i32) -> bool {
        self.rex(false, 0, 0, a) && self.emit(0x81) && self.modrm_reg(7, a) && self.emit_u32(imm as u32)
    }

    fn cmp_ri64(&mut self, a: u8, imm: i32) -> bool {
        self.rex(true, 0, 0, a) && self.emit(0x81) && self.modrm_reg(7, a) && self.emit_u32(imm as u32)
    }

    fn test_rr32(&mut self, a: u8, b: u8) -> bool {
        self.rex(false, b, 0, a) && self.emit(0x85) && self.modrm_reg(b, a)
    }

    fn test_rr64(&mut self, a: u8, b: u8) -> bool {
        self.rex(true, b, 0, a) && self.emit(0x85) && self.modrm_reg(b, a)
    }

    fn test_ri32(&mut self, a: u8, imm: u32) -> bool {
        self.rex(false, 0, 0, a) && self.emit(0xF7) && self.modrm_reg(0, a) && self.emit_u32(imm)
    }

    fn call_mem64(&mut self, base: u8, disp: i32) -> bool {
        self.rex(false, 0, 0, base) && self.emit(0xFF) && self.modrm_disp(2, base, disp)
    }

    fn jmp_reloc(&mut self, target: RelocTarget) -> bool {
        if !self.emit(0xE9) { return false; }
        let off = self.here();
        self.relocs.push(Reloc { disp_off: off, target });
        self.emit_u32(0)
    }

    fn jcc_reloc(&mut self, cc: u8, target: RelocTarget) -> bool {
        if !self.emit_slice(&[0x0F, 0x80 | (cc & 0x0F)]) { return false; }
        let off = self.here();
        self.relocs.push(Reloc { disp_off: off, target });
        self.emit_u32(0)
    }

    fn call_fn_reloc(&mut self, fn_idx: usize) -> bool {
        if !self.emit(0xE8) { return false; }
        let off = self.here();
        self.relocs.push(Reloc { disp_off: off, target: RelocTarget::Fn(fn_idx) });
        self.emit_u32(0)
    }

    /// Emit SIB memory access `[r15 + rax]` (index=RAX, base=R15).
    fn mem_r15_rax_rm(&mut self, reg: u8) -> bool {
        let r3 = reg & 7;
        self.emit(0x04 | (r3 << 3)) && self.emit(0x07)
    }

    fn push_rax(&mut self) -> bool {
        self.store64(R13, 0, RAX) && self.add_ri64(R13, 8)
    }

    fn pop_rax(&mut self) -> bool {
        self.sub_ri64(R13, 8) && self.load64(RAX, R13, 0)
    }

    fn pop_rcx(&mut self) -> bool {
        self.sub_ri64(R13, 8) && self.load64(RCX, R13, 0)
    }
}

/// Native machine code output from `nia_aot::compile`.
pub struct AotImage {
    pub code: Vec<u8>,
    pub entry_offset: usize,
}

/// Compile `CompiledModule` + `run_fidx` entry into position-independent x86-64 machine code.
/// Returns `None` cleanly if `run_fidx` uses unsupported ops or exceeds `MAX_AOT_CODE`, letting
/// callers fall back to `nia_bc::exec`.
pub fn compile(cm: &CompiledModule, run_fidx: usize) -> Option<AotImage> {
    let funcs = cm.funcs();
    let import_count = cm.import_count();
    let entry_li = run_fidx.checked_sub(import_count)?;
    let entry_meta = *funcs.get(entry_li)?;
    if entry_meta.nparams != 0 {
        return None;
    }

    let insts = cm.code();
    let consts = cm.consts();
    let targets = cm.targets();
    let import_sigs = cm.import_sigs();

    let mut asm = Asm::new();
    let mut pc_off = vec![usize::MAX; insts.len() + 1];
    let mut fn_off = vec![usize::MAX; funcs.len()];
    let mut fn_ret_off = vec![usize::MAX; funcs.len()];
    let mut fn_trap_off = vec![usize::MAX; funcs.len()];
    let mut trap_off = [usize::MAX; 12];

    // Offset 0: entry stub `extern "sysv64" fn(*mut AotCtx) -> u32`.
    // Entry stack alignment: caller pushed 8-byte return addr -> 6 pushes + `sub rsp, 8` = 16-byte aligned.
    for reg in [RBX, RBP, R12, R13, R14, R15] {
        if !asm.push(reg) { return None; }
    }
    if !asm.sub_ri64(RSP, 8) { return None; }
    if !asm.mov_rr64(R12, RDI) { return None; }
    if !asm.store64(R12, OFF_ENTRY_RSP, RSP) { return None; }
    if !asm.load64(R13, R12, OFF_STACK) { return None; }
    if !asm.load64(R15, R12, OFF_MEM) { return None; }
    if !asm.load64(RBX, R12, OFF_MEM_CAP) { return None; }
    if !asm.mov_rr64(RDI, R13) { return None; }
    if !asm.call_fn_reloc(entry_li) { return None; }
    let entry_done = asm.here();
    if !asm.add_ri64(RSP, 8) { return None; }
    for reg in [R15, R14, R13, R12, RBP, RBX] {
        if !asm.pop(reg) { return None; }
    }
    if !asm.ret() { return None; }

    // Shared trap landing pads restoring entry RSP and returning `eax = trap_code`.
    for tcode in 1u32..=9u32 {
        trap_off[tcode as usize] = asm.here();
        if !asm.mov_ri32(RAX, tcode as i32) { return None; }
        if !asm.load64(RSP, R12, OFF_ENTRY_RSP) { return None; }
        if !asm.emit(0xE9) { return None; }
        let d = entry_done as isize - (asm.here() as isize + 4);
        if !asm.emit_u32(d as i32 as u32) { return None; }
    }

    // Emit each defined WASM function.
    for (li, meta) in funcs.iter().enumerate() {
        fn_off[li] = asm.here();
        // `call` pushed 8 B return addr; pushing RBP, R14, and sub 8 keeps `rsp % 16 == 0`.
        if !(asm.push(RBP) && asm.push(R14) && asm.sub_ri64(RSP, 8)) { return None; }
        if !asm.mov_rr64(R14, RDI) { return None; }

        // Check call depth < MAX_CALL_DEPTH.
        if !(asm.load32(RAX, R12, OFF_DEPTH)
            && asm.cmp_ri32(RAX, MAX_CALL_DEPTH as i32)
            && asm.jcc_reloc(0x3 /* JAE */, RelocTarget::Trap(TRAP_DEPTH)))
        {
            return None;
        }
        // inc dword [r12 + OFF_DEPTH]
        if !(asm.rex(false, 0, 0, R12) && asm.emit(0xFF) && asm.modrm_disp(0, R12, OFF_DEPTH)) {
            return None;
        }

        // Check stack frame cap: r14 + max_frame*8 <= stack_end.
        let frame_bytes = i32::from(meta.max_frame) * 8;
        if !(asm.lea_disp64(RAX, R14, frame_bytes)
            && asm.cmp_rm64(RAX, R12, OFF_STACK_END)
            && asm.jcc_reloc(0x7 /* JA */, RelocTarget::Trap(TRAP_STACK)))
        {
            return None;
        }

        // Zero non-param locals & set r13 = locals_base + nlocals*8.
        let np = usize::from(meta.nparams);
        let nl = usize::from(meta.nlocals);
        for loc in np..nl {
            if !asm.store_imm64(R14, (loc * 8) as i32, 0) {
                return None;
            }
        }
        if !asm.lea_disp64(R13, R14, (nl * 8) as i32) { return None; }

        // Emit body instructions.
        let cs = meta.code_start as usize;
        let ce = (meta.code_end as usize).min(insts.len());
        for pc in cs..ce {
            pc_off[pc] = asm.here();
            match insts[pc] {
                Inst::Unreachable => {
                    if !asm.jmp_reloc(RelocTarget::Trap(TRAP_UNREACHABLE)) { return None; }
                }
                Inst::Return => {
                    if !asm.jmp_reloc(RelocTarget::FnRet(li)) { return None; }
                }
                Inst::Drop => {
                    if !asm.sub_ri64(R13, 8) { return None; }
                }
                Inst::Select => {
                    // Pop cond, b, a -> push (cond != 0 ? a : b)
                    if !(asm.load32(RCX, R13, -8)
                        && asm.load64(RDX, R13, -16)
                        && asm.load64(RAX, R13, -24)
                        && asm.sub_ri64(R13, 16)
                        && asm.test_rr32(RCX, RCX)
                        && asm.rex(true, RAX, 0, RDX)
                        && asm.emit_slice(&[0x0F, 0x44]) // CMOVZ rax, rdx
                        && asm.modrm_reg(RAX, RDX)
                        && asm.store64(R13, -8, RAX))
                    {
                        return None;
                    }
                }
                Inst::MemSize => {
                    if !(asm.mov_ri32(RAX, (MEM_SIZE / 65536) as i32)
                        && asm.movsxd_rr(RAX, RAX)
                        && asm.push_rax())
                    {
                        return None;
                    }
                }
                Inst::MemGrow => {
                    if !(asm.mov_ri32(RAX, -1)
                        && asm.movsxd_rr(RAX, RAX)
                        && asm.store64(R13, -8, RAX))
                    {
                        return None;
                    }
                }
                Inst::I32Const(v) => {
                    if !(asm.mov_ri32(RAX, v) && asm.movsxd_rr(RAX, RAX) && asm.push_rax()) {
                        return None;
                    }
                }
                Inst::F32Const(bits) => {
                    if !(asm.mov_ri32(RAX, bits as i32) && asm.movsxd_rr(RAX, RAX) && asm.push_rax()) {
                        return None;
                    }
                }
                Inst::I64Const(cid) => {
                    let v = *consts.get(cid as usize)?;
                    if !(asm.mov_ri64(RAX, v as u64) && asm.push_rax()) {
                        return None;
                    }
                }
                Inst::LocalGet(i) => {
                    let off = i32::from(i) * 8;
                    if !(asm.load64(RAX, R14, off) && asm.push_rax()) { return None; }
                }
                Inst::LocalSet(i) => {
                    let off = i32::from(i) * 8;
                    if !(asm.pop_rax() && asm.store64(R14, off, RAX)) { return None; }
                }
                Inst::LocalTee(i) => {
                    let off = i32::from(i) * 8;
                    if !(asm.load64(RAX, R13, -8) && asm.store64(R14, off, RAX)) { return None; }
                }
                Inst::GlobalGet(i) => {
                    let gi = usize::from(i);
                    if gi >= MAX_GLOBALS { return None; }
                    if !(asm.load64(RCX, R12, OFF_GLOBALS)
                        && asm.load64(RAX, RCX, (gi * 8) as i32)
                        && asm.push_rax())
                    {
                        return None;
                    }
                }
                Inst::GlobalSet(i) => {
                    let gi = usize::from(i);
                    if gi >= MAX_GLOBALS { return None; }
                    if !(asm.pop_rax()
                        && asm.load64(RCX, R12, OFF_GLOBALS)
                        && asm.store64(RCX, (gi * 8) as i32, RAX))
                    {
                        return None;
                    }
                }
                Inst::Load(op, off) => {
                    let w: i32 = match op {
                        0x29 => 8,
                        0x2C | 0x2D | 0x30 | 0x31 => 1,
                        0x2E | 0x2F | 0x32 | 0x33 => 2,
                        _ => 4,
                    };
                    if !emit_ea_and_check(&mut asm, off, w) {
                        return None;
                    }
                    let ok = match op {
                        0x28 => asm.rex(true, RAX, 0, R15) && asm.emit(0x63) && asm.mem_r15_rax_rm(RAX),
                        0x2C => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xBE]) && asm.mem_r15_rax_rm(RAX) && asm.movsxd_rr(RAX, RAX),
                        0x2D => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xB6]) && asm.mem_r15_rax_rm(RAX) && asm.movsxd_rr(RAX, RAX),
                        0x2E => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xBF]) && asm.mem_r15_rax_rm(RAX) && asm.movsxd_rr(RAX, RAX),
                        0x2F => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xB7]) && asm.mem_r15_rax_rm(RAX) && asm.movsxd_rr(RAX, RAX),
                        0x29 => asm.rex(true, RAX, 0, R15) && asm.emit(0x8B) && asm.mem_r15_rax_rm(RAX),
                        0x30 => asm.rex(true, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xBE]) && asm.mem_r15_rax_rm(RAX),
                        0x31 => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xB6]) && asm.mem_r15_rax_rm(RAX),
                        0x32 => asm.rex(true, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xBF]) && asm.mem_r15_rax_rm(RAX),
                        0x33 => asm.rex(false, RAX, 0, R15) && asm.emit_slice(&[0x0F, 0xB7]) && asm.mem_r15_rax_rm(RAX),
                        0x34 => asm.rex(true, RAX, 0, R15) && asm.emit(0x63) && asm.mem_r15_rax_rm(RAX),
                        _ => asm.rex(false, RAX, 0, R15) && asm.emit(0x8B) && asm.mem_r15_rax_rm(RAX),
                    };
                    if !(ok && asm.store64(R13, -8, RAX)) { return None; }
                }
                Inst::Store(op, off) => {
                    let w: i32 = match op {
                        0x37 => 8,
                        0x3A | 0x3C => 1,
                        0x3B | 0x3D => 2,
                        _ => 4,
                    };
                    // Stack holds [addr, val]; save val in RDX, compute ea in RAX, drop 16 B.
                    if !(asm.sub_ri64(R13, 16) && asm.load64(RCX, R13, 8)) { return None; }
                    // Load raw 32-bit addr from [r13]
                    if !(asm.load32(RAX, R13, 0)) { return None; }
                    if !emit_check_rax_ea(&mut asm, off, w) { return None; }
                    let ok = match op {
                        0x37 => asm.rex(true, RCX, 0, R15) && asm.emit(0x89) && asm.mem_r15_rax_rm(RCX),
                        0x3A | 0x3C => asm.rex(false, RCX, 0, R15) && asm.emit(0x88) && asm.mem_r15_rax_rm(RCX),
                        0x3B | 0x3D => asm.emit(0x66) && asm.rex(false, RCX, 0, R15) && asm.emit(0x89) && asm.mem_r15_rax_rm(RCX),
                        _ => asm.rex(false, RCX, 0, R15) && asm.emit(0x89) && asm.mem_r15_rax_rm(RCX),
                    };
                    if !ok { return None; }
                }
                Inst::Un(op) => {
                    if !emit_un(&mut asm, op) { return None; }
                }
                Inst::Bin(op) => {
                    if !emit_bin(&mut asm, op) { return None; }
                }
                Inst::IfFalse(dst) => {
                    if !(asm.pop_rax() && asm.test_rr32(RAX, RAX) && asm.jcc_reloc(0x4 /* JZ */, RelocTarget::Pc(dst as usize))) {
                        return None;
                    }
                }
                Inst::Jump(dst) => {
                    if !asm.jmp_reloc(RelocTarget::Pc(dst as usize)) { return None; }
                }
                Inst::Br(tidx) => {
                    let t = *targets.get(tidx as usize)?;
                    if !emit_branch(&mut asm, t, li, meta.nlocals) { return None; }
                }
                Inst::BrIf(tidx) => {
                    let t = *targets.get(tidx as usize)?;
                    if !(asm.pop_rax() && asm.test_rr32(RAX, RAX)) { return None; }
                    // jz skip_taken
                    if !asm.emit_slice(&[0x0F, 0x84]) { return None; }
                    let skip_patch = asm.here();
                    if !asm.emit_u32(0) { return None; }
                    if !emit_branch(&mut asm, t, li, meta.nlocals) { return None; }
                    let after = asm.here();
                    let rel = (after as isize - (skip_patch as isize + 4)) as i32;
                    asm.code[skip_patch..skip_patch + 4].copy_from_slice(&rel.to_le_bytes());
                }
                Inst::Call(raw_fidx) => {
                    let fidx = raw_fidx as usize;
                    if fidx < import_count {
                        let &(np_h, nr_h) = import_sigs.get(fidx)?;
                        let n = usize::from(np_h).min(8);
                        if n > 0 {
                            if !asm.sub_ri64(R13, (n * 8) as i32) { return None; }
                            for k in 0..n {
                                if !(asm.load64(RAX, R13, (k * 8) as i32)
                                    && asm.store64(R12, OFF_HOST_ARGS + (k * 8) as i32, RAX))
                                {
                                    return None;
                                }
                            }
                        }
                        if !(asm.mov_rr64(RDI, R12)
                            && asm.mov_ri32(RSI, fidx as i32)
                            && asm.mov_ri32(RDX, n as i32)
                            && asm.mov_ri32(RCX, i32::from(nr_h))
                            && asm.load32(R8, R12, OFF_DEPTH)
                            && asm.call_mem64(R12, OFF_HOST_FN)
                            && asm.test_rr32(RAX, RAX)
                            && asm.jcc_reloc(0x5 /* JNZ */, RelocTarget::Trap(TRAP_HOST)))
                        {
                            return None;
                        }
                        if nr_h > 0 {
                            if !(asm.load64(RAX, R12, OFF_HOST_RET) && asm.push_rax()) { return None; }
                        }
                    } else {
                        let callee_li = fidx - import_count;
                        let callee = *funcs.get(callee_li)?;
                        let cnp = i32::from(callee.nparams);
                        if !(asm.lea_disp64(RDI, R13, -cnp * 8) && asm.call_fn_reloc(callee_li)) {
                            return None;
                        }
                    }
                }
                Inst::BrTable(_) => return None,
            }
        }
        pc_off[ce] = asm.here();

        // Normal return label `FnRet(li)`
        fn_ret_off[li] = asm.here();
        if meta.nresults > 0 {
            if !(asm.load64(RAX, R13, -8) && asm.store64(R14, 0, RAX)) { return None; }
        }
        if !asm.lea_disp64(R13, R14, i32::from(meta.nresults) * 8) { return None; }
        if !asm.mov_ri32(RAX, TRAP_OK as i32) { return None; }
        let epilogue_start = asm.here();
        if !(asm.rex(false, 0, 0, R12) && asm.emit(0xFF) && asm.modrm_disp(1, R12, OFF_DEPTH)) {
            return None;
        }
        if !(asm.add_ri64(RSP, 8) && asm.pop(R14) && asm.pop(RBP) && asm.ret()) { return None; }

        fn_trap_off[li] = epilogue_start;
    }

    // Resolve all relocations.
    for r in &asm.relocs {
        let dst = match r.target {
            RelocTarget::Pc(pc) => *pc_off.get(pc)?,
            RelocTarget::Fn(fi) => *fn_off.get(fi)?,
            RelocTarget::Trap(code) => *trap_off.get(code as usize)?,
            RelocTarget::FnRet(id) => {
                if id < funcs.len() {
                    fn_ret_off[id]
                } else {
                    fn_trap_off[id - funcs.len()]
                }
            }
        };
        if dst == usize::MAX {
            return None;
        }
        let disp = (dst as isize) - (r.disp_off as isize + 4);
        let disp32 = i32::try_from(disp).ok()?;
        asm.code[r.disp_off..r.disp_off + 4].copy_from_slice(&disp32.to_le_bytes());
    }

    Some(AotImage { code: asm.code, entry_offset: 0 })
}

fn emit_ea_and_check(asm: &mut Asm, off: u32, w: i32) -> bool {
    asm.load32(RAX, R13, -8) && emit_check_rax_ea(asm, off, w)
}

fn emit_check_rax_ea(asm: &mut Asm, off: u32, w: i32) -> bool {
    // RAX holds zero-extended u32 raw address.
    if off != 0 {
        if !(asm.mov_ri32(RDX, off as i32) && asm.add_rr64(RAX, RDX)) {
            return false;
        }
    }
    asm.lea_disp64(RDX, RAX, w)
        && asm.cmp_rm64(RDX, R12, OFF_MEM_END)
        && asm.jcc_reloc(0x7 /* JA */, RelocTarget::Trap(TRAP_OOB))
        && asm.cmp_rm64(RDX, R12, OFF_MEM_CAP)
        && asm.jcc_reloc(0x7 /* JA */, RelocTarget::Trap(TRAP_CAP_OOB))
}

fn emit_branch(asm: &mut Asm, t: super::bc::BrTarget, fn_li: usize, fn_nlocals: u16) -> bool {
    if t.is_return {
        return asm.jmp_reloc(RelocTarget::FnRet(fn_li));
    }
    if t.is_loop {
        // Call poll_fn on tick 0 and every 256 iterations thereafter.
        if !(asm.load64(RAX, R12, OFF_TICKS)
            && asm.rex(true, 0, 0, R12) && asm.emit(0xFF) && asm.modrm_disp(0, R12, OFF_TICKS)
            && asm.test_ri32(RAX, 0xFF))
        {
            return false;
        }
        // jnz skip_poll
        if !asm.emit_slice(&[0x0F, 0x85]) { return false; }
        let skip = asm.here();
        if !asm.emit_u32(0) { return false; }
        if !(asm.mov_rr64(RDI, R12)
            && asm.call_mem64(R12, OFF_POLL_FN)
            && asm.test_rr32(RAX, RAX)
            && asm.jcc_reloc(0x5 /* JNZ */, RelocTarget::Trap(TRAP_POLL)))
        {
            return false;
        }
        let after = asm.here();
        let rel = (after as isize - (skip as isize + 4)) as i32;
        asm.code[skip..skip + 4].copy_from_slice(&rel.to_le_bytes());
    }
    let drop_bytes = (i32::from(fn_nlocals) + i32::from(t.drop_to)) * 8;
    if t.arity == 1 {
        if !(asm.load64(RAX, R13, -8)
            && asm.lea_disp64(R13, R14, drop_bytes + 8)
            && asm.store64(R13, -8, RAX))
        {
            return false;
        }
    } else if !asm.lea_disp64(R13, R14, drop_bytes) {
        return false;
    }
    asm.jmp_reloc(RelocTarget::Pc(t.pc as usize))
}

fn emit_un(asm: &mut Asm, op: u8) -> bool {
    match op {
        0x45 => {
            // i32.eqz: load 32-bit, test, setz al, movzx eax, al, store64
            asm.load32(RAX, R13, -8)
                && asm.test_rr32(RAX, RAX)
                && asm.emit_slice(&[0x0F, 0x94, 0xC0]) // setz al
                && asm.emit_slice(&[0x0F, 0xB6, 0xC0]) // movzx eax, al
                && asm.store64(R13, -8, RAX)
        }
        0x50 => {
            asm.load64(RAX, R13, -8)
                && asm.test_rr64(RAX, RAX)
                && asm.emit_slice(&[0x0F, 0x94, 0xC0])
                && asm.emit_slice(&[0x0F, 0xB6, 0xC0])
                && asm.store64(R13, -8, RAX)
        }
        0x67 => {
            // i32.clz via bsr (baseline x86_64)
            asm.load32(RAX, R13, -8)
                && asm.mov_ri32(RCX, 32)
                && asm.emit_slice(&[0x0F, 0xBD, 0xD0]) // bsr edx, eax
                && asm.emit_slice(&[0x74, 0x05]) // jz +5
                && asm.emit_slice(&[0x83, 0xF2, 31]) // xor edx, 31
                && asm.mov_rr32(RCX, RDX)
                && asm.movsxd_rr(RCX, RCX)
                && asm.store64(R13, -8, RCX)
        }
        0x68 => {
            // i32.ctz via bsf
            asm.load32(RAX, R13, -8)
                && asm.mov_ri32(RCX, 32)
                && asm.emit_slice(&[0x0F, 0xBC, 0xD0]) // bsf edx, eax
                && asm.emit_slice(&[0x0F, 0x45, 0xCA]) // cmovnz ecx, edx
                && asm.movsxd_rr(RCX, RCX)
                && asm.store64(R13, -8, RCX)
        }
        0x69 => {
            // i32.popcnt SWAR (zero POPCNT extension dependency):
            // eax -= (eax >> 1) & 0x55555555;
            // eax = (eax & 0x33333333) + ((eax >> 2) & 0x33333333);
            // eax = (eax + (eax >> 4)) & 0x0F0F0F0F;
            // eax = (eax * 0x01010101) >> 24;
            asm.load32(RAX, R13, -8)
                && asm.mov_rr32(RCX, RAX)
                && asm.emit_slice(&[0xC1, 0xE9, 0x01]) // shr ecx, 1
                && asm.emit(0x81) && asm.modrm_reg(4, RCX) && asm.emit_u32(0x5555_5555)
                && asm.emit(0x29) && asm.modrm_reg(RCX, RAX) // sub eax, ecx
                && asm.mov_rr32(RCX, RAX)
                && asm.emit(0x81) && asm.modrm_reg(4, RAX) && asm.emit_u32(0x3333_3333)
                && asm.emit_slice(&[0xC1, 0xE9, 0x02])
                && asm.emit(0x81) && asm.modrm_reg(4, RCX) && asm.emit_u32(0x3333_3333)
                && asm.emit(0x01) && asm.modrm_reg(RCX, RAX)
                && asm.mov_rr32(RCX, RAX)
                && asm.emit_slice(&[0xC1, 0xE9, 0x04])
                && asm.emit(0x01) && asm.modrm_reg(RCX, RAX)
                && asm.emit(0x81) && asm.modrm_reg(4, RAX) && asm.emit_u32(0x0F0F_0F0F)
                && asm.emit_slice(&[0x69, 0xC0]) && asm.emit_u32(0x0101_0101) // imul eax, eax, imm32
                && asm.emit_slice(&[0xC1, 0xE8, 24]) // shr eax, 24
                && asm.store64(R13, -8, RAX)
        }
        0x79 => {
            // i64.clz via bsr
            asm.load64(RAX, R13, -8)
                && asm.mov_ri32(RCX, 64)
                && asm.emit_slice(&[0x48, 0x0F, 0xBD, 0xD0]) // bsr rdx, rax
                && asm.emit_slice(&[0x74, 0x07]) // jz +7
                && asm.emit_slice(&[0x48, 0x83, 0xF2, 63]) // xor rdx, 63
                && asm.mov_rr64(RCX, RDX)
                && asm.store64(R13, -8, RCX)
        }
        0x7A => {
            // i64.ctz via bsf
            asm.load64(RAX, R13, -8)
                && asm.mov_ri32(RCX, 64)
                && asm.emit_slice(&[0x48, 0x0F, 0xBC, 0xD0]) // bsf rdx, rax
                && asm.emit_slice(&[0x48, 0x0F, 0x45, 0xCA]) // cmovnz rcx, rdx
                && asm.store64(R13, -8, RCX)
        }
        0x7B => {
            // i64.popcnt SWAR
            asm.load64(RAX, R13, -8)
                && asm.mov_rr64(RCX, RAX)
                && asm.emit_slice(&[0x48, 0xD1, 0xE9]) // shr rcx, 1
                && asm.mov_ri64(RDX, 0x5555_5555_5555_5555)
                && asm.emit_slice(&[0x48, 0x21, 0xD1]) // and rcx, rdx
                && asm.emit_slice(&[0x48, 0x29, 0xC8]) // sub rax, rcx
                && asm.mov_ri64(RDX, 0x3333_3333_3333_3333)
                && asm.mov_rr64(RCX, RAX)
                && asm.emit_slice(&[0x48, 0x21, 0xD0]) // and rax, rdx
                && asm.emit_slice(&[0x48, 0xC1, 0xE9, 0x02]) // shr rcx, 2
                && asm.emit_slice(&[0x48, 0x21, 0xD1]) // and rcx, rdx
                && asm.add_rr64(RAX, RCX)
                && asm.mov_rr64(RCX, RAX)
                && asm.emit_slice(&[0x48, 0xC1, 0xE9, 0x04]) // shr rcx, 4
                && asm.add_rr64(RAX, RCX)
                && asm.mov_ri64(RDX, 0x0F0F_0F0F_0F0F_0F0F)
                && asm.emit_slice(&[0x48, 0x21, 0xD0]) // and rax, rdx
                && asm.mov_ri64(RDX, 0x0101_0101_0101_0101)
                && asm.emit_slice(&[0x48, 0x0F, 0xAF, 0xC2]) // imul rax, rdx
                && asm.emit_slice(&[0x48, 0xC1, 0xE8, 56]) // shr rax, 56
                && asm.store64(R13, -8, RAX)
        }
        0xA7 | 0xAC => {
            asm.load32s64(RAX, R13, -8) && asm.store64(R13, -8, RAX)
        }
        0xAD => {
            asm.load32(RAX, R13, -8) && asm.store64(R13, -8, RAX)
        }
        _ => false,
    }
}

fn emit_bin(asm: &mut Asm, op: u8) -> bool {
    if !(asm.pop_rcx() && asm.load64(RAX, R13, -8)) {
        return false;
    }
    match op {
        // i32 comparisons -> setcc al; movzx eax, al; store64
        0x46..=0x4F => {
            let cc = match op {
                0x46 => 0x4, // e
                0x47 => 0x5, // ne
                0x48 => 0xC, // l
                0x49 => 0x2, // b
                0x4A => 0xF, // g
                0x4B => 0x7, // a
                0x4C => 0xE, // le
                0x4D => 0x6, // be
                0x4E => 0xD, // ge
                _ => 0x3,    // ae
            };
            asm.cmp_rr32(RAX, RCX)
                && asm.emit_slice(&[0x0F, 0x90 | cc, 0xC0])
                && asm.emit_slice(&[0x0F, 0xB6, 0xC0])
                && asm.store64(R13, -8, RAX)
        }
        // i64 comparisons
        0x51..=0x5A => {
            let cc = match op {
                0x51 => 0x4,
                0x52 => 0x5,
                0x53 => 0xC,
                0x54 => 0x2,
                0x55 => 0xF,
                0x56 => 0x7,
                0x57 => 0xE,
                0x58 => 0x6,
                0x59 => 0xD,
                _ => 0x3,
            };
            asm.cmp_rr64(RAX, RCX)
                && asm.emit_slice(&[0x0F, 0x90 | cc, 0xC0])
                && asm.emit_slice(&[0x0F, 0xB6, 0xC0])
                && asm.store64(R13, -8, RAX)
        }
        // i32 arithmetic / bitwise / shifts
        0x6A => asm.emit_slice(&[0x01, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // add
        0x6B => asm.emit_slice(&[0x29, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // sub
        0x6C => asm.emit_slice(&[0x0F, 0xAF, 0xC1]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // mul
        0x6D | 0x6F => {
            // signed i32 div / rem with div-by-zero & INT_MIN / -1 guard
            let is_rem = op == 0x6F;
            if !(asm.test_rr32(RCX, RCX)
                && asm.jcc_reloc(0x4 /* JZ */, RelocTarget::Trap(TRAP_DIV_ZERO))
                && asm.cmp_ri32(RCX, -1)
                && asm.emit_slice(&[0x75, if is_rem { 4 } else { 4 }]))
            {
                return false;
            }
            let ok = if is_rem {
                asm.emit_slice(&[0x31, 0xD2, 0xEB, 0x03]) // xor edx,edx; jmp +3
                    && asm.emit_slice(&[0x99, 0xF7, 0xF9]) // cdq; idiv ecx
                    && asm.mov_rr32(RAX, RDX)
            } else {
                asm.emit_slice(&[0xF7, 0xD8, 0xEB, 0x03]) // neg eax; jmp +3
                    && asm.emit_slice(&[0x99, 0xF7, 0xF9]) // cdq; idiv ecx
            };
            ok && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX)
        }
        0x6E | 0x70 => {
            let is_rem = op == 0x70;
            let ok = asm.test_rr32(RCX, RCX)
                && asm.jcc_reloc(0x4 /* JZ */, RelocTarget::Trap(TRAP_DIV_ZERO))
                && asm.emit_slice(&[0x31, 0xD2, 0xF7, 0xF1]) // xor edx,edx; div ecx
                && (if is_rem { asm.mov_rr32(RAX, RDX) } else { true });
            ok && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX)
        }
        0x71 => asm.emit_slice(&[0x21, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // and
        0x72 => asm.emit_slice(&[0x09, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // or
        0x73 => asm.emit_slice(&[0x31, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // xor
        0x74 => asm.emit_slice(&[0xD3, 0xE0]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // shl eax, cl
        0x75 => asm.emit_slice(&[0xD3, 0xF8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // sar eax, cl
        0x76 => asm.emit_slice(&[0xD3, 0xE8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // shr eax, cl
        0x77 => asm.emit_slice(&[0xD3, 0xC0]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // rol eax, cl
        0x78 => asm.emit_slice(&[0xD3, 0xC8]) && asm.movsxd_rr(RAX, RAX) && asm.store64(R13, -8, RAX), // ror eax, cl
        // i64 arithmetic / bitwise / shifts
        0x7C => asm.add_rr64(RAX, RCX) && asm.store64(R13, -8, RAX),
        0x7D => asm.emit_slice(&[0x48, 0x29, 0xC8]) && asm.store64(R13, -8, RAX),
        0x7E => asm.emit_slice(&[0x48, 0x0F, 0xAF, 0xC1]) && asm.store64(R13, -8, RAX),
        0x7F | 0x81 => {
            let is_rem = op == 0x81;
            if !(asm.test_rr64(RCX, RCX)
                && asm.jcc_reloc(0x4 /* JZ */, RelocTarget::Trap(TRAP_DIV_ZERO))
                && asm.cmp_ri64(RCX, -1)
                && asm.emit_slice(&[0x75, 0x05]))
            {
                return false;
            }
            let ok = if is_rem {
                asm.emit_slice(&[0x48, 0x31, 0xD2, 0xEB, 0x05]) // xor rdx,rdx (3B) + jmp +5 (2B) = 5B!
                    && asm.emit_slice(&[0x48, 0x99, 0x48, 0xF7, 0xF9]) // cqo; idiv rcx (5B)
                    && asm.mov_rr64(RAX, RDX)
            } else {
                asm.emit_slice(&[0x48, 0xF7, 0xD8, 0xEB, 0x05]) // neg rax (3B) + jmp +5 (2B) = 5B!
                    && asm.emit_slice(&[0x48, 0x99, 0x48, 0xF7, 0xF9]) // cqo; idiv rcx
            };
            ok && asm.store64(R13, -8, RAX)
        }
        0x80 | 0x82 => {
            let is_rem = op == 0x82;
            let ok = asm.test_rr64(RCX, RCX)
                && asm.jcc_reloc(0x4 /* JZ */, RelocTarget::Trap(TRAP_DIV_ZERO))
                && asm.emit_slice(&[0x48, 0x31, 0xD2, 0x48, 0xF7, 0xF1]) // xor rdx,rdx; div rcx
                && (if is_rem { asm.mov_rr64(RAX, RDX) } else { true });
            ok && asm.store64(R13, -8, RAX)
        }
        0x83 => asm.emit_slice(&[0x48, 0x21, 0xC8]) && asm.store64(R13, -8, RAX),
        0x84 => asm.emit_slice(&[0x48, 0x09, 0xC8]) && asm.store64(R13, -8, RAX),
        0x85 => asm.emit_slice(&[0x48, 0x31, 0xC8]) && asm.store64(R13, -8, RAX),
        0x86 => asm.emit_slice(&[0x48, 0xD3, 0xE0]) && asm.store64(R13, -8, RAX),
        0x87 => asm.emit_slice(&[0x48, 0xD3, 0xF8]) && asm.store64(R13, -8, RAX),
        0x88 => asm.emit_slice(&[0x48, 0xD3, 0xE8]) && asm.store64(R13, -8, RAX),
        0x89 => asm.emit_slice(&[0x48, 0xD3, 0xC0]) && asm.store64(R13, -8, RAX),
        0x8A => asm.emit_slice(&[0x48, 0xD3, 0xC8]) && asm.store64(R13, -8, RAX),
        _ => false,
    }
}
