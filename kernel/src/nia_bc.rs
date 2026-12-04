#![forbid(unsafe_code)]
#![allow(dead_code)]
//! Pre-decoded fast bytecode engine for validated WebAssembly 1.0 modules (Wave 18 W18-C).
//!
//! Converts `check::validate`-verified WASM function bodies into a flat `Inst` stream with
//! pre-decoded LEB128 immediates and pre-resolved control-flow targets, then executes all calls
//! iteratively on a single shared 2,048-cell operand/local stack (zero recursive kernel frames and
//! zero static `.bss` buffers). Every table and stack access uses bounds-checked `.get()` /
//! `.get_mut()`, converting any internal inconsistency into a clean trap rather than a panic.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use super::{CAP_OOB, LOCALS_CAP, MAX_CALL_DEPTH, MAX_FUNCS, MAX_GLOBALS, MAX_IMPORTS, MAX_TYPES, MEM_SIZE, OOB};

/// Total shared operand + local cells across all active WASM frames (`2,048 * 8 = 16 KiB` heap).
pub const STACK_CELLS_CAP: usize = 2048;

/// Pre-decoded 8-byte instruction word.
#[derive(Clone, Copy)]
pub enum Inst {
    Unreachable,
    Return,
    Drop,
    Select,
    MemSize,
    MemGrow,
    I32Const(i32),
    I64Const(u32),
    F32Const(u32),
    LocalGet(u16),
    LocalSet(u16),
    LocalTee(u16),
    GlobalGet(u16),
    GlobalSet(u16),
    Load(u8, u32),
    Store(u8, u32),
    Un(u8),
    Bin(u8),
    IfFalse(u32),
    Jump(u32),
    Br(u32),
    BrIf(u32),
    BrTable(u32),
    Call(u32),
}

/// Resolved target of a `br`, `br_if`, or `br_table` arm.
#[derive(Clone, Copy)]
pub struct BrTarget {
    pub pc: u32,
    pub arity: u16,
    pub drop_to: u16,
    pub is_loop: bool,
    pub is_return: bool,
}

#[derive(Clone, Copy)]
struct BrTableSpan {
    offset: u32,
    count: u32,
    default_target: u32,
}

/// Per-defined-function metadata needed at call entry.
#[derive(Clone, Copy)]
pub struct FnMeta {
    pub code_start: u32,
    pub code_end: u32,
    pub nparams: u16,
    pub nresults: u16,
    pub nlocals: u16,
    pub max_frame: u16,
}

/// Compiled, heap-backed bytecode artifact for one module run.
pub struct CompiledModule {
    code: Vec<Inst>,
    consts: Vec<i64>,
    targets: Vec<BrTarget>,
    br_tables: Vec<u32>,
    table_spans: Vec<BrTableSpan>,
    funcs: Vec<FnMeta>,
    import_count: usize,
    import_sigs: Vec<(u16, u16)>,
    types: Vec<(u16, u16)>,
}

/// Kernel/host callbacks invoked strictly at host boundaries, backward loop edges, and call depth hooks.
pub trait HostEnv {
    fn mem(&self) -> (&[u8], usize);
    fn mem_mut(&mut self) -> (&mut [u8], usize);
    fn globals_mut(&mut self) -> &mut [i64; MAX_GLOBALS];
    fn loop_poll(&self) -> Result<(), &'static str>;
    fn note_depth(&self, depth: usize);
    fn return_depth(&self, depth: usize) {
        let _ = depth;
    }
    fn call_host(&mut self, fidx: usize, args: &[i64], res: &mut Option<i64>, depth: usize) -> Result<(), &'static str>;
}

#[derive(Clone, Copy)]
enum CtrlKind {
    Fn,
    Block,
    Loop,
    If,
}

struct CompileCtrl {
    kind: CtrlKind,
    arity: u16,
    end_arity: u16,
    start_pc: usize,
    if_idx: usize,
    else_idx: Option<usize>,
    entry_height: usize,
    unreachable: bool,
    patch_jumps: Vec<usize>,
}

fn rd_uleb(b: &[u8], p: &mut usize) -> Result<usize, &'static str> {
    let mut r = 0usize;
    let mut shift = 0u32;
    for i in 0..5usize {
        let byte = *b.get(*p).ok_or("truncated leb")?;
        *p += 1;
        if i == 4 && byte & 0xF0 != 0 {
            return Err("leb too large");
        }
        r |= usize::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(r);
        }
        shift += 7;
    }
    Err("leb too long")
}

fn rd_sleb(b: &[u8], p: &mut usize, bits: u32) -> Result<i64, &'static str> {
    let max = ((bits + 6) / 7) as usize;
    let mut r = 0i64;
    let mut shift = 0u32;
    for i in 0..max {
        let byte = *b.get(*p).ok_or("truncated sleb")?;
        *p += 1;
        if i == max - 1 {
            if byte & 0x80 != 0 {
                return Err("sleb too long");
            }
            let sv = i64::from(((byte << 1) as i8) >> 1);
            return Ok(r | (sv << shift));
        }
        r |= i64::from(byte & 0x7F) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if byte & 0x40 != 0 {
                r |= -1i64 << shift;
            }
            return Ok(r);
        }
    }
    Err("sleb too long")
}

impl CompiledModule {
    /// Compile all defined functions of a `check::validate`-approved module into pre-decoded `Inst`s.
    pub fn compile(
        bytes: &[u8],
        code_off: &[u32; MAX_FUNCS],
        code_len: &[u32; MAX_FUNCS],
        nfuncs: usize,
        import_count: usize,
        types: &[(u16, u16); MAX_TYPES],
        ntypes: usize,
        func_type: &[u8; MAX_FUNCS],
        import_type: &[usize; MAX_IMPORTS],
    ) -> Result<Self, &'static str> {
        let mut out = Self {
            code: Vec::with_capacity(nfuncs.saturating_mul(24)),
            consts: Vec::new(),
            targets: Vec::new(),
            br_tables: Vec::new(),
            table_spans: Vec::new(),
            funcs: Vec::with_capacity(nfuncs),
            import_count,
            import_sigs: Vec::new(),
            types: types[..ntypes.min(MAX_TYPES)].to_vec(),
        };

        let mut import_sigs = Vec::with_capacity(import_count.min(MAX_IMPORTS));
        for &ti in &import_type[..import_count.min(MAX_IMPORTS)] {
            import_sigs.push(out.sig_of(ti)?);
        }

        let mut fn_sigs = Vec::with_capacity(nfuncs);
        for &fti in &func_type[..nfuncs.min(MAX_FUNCS)] {
            fn_sigs.push(out.sig_of(usize::from(fti))?);
        }

        for li in 0..nfuncs.min(MAX_FUNCS) {
            let co = code_off[li] as usize;
            let cl = code_len[li] as usize;
            let end = co.checked_add(cl).ok_or("truncated code body")?;
            let body = bytes.get(co..end).ok_or("truncated code body")?;
            let (nparams, nresults) = fn_sigs[li];
            let meta = out.compile_body(body, nparams, nresults, &import_sigs, &fn_sigs)?;
            out.funcs.push(meta);
        }
        out.import_sigs = import_sigs;
        Ok(out)
    }

    fn sig_of(&self, ti: usize) -> Result<(u16, u16), &'static str> {
        self.types.get(ti).copied().ok_or("bad type index")
    }

    fn push_const64(&mut self, v: i64) -> Result<u32, &'static str> {
        let idx = u32::try_from(self.consts.len()).map_err(|_| "const pool overflow")?;
        self.consts.push(v);
        Ok(idx)
    }

    fn alloc_branch_target(&mut self, ctrl: &mut [CompileCtrl], depth_l: usize, nresults: u16) -> Result<u32, &'static str> {
        let len = ctrl.len();
        if depth_l >= len {
            return Err("branch out of the function");
        }
        let target_idx = len - 1 - depth_l;
        let t = match ctrl[target_idx].kind {
            CtrlKind::Fn => BrTarget {
                pc: 0,
                arity: nresults,
                drop_to: 0,
                is_loop: false,
                is_return: true,
            },
            CtrlKind::Loop => BrTarget {
                pc: u32::try_from(ctrl[target_idx].start_pc).map_err(|_| "bytecode too large")?,
                arity: 0,
                drop_to: u16::try_from(ctrl[target_idx].entry_height).map_err(|_| "stack frame too deep")?,
                is_loop: true,
                is_return: false,
            },
            CtrlKind::Block | CtrlKind::If => {
                let tidx = self.targets.len();
                ctrl[target_idx].patch_jumps.push(tidx);
                BrTarget {
                    pc: u32::MAX,
                    arity: ctrl[target_idx].arity,
                    drop_to: u16::try_from(ctrl[target_idx].entry_height).map_err(|_| "stack frame too deep")?,
                    is_loop: false,
                    is_return: false,
                }
            }
        };
        let tidx = u32::try_from(self.targets.len()).map_err(|_| "branch table overflow")?;
        self.targets.push(t);
        Ok(tidx)
    }

    fn compile_body(
        &mut self,
        body: &[u8],
        nparams: u16,
        nresults: u16,
        import_sigs: &[(u16, u16)],
        fn_sigs: &[(u16, u16)],
    ) -> Result<FnMeta, &'static str> {
        let mut p = 0usize;
        let ngroups = rd_uleb(body, &mut p)?;
        let mut nlocals = usize::from(nparams);
        for _ in 0..ngroups {
            let n = rd_uleb(body, &mut p)?;
            let _ty = *body.get(p).ok_or("truncated code body")?;
            p += 1;
            nlocals = nlocals.checked_add(n).ok_or("too many locals")?;
            if nlocals > LOCALS_CAP {
                return Err("too many locals");
            }
        }
        let code = body.get(p..).ok_or("truncated code body")?;
        let code_start = self.code.len();
        let mut ctrl = Vec::new();
        ctrl.push(CompileCtrl {
            kind: CtrlKind::Fn,
            arity: nresults,
            end_arity: nresults,
            start_pc: code_start,
            if_idx: 0,
            else_idx: None,
            entry_height: 0,
            unreachable: false,
            patch_jumps: Vec::new(),
        });

        let mut sp_sim = 0usize;
        let mut max_height = 0usize;
        let mut pc = 0usize;

        while !ctrl.is_empty() {
            let op = *code.get(pc).ok_or("code ran off end (missing end opcode)")?;
            pc += 1;
            let cur_unreach = ctrl.last().map_or(false, |c| c.unreachable);

            match op {
                0x00 => {
                    self.code.push(Inst::Unreachable);
                    if let Some(top) = ctrl.last_mut() {
                        top.unreachable = true;
                    }
                }
                0x01 => {}
                0x02 | 0x03 | 0x04 => {
                    let bt = *code.get(pc).ok_or("code ran off end (block type)")?;
                    pc += 1;
                    let end_arity = if bt == 0x40 { 0u16 } else { 1u16 };
                    if op == 0x04 && !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    let if_idx = if op == 0x04 {
                        let i = self.code.len();
                        self.code.push(Inst::IfFalse(0));
                        i
                    } else {
                        0
                    };
                    let kind = match op {
                        0x02 => CtrlKind::Block,
                        0x03 => CtrlKind::Loop,
                        _ => CtrlKind::If,
                    };
                    let arity = if op == 0x03 { 0 } else { end_arity };
                    ctrl.push(CompileCtrl {
                        kind,
                        arity,
                        end_arity,
                        start_pc: self.code.len(),
                        if_idx,
                        else_idx: None,
                        entry_height: sp_sim,
                        unreachable: false,
                        patch_jumps: Vec::new(),
                    });
                }
                0x05 => {
                    let top = ctrl.last_mut().ok_or("else outside an if")?;
                    if !matches!(top.kind, CtrlKind::If) || top.else_idx.is_some() {
                        return Err("else outside an if");
                    }
                    let else_jump = self.code.len();
                    self.code.push(Inst::Jump(0));
                    let false_start = u32::try_from(self.code.len()).map_err(|_| "bytecode too large")?;
                    if let Some(Inst::IfFalse(dst)) = self.code.get_mut(top.if_idx) {
                        *dst = false_start;
                    }
                    top.else_idx = Some(else_jump);
                    top.unreachable = false;
                    sp_sim = top.entry_height;
                }
                0x0B => {
                    let frame = ctrl.pop().ok_or("unexpected end")?;
                    if ctrl.is_empty() {
                        self.code.push(Inst::Return);
                        break;
                    }
                    let after_end = u32::try_from(self.code.len()).map_err(|_| "bytecode too large")?;
                    if matches!(frame.kind, CtrlKind::If) {
                        if let Some(ei) = frame.else_idx {
                            if let Some(Inst::Jump(dst)) = self.code.get_mut(ei) {
                                *dst = after_end;
                            }
                        } else if let Some(Inst::IfFalse(dst)) = self.code.get_mut(frame.if_idx) {
                            *dst = after_end;
                        }
                    }
                    for tidx in frame.patch_jumps {
                        if let Some(t) = self.targets.get_mut(tidx) {
                            t.pc = after_end;
                        }
                    }
                    sp_sim = frame.entry_height + usize::from(frame.end_arity);
                    if !ctrl.last().map_or(false, |c| c.unreachable) {
                        max_height = max_height.max(sp_sim);
                    }
                }
                0x0C => {
                    let l = rd_uleb(code, &mut pc)?;
                    let tidx = self.alloc_branch_target(&mut ctrl, l, nresults)?;
                    self.code.push(Inst::Br(tidx));
                    if let Some(top) = ctrl.last_mut() {
                        top.unreachable = true;
                    }
                }
                0x0D => {
                    let l = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    let tidx = self.alloc_branch_target(&mut ctrl, l, nresults)?;
                    self.code.push(Inst::BrIf(tidx));
                }
                0x0E => {
                    let count = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    let off = u32::try_from(self.br_tables.len()).map_err(|_| "br_table overflow")?;
                    for _ in 0..count {
                        let l = rd_uleb(code, &mut pc)?;
                        let tidx = self.alloc_branch_target(&mut ctrl, l, nresults)?;
                        self.br_tables.push(tidx);
                    }
                    let deflt = rd_uleb(code, &mut pc)?;
                    let def_tidx = self.alloc_branch_target(&mut ctrl, deflt, nresults)?;
                    let span_idx = u32::try_from(self.table_spans.len()).map_err(|_| "br_table overflow")?;
                    self.table_spans.push(BrTableSpan {
                        offset: off,
                        count: u32::try_from(count).map_err(|_| "br_table overflow")?,
                        default_target: def_tidx,
                    });
                    self.code.push(Inst::BrTable(span_idx));
                    if let Some(top) = ctrl.last_mut() {
                        top.unreachable = true;
                    }
                }
                0x0F => {
                    self.code.push(Inst::Return);
                    if let Some(top) = ctrl.last_mut() {
                        top.unreachable = true;
                    }
                }
                0x10 => {
                    let fidx = rd_uleb(code, &mut pc)?;
                    let (np, nr) = if fidx < self.import_count {
                        *import_sigs.get(fidx).ok_or("unknown function")?
                    } else {
                        *fn_sigs.get(fidx - self.import_count).ok_or("unknown function")?
                    };
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(usize::from(np)).ok_or("value stack overflow or underflow")?;
                        sp_sim += usize::from(nr);
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::Call(u32::try_from(fidx).map_err(|_| "bad function index")?));
                }
                0x1A => {
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::Drop);
                }
                0x1B => {
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(2).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::Select);
                }
                0x20 => {
                    let i = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::LocalGet(u16::try_from(i).map_err(|_| "local index out of range")?));
                }
                0x21 => {
                    let i = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::LocalSet(u16::try_from(i).map_err(|_| "local index out of range")?));
                }
                0x22 => {
                    let i = rd_uleb(code, &mut pc)?;
                    self.code.push(Inst::LocalTee(u16::try_from(i).map_err(|_| "local index out of range")?));
                }
                0x23 => {
                    let i = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::GlobalGet(u16::try_from(i).map_err(|_| "global index out of range")?));
                }
                0x24 => {
                    let i = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::GlobalSet(u16::try_from(i).map_err(|_| "global index out of range")?));
                }
                0x28 | 0x29 | 0x2C..=0x35 => {
                    let _al = rd_uleb(code, &mut pc)?;
                    let off = rd_uleb(code, &mut pc)?;
                    self.code.push(Inst::Load(op, u32::try_from(off).map_err(|_| OOB)?));
                }
                0x36 | 0x37 | 0x3A..=0x3E => {
                    let _al = rd_uleb(code, &mut pc)?;
                    let off = rd_uleb(code, &mut pc)?;
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(2).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::Store(op, u32::try_from(off).map_err(|_| OOB)?));
                }
                0x3F => {
                    let _z = *code.get(pc).ok_or("unexpected end")?;
                    pc += 1;
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::MemSize);
                }
                0x40 => {
                    let _z = *code.get(pc).ok_or("unexpected end")?;
                    pc += 1;
                    self.code.push(Inst::MemGrow);
                }
                0x41 => {
                    let v = rd_sleb(code, &mut pc, 32)? as i32;
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::I32Const(v));
                }
                0x42 => {
                    let v = rd_sleb(code, &mut pc, 64)?;
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    let cid = self.push_const64(v)?;
                    self.code.push(Inst::I64Const(cid));
                }
                0x43 => {
                    let slice = code.get(pc..pc + 4).ok_or("truncated f32.const")?;
                    pc += 4;
                    let bits = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    self.code.push(Inst::F32Const(bits));
                }
                0x44 => {
                    let slice = code.get(pc..pc + 8).ok_or("truncated f64.const")?;
                    pc += 8;
                    let mut b = [0u8; 8];
                    b.copy_from_slice(slice);
                    if !cur_unreach {
                        sp_sim += 1;
                        max_height = max_height.max(sp_sim);
                    }
                    let cid = self.push_const64(i64::from_le_bytes(b))?;
                    self.code.push(Inst::I64Const(cid));
                }
                0x45 | 0x50 | 0x67..=0x69 | 0x79..=0x7B | 0xA7 | 0xA8 | 0xAA | 0xAC | 0xAD | 0xB2 | 0xB7 => {
                    self.code.push(Inst::Un(op));
                }
                0x46..=0x4F
                | 0x51..=0x5A
                | 0x5B
                | 0x5D
                | 0x5E
                | 0x61
                | 0x63
                | 0x64
                | 0x6A..=0x78
                | 0x7C..=0x8A
                | 0x92..=0x95
                | 0xA0..=0xA3 => {
                    if !cur_unreach {
                        sp_sim = sp_sim.checked_sub(1).ok_or("value stack overflow or underflow")?;
                    }
                    self.code.push(Inst::Bin(op));
                }
                _ => return Err("unsupported opcode"),
            }
        }

        let code_end = self.code.len();
        Ok(FnMeta {
            code_start: u32::try_from(code_start).map_err(|_| "bytecode too large")?,
            code_end: u32::try_from(code_end).map_err(|_| "bytecode too large")?,
            nparams,
            nresults,
            nlocals: u16::try_from(nlocals).map_err(|_| "too many locals")?,
            max_frame: u16::try_from(nlocals + max_height).map_err(|_| "stack frame too deep")?,
        })
    }

    /// Read-only accessors for AOT backends (Wave 18 W18-C1).
    pub fn code(&self) -> &[Inst] {
        &self.code
    }

    pub fn consts(&self) -> &[i64] {
        &self.consts
    }

    pub fn targets(&self) -> &[BrTarget] {
        &self.targets
    }

    pub fn funcs(&self) -> &[FnMeta] {
        &self.funcs
    }

    pub fn import_count(&self) -> usize {
        self.import_count
    }

    pub fn import_sigs(&self) -> &[(u16, u16)] {
        &self.import_sigs
    }

    pub fn types(&self) -> &[(u16, u16)] {
        &self.types
    }

    /// Corrupt a branch target inside host tests only, proving a trap cleanly fires with no panic.
    pub fn corrupt_target_for_test(&mut self, bad_pc: u32, bad_drop: u16) {
        if let Some(t) = self.targets.first_mut() {
            t.pc = bad_pc;
            t.drop_to = bad_drop;
        }
    }

    /// Execute exported entry `run_fidx` iteratively across up to `MAX_CALL_DEPTH` WASM call frames.
    pub fn exec<H: HostEnv>(&self, run_fidx: usize, host: &mut H) -> Result<(), &'static str> {
        if run_fidx < self.import_count {
            let (np, _) = self.types_for_import(run_fidx)?;
            if np != 0 {
                return Err("value stack overflow or underflow");
            }
            let mut res: Option<i64> = None;
            return host.call_host(run_fidx, &[], &mut res, 1);
        }

        let entry_li = run_fidx.checked_sub(self.import_count).ok_or("bad function index")?;
        let entry_meta = *self.funcs.get(entry_li).ok_or("bad function index")?;
        if usize::from(entry_meta.nparams) > LOCALS_CAP {
            return Err("too many params");
        }
        if entry_meta.nparams != 0 {
            return Err("value stack overflow or underflow");
        }
        if usize::from(entry_meta.max_frame) > STACK_CELLS_CAP {
            return Err("value stack overflow or underflow");
        }

        let mut stack_vec = vec![0i64; STACK_CELLS_CAP];
        let stack = stack_vec.as_mut_slice();
        let mut frames = [Frame { return_pc: 0, locals_base: 0, stack_base: 0, nresults: 0 }; MAX_CALL_DEPTH];
        let mut depth = 1usize;
        let stack_base0 = usize::from(entry_meta.nlocals);
        frames[0] = Frame {
            return_pc: usize::MAX,
            locals_base: 0,
            stack_base: stack_base0,
            nresults: usize::from(entry_meta.nresults),
        };
        let mut locals_base = 0usize;
        let mut stack_base = stack_base0;
        let mut sp = stack_base0;
        let mut pc = entry_meta.code_start as usize;
        host.note_depth(depth);

        let code = self.code.as_slice();
        let code_len = code.len();
        let targets = self.targets.as_slice();
        let consts = self.consts.as_slice();
        let table_spans = self.table_spans.as_slice();
        let br_tables = self.br_tables.as_slice();
        let funcs = self.funcs.as_slice();

        macro_rules! pop1 {
            () => {{
                if sp <= stack_base || sp > STACK_CELLS_CAP {
                    return Err("value stack overflow or underflow");
                }
                sp -= 1;
                stack[sp]
            }};
        }
        macro_rules! push1 {
            ($val:expr) => {{
                let v_push = $val;
                if sp >= STACK_CELLS_CAP {
                    return Err("value stack overflow or underflow");
                }
                stack[sp] = v_push;
                sp += 1;
            }};
        }

        loop {
            if pc >= code_len {
                return Err("code ran off end");
            }
            let inst = code[pc];
            pc += 1;

            match inst {
                Inst::Unreachable => return Err("unreachable"),
                Inst::I32Const(v) => push1!(i64::from(v)),
                Inst::I64Const(cid) => {
                    let ci = cid as usize;
                    if ci >= consts.len() {
                        return Err("bytecode const trap");
                    }
                    push1!(consts[ci]);
                }
                Inst::F32Const(bits) => push1!(i64::from(bits as i32)),
                Inst::Drop => {
                    let _ = pop1!();
                }
                Inst::Select => {
                    let cond = pop1!() as i32;
                    let b = pop1!();
                    let a = pop1!();
                    push1!(if cond != 0 { a } else { b });
                }
                Inst::LocalGet(i) => {
                    let idx = locals_base + usize::from(i);
                    if idx >= stack_base || idx >= STACK_CELLS_CAP {
                        return Err("local index out of range");
                    }
                    push1!(stack[idx]);
                }
                Inst::LocalSet(i) => {
                    let v = pop1!();
                    let idx = locals_base + usize::from(i);
                    if idx >= stack_base || idx >= STACK_CELLS_CAP {
                        return Err("local index out of range");
                    }
                    stack[idx] = v;
                }
                Inst::LocalTee(i) => {
                    if sp <= stack_base || sp > STACK_CELLS_CAP {
                        return Err("value stack overflow or underflow");
                    }
                    let v = stack[sp - 1];
                    let idx = locals_base + usize::from(i);
                    if idx >= stack_base || idx >= STACK_CELLS_CAP {
                        return Err("local index out of range");
                    }
                    stack[idx] = v;
                }
                Inst::GlobalGet(i) => {
                    let gi = usize::from(i);
                    if gi >= MAX_GLOBALS {
                        return Err("global index out of range");
                    }
                    let v = host.globals_mut()[gi];
                    push1!(v);
                }
                Inst::GlobalSet(i) => {
                    let v = pop1!();
                    let gi = usize::from(i);
                    if gi >= MAX_GLOBALS {
                        return Err("global index out of range");
                    }
                    host.globals_mut()[gi] = v;
                }
                Inst::Load(op, off) => {
                    let raw = pop1!() as i32;
                    let w = match op {
                        0x29 => 8usize,
                        0x2C | 0x2D | 0x30 | 0x31 => 1usize,
                        0x2E | 0x2F | 0x32 | 0x33 => 2usize,
                        _ => 4usize,
                    };
                    let ea = (raw as u32 as usize).checked_add(off as usize).ok_or(OOB)?;
                    let end = ea.checked_add(w).ok_or(OOB)?;
                    let (mem, cap) = host.mem();
                    if end > MEM_SIZE || end > mem.len() {
                        return Err(OOB);
                    }
                    if end > cap {
                        return Err(CAP_OOB);
                    }
                    let s = &mem[ea..end];
                    let v = match op {
                        0x28 => i64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]])),
                        0x2C => i64::from((s[0] as i8) as i32),
                        0x2D => i64::from(i32::from(s[0])),
                        0x2E => i64::from(i16::from_le_bytes([s[0], s[1]]) as i32),
                        0x2F => i64::from(u16::from_le_bytes([s[0], s[1]]) as i32),
                        0x29 => i64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
                        0x30 => i64::from(s[0] as i8),
                        0x31 => i64::from(s[0]),
                        0x32 => i64::from(i16::from_le_bytes([s[0], s[1]])),
                        0x33 => i64::from(u16::from_le_bytes([s[0], s[1]])),
                        0x34 => i64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]])),
                        _ => i64::from(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
                    };
                    push1!(v);
                }
                Inst::Store(op, off) => {
                    let v = pop1!();
                    let raw = pop1!() as i32;
                    let w = match op {
                        0x37 => 8usize,
                        0x3A | 0x3C => 1usize,
                        0x3B | 0x3D => 2usize,
                        _ => 4usize,
                    };
                    let ea = (raw as u32 as usize).checked_add(off as usize).ok_or(OOB)?;
                    let end = ea.checked_add(w).ok_or(OOB)?;
                    let (mem, cap) = host.mem_mut();
                    if end > MEM_SIZE || end > mem.len() {
                        return Err(OOB);
                    }
                    if end > cap {
                        return Err(CAP_OOB);
                    }
                    match op {
                        0x37 => mem[ea..end].copy_from_slice(&v.to_le_bytes()),
                        0x3A | 0x3C => mem[ea] = v as u8,
                        0x3B | 0x3D => mem[ea..end].copy_from_slice(&(v as u16).to_le_bytes()),
                        _ => mem[ea..end].copy_from_slice(&(v as i32).to_le_bytes()),
                    }
                }
                Inst::MemSize => push1!(i64::from((MEM_SIZE / 65536) as i32)),
                Inst::MemGrow => {
                    let _ = pop1!();
                    push1!(-1);
                }
                Inst::Un(op) => {
                    let v = pop1!();
                    let out = match op {
                        0x45 => i64::from((v as i32 == 0) as i32),
                        0x50 => i64::from((v == 0) as i32),
                        0x67 => i64::from((v as i32 as u32).leading_zeros() as i32),
                        0x68 => i64::from((v as i32 as u32).trailing_zeros() as i32),
                        0x69 => i64::from((v as i32 as u32).count_ones() as i32),
                        0x79 => (v as u64).leading_zeros() as i64,
                        0x7A => (v as u64).trailing_zeros() as i64,
                        0x7B => (v as u64).count_ones() as i64,
                        0xA7 => i64::from(v as i32),
                        0xA8 => i64::from((f32::from_bits(v as i32 as u32)) as i32),
                        0xAA => i64::from((f64::from_bits(v as u64)) as i32),
                        0xAC => i64::from(v as i32),
                        0xAD => i64::from(v as i32 as u32),
                        0xB2 => i64::from(((v as i32) as f32).to_bits() as i32),
                        _ => (((v as i32) as f64).to_bits()) as i64, // 0xB7
                    };
                    push1!(out);
                }
                Inst::Bin(op) => {
                    let b = pop1!();
                    let a = pop1!();
                    let out = exec_bin(op, a, b)?;
                    push1!(out);
                }
                Inst::IfFalse(dst) => {
                    let c = pop1!() as i32;
                    if c == 0 {
                        let d = dst as usize;
                        if d >= code_len {
                            return Err("bytecode branch trap");
                        }
                        pc = d;
                    }
                }
                Inst::Jump(dst) => {
                    let d = dst as usize;
                    if d >= code_len {
                        return Err("bytecode branch trap");
                    }
                    pc = d;
                }
                Inst::Br(tidx) => {
                    if take_branch(targets, tidx, &mut pc, &mut sp, stack_base, stack, code_len, host)? {
                        // Return from current frame.
                        if do_return(&mut depth, &frames, stack, &mut locals_base, &mut stack_base, &mut sp, &mut pc, host)? {
                            return Ok(());
                        }
                    }
                }
                Inst::BrIf(tidx) => {
                    let cond = pop1!() as i32;
                    if cond != 0 {
                        if take_branch(targets, tidx, &mut pc, &mut sp, stack_base, stack, code_len, host)? {
                            if do_return(&mut depth, &frames, stack, &mut locals_base, &mut stack_base, &mut sp, &mut pc, host)? {
                                return Ok(());
                            }
                        }
                    }
                }
                Inst::BrTable(sid) => {
                    let idx = pop1!() as i32;
                    let si = sid as usize;
                    if si >= table_spans.len() {
                        return Err("bytecode br_table trap");
                    }
                    let span = table_spans[si];
                    let tidx = if idx >= 0 && (idx as u32) < span.count {
                        let pos = (span.offset as usize).saturating_add(idx as usize);
                        if pos >= br_tables.len() {
                            return Err("bytecode br_table trap");
                        }
                        br_tables[pos]
                    } else {
                        span.default_target
                    };
                    if take_branch(targets, tidx, &mut pc, &mut sp, stack_base, stack, code_len, host)? {
                        if do_return(&mut depth, &frames, stack, &mut locals_base, &mut stack_base, &mut sp, &mut pc, host)? {
                            return Ok(());
                        }
                    }
                }
                Inst::Return => {
                    if do_return(&mut depth, &frames, stack, &mut locals_base, &mut stack_base, &mut sp, &mut pc, host)? {
                        return Ok(());
                    }
                }
                Inst::Call(raw_fidx) => {
                    let fidx = raw_fidx as usize;
                    if fidx < self.import_count {
                        let (np, nr) = self.types_for_import(fidx)?;
                        let n = usize::from(np).min(8);
                        if sp < stack_base + n || sp > STACK_CELLS_CAP {
                            return Err("value stack overflow or underflow");
                        }
                        let mut args = [0i64; 8];
                        for k in (0..n).rev() {
                            sp -= 1;
                            args[k] = stack[sp];
                        }
                        let mut res: Option<i64> = None;
                        host.call_host(fidx, &args[..n], &mut res, depth)?;
                        if nr > 0 {
                            push1!(res.unwrap_or(0));
                        }
                    } else {
                        if depth >= MAX_CALL_DEPTH {
                            return Err("call depth limit (16 functions deep)");
                        }
                        let li = fidx - self.import_count;
                        if li >= funcs.len() {
                            return Err("bad function index");
                        }
                        let callee = funcs[li];
                        let np = usize::from(callee.nparams);
                        if sp < stack_base + np {
                            return Err("value stack overflow or underflow");
                        }
                        let new_locals_base = sp - np;
                        let new_stack_base = new_locals_base + usize::from(callee.nlocals);
                        let needed = new_locals_base + usize::from(callee.max_frame);
                        if needed > STACK_CELLS_CAP || new_stack_base > STACK_CELLS_CAP {
                            return Err("value stack overflow or underflow");
                        }
                        let mut zi = new_locals_base + np;
                        while zi < new_stack_base {
                            stack[zi] = 0;
                            zi += 1;
                        }
                        frames[depth] = Frame {
                            return_pc: pc,
                            locals_base: new_locals_base,
                            stack_base: new_stack_base,
                            nresults: usize::from(callee.nresults),
                        };
                        depth += 1;
                        locals_base = new_locals_base;
                        stack_base = new_stack_base;
                        sp = new_stack_base;
                        pc = callee.code_start as usize;
                        host.note_depth(depth);
                    }
                }
            }
        }
    }

    fn types_for_import(&self, fidx: usize) -> Result<(u16, u16), &'static str> {
        self.import_sigs.get(fidx).copied().ok_or("unknown function")
    }
}

#[derive(Clone, Copy)]
struct Frame {
    return_pc: usize,
    locals_base: usize,
    stack_base: usize,
    nresults: usize,
}

#[inline(always)]
fn take_branch<H: HostEnv>(
    targets: &[BrTarget],
    tidx: u32,
    pc: &mut usize,
    sp: &mut usize,
    stack_base: usize,
    stack: &mut [i64],
    code_len: usize,
    host: &H,
) -> Result<bool, &'static str> {
    let ti = tidx as usize;
    if ti >= targets.len() {
        return Err("bytecode branch trap");
    }
    let t = targets[ti];
    if t.is_return {
        return Ok(true);
    }
    if t.is_loop {
        host.loop_poll()?;
    }
    let arity = usize::from(t.arity);
    if *sp < stack_base + arity || *sp > stack.len() || arity > 1 {
        return Err("value stack overflow or underflow");
    }
    let carried = if arity == 1 { Some(stack[*sp - 1]) } else { None };
    let dst_sp = stack_base.saturating_add(usize::from(t.drop_to));
    if dst_sp + arity > stack.len() {
        return Err("value stack overflow or underflow");
    }
    *sp = dst_sp;
    if let Some(v) = carried {
        stack[*sp] = v;
        *sp += 1;
    }
    let dst_pc = t.pc as usize;
    if dst_pc >= code_len {
        return Err("bytecode branch trap");
    }
    *pc = dst_pc;
    Ok(false)
}

#[inline(always)]
fn do_return<H: HostEnv>(
    depth: &mut usize,
    frames: &[Frame; MAX_CALL_DEPTH],
    stack: &mut [i64],
    locals_base: &mut usize,
    stack_base: &mut usize,
    sp: &mut usize,
    pc: &mut usize,
    host: &H,
) -> Result<bool, &'static str> {
    if *depth == 0 || *depth > frames.len() {
        return Err("bytecode frame trap");
    }
    let cur = frames[*depth - 1];
    if *sp < cur.stack_base + cur.nresults || *sp > stack.len() || cur.nresults > 1 {
        return Err("value stack underflow at return");
    }
    if *depth <= 1 {
        return Ok(true);
    }
    let mut ret_val = 0i64;
    if cur.nresults == 1 {
        ret_val = stack[*sp - 1];
    }
    *sp = cur.locals_base;
    if cur.nresults == 1 {
        if *sp >= stack.len() {
            return Err("value stack overflow or underflow");
        }
        stack[*sp] = ret_val;
        *sp += 1;
    }
    *depth -= 1;
    let caller = frames[*depth - 1];
    *locals_base = caller.locals_base;
    *stack_base = caller.stack_base;
    *pc = cur.return_pc;
    host.return_depth(*depth);
    Ok(false)
}

#[inline(always)]
fn exec_bin(op: u8, a: i64, b: i64) -> Result<i64, &'static str> {
    match op {
        0x46..=0x4F => {
            let (ai, bi) = (a as i32, b as i32);
            let r = match op {
                0x46 => ai == bi,
                0x47 => ai != bi,
                0x48 => ai < bi,
                0x49 => (ai as u32) < (bi as u32),
                0x4A => ai > bi,
                0x4B => (ai as u32) > (bi as u32),
                0x4C => ai <= bi,
                0x4D => (ai as u32) <= (bi as u32),
                0x4E => ai >= bi,
                _ => (ai as u32) >= (bi as u32),
            };
            Ok(i64::from(r as i32))
        }
        0x51..=0x5A => {
            let r = match op {
                0x51 => a == b,
                0x52 => a != b,
                0x53 => a < b,
                0x54 => (a as u64) < (b as u64),
                0x55 => a > b,
                0x56 => (a as u64) > (b as u64),
                0x57 => a <= b,
                0x58 => (a as u64) <= (b as u64),
                0x59 => a >= b,
                _ => (a as u64) >= (b as u64),
            };
            Ok(i64::from(r as i32))
        }
        0x5B | 0x5D | 0x5E => {
            let (fa, fb) = (f32::from_bits(a as i32 as u32), f32::from_bits(b as i32 as u32));
            let r = match op {
                0x5B => fa == fb,
                0x5D => fa < fb,
                _ => fa > fb,
            };
            Ok(i64::from(r as i32))
        }
        0x61 | 0x63 | 0x64 => {
            let (fa, fb) = (f64::from_bits(a as u64), f64::from_bits(b as u64));
            let r = match op {
                0x61 => fa == fb,
                0x63 => fa < fb,
                _ => fa > fb,
            };
            Ok(i64::from(r as i32))
        }
        0x6A..=0x78 => {
            let (ai, bi) = (a as i32, b as i32);
            let s = (bi as u32) & 31;
            let r = match op {
                0x6A => ai.wrapping_add(bi),
                0x6B => ai.wrapping_sub(bi),
                0x6C => ai.wrapping_mul(bi),
                0x6D => {
                    if bi == 0 {
                        return Err("div by zero");
                    }
                    ai.wrapping_div(bi)
                }
                0x6E => {
                    if bi == 0 {
                        return Err("div by zero");
                    }
                    ((ai as u32) / (bi as u32)) as i32
                }
                0x6F => {
                    if bi == 0 {
                        return Err("rem by zero");
                    }
                    ai.wrapping_rem(bi)
                }
                0x70 => {
                    if bi == 0 {
                        return Err("rem by zero");
                    }
                    ((ai as u32) % (bi as u32)) as i32
                }
                0x71 => ai & bi,
                0x72 => ai | bi,
                0x73 => ai ^ bi,
                0x74 => ai.wrapping_shl(s),
                0x75 => ai.wrapping_shr(s),
                0x76 => ((ai as u32) >> s) as i32,
                0x77 => ai.rotate_left(s),
                _ => ai.rotate_right(s),
            };
            Ok(i64::from(r))
        }
        0x7C..=0x8A => {
            let s = (b as u64 & 63) as u32;
            let r = match op {
                0x7C => a.wrapping_add(b),
                0x7D => a.wrapping_sub(b),
                0x7E => a.wrapping_mul(b),
                0x7F => {
                    if b == 0 {
                        return Err("i64 div by zero");
                    }
                    a.wrapping_div(b)
                }
                0x80 => {
                    if b == 0 {
                        return Err("i64 div by zero");
                    }
                    ((a as u64) / (b as u64)) as i64
                }
                0x81 => {
                    if b == 0 {
                        return Err("i64 rem by zero");
                    }
                    a.wrapping_rem(b)
                }
                0x82 => {
                    if b == 0 {
                        return Err("i64 rem by zero");
                    }
                    ((a as u64) % (b as u64)) as i64
                }
                0x83 => a & b,
                0x84 => a | b,
                0x85 => a ^ b,
                0x86 => a.wrapping_shl(s),
                0x87 => a.wrapping_shr(s),
                0x88 => ((a as u64) >> s) as i64,
                0x89 => a.rotate_left(s),
                _ => a.rotate_right(s),
            };
            Ok(r)
        }
        0x92..=0x95 => {
            let (fa, fb) = (f32::from_bits(a as i32 as u32), f32::from_bits(b as i32 as u32));
            let r = match op {
                0x92 => fa + fb,
                0x93 => fa - fb,
                0x94 => fa * fb,
                _ => fa / fb,
            };
            Ok(i64::from(r.to_bits() as i32))
        }
        0xA0..=0xA3 => {
            let (fa, fb) = (f64::from_bits(a as u64), f64::from_bits(b as u64));
            let r = match op {
                0xA0 => fa + fb,
                0xA1 => fa - fb,
                0xA2 => fa * fb,
                _ => fa / fb,
            };
            Ok(r.to_bits() as i64)
        }
        _ => Err("unsupported opcode"),
    }
}
