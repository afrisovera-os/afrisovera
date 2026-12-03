#![forbid(unsafe_code)]
#![allow(dead_code)]
//! On-OS Nia Script / WAT compiler for AfriSovera Studio (Wave 18 W18-C).
//!
//! Compiles human-readable S-expression WebAssembly (`(module ...)` with `(perm ...)`, `(cap N)`,
//! `(data ...)`, `(fn ...)`/`(func ...)`, folded and flat instructions, auto-imported `afri`
//! host calls, and `i32`/`i64` bitwise `clz`/`ctz`/`popcnt`) into valid WebAssembly 1.0 bytes.
//! Every generated module is checked with `super::check::validate` before it is returned.

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const MAX_SRC_BYTES: usize = 8192;
const MAX_TOKENS: usize = 2048;

/// Built-in Studio starter template 1: console greeting via VFS-free data segment + `putc`/`print`.
pub const TPL_HELLO: &str = "\
;; Template 1: Hello Studio (W18-C)\n\
(module\n\
  (perm print putc)\n\
  (cap 8)\n\
  (data 0 \"Hello from AfriSovera Studio!\\n\\00\")\n\
  (fn run (local $p i32) (local $c i32)\n\
    (block $brk\n\
      (loop $lp\n\
        (local.set $c (i32.load8_u (local.get $p)))\n\
        (br_if $brk (i32.eqz (local.get $c)))\n\
        (call $putc (local.get $c))\n\
        (local.set $p (i32.add (local.get $p) (i32.const 1)))\n\
        (br $lp)))\n\
    (call $print (i32.const 2026))))\n";

/// Built-in Studio starter template 2: helper function exercising W18-C `clz`/`ctz`/`popcnt`.
pub const TPL_BITOPS: &str = "\
;; Template 2: C++/Zig Bitops Benchmark\n\
(module\n\
  (perm print)\n\
  (cap 4)\n\
  (fn $score (param $x i32) (result i32)\n\
    (i32.add\n\
      (i32.add (i32.popcnt (local.get $x)) (i32.clz (local.get $x)))\n\
      (i32.add (i32.ctz (local.get $x)) (i32.const 14))))\n\
  (fn run\n\
    (call $print (call $score (i32.const 61680)))))\n";

/// Built-in Studio starter template 3: tight 1..1000 loop executed on `nia_bc`.
pub const TPL_LOOP: &str = "\
;; Template 3: Fast Bytecode Sum 1..1000\n\
(module\n\
  (perm print)\n\
  (cap 4)\n\
  (fn run (local $i i32) (local $sum i32)\n\
    (local.set $i (i32.const 1))\n\
    (block $done\n\
      (loop $again\n\
        (br_if $done (i32.gt_s (local.get $i) (i32.const 1000)))\n\
        (local.set $sum (i32.add (local.get $sum) (local.get $i)))\n\
        (local.set $i (i32.add (local.get $i) (i32.const 1)))\n\
        (br $again)))\n\
    (call $print (local.get $sum))))\n";

enum Tok {
    LParen,
    RParen,
    Str(Vec<u8>),
    Atom(String),
}

enum Node {
    List(Vec<Node>),
    Atom(String),
    Str(Vec<u8>),
}

#[derive(Clone, Copy)]
struct HostDef {
    name: &'static str,
    params: &'static [u8],
    results: &'static [u8],
}

const KNOWN_HOSTS: &[HostDef] = &[
    HostDef { name: "print", params: &[0x7F], results: &[] },
    HostDef { name: "putc", params: &[0x7F], results: &[] },
    HostDef { name: "print64", params: &[0x7E], results: &[] },
    HostDef { name: "time", params: &[], results: &[0x7F] },
    HostDef { name: "random", params: &[], results: &[0x7F] },
    HostDef { name: "sleep_ms", params: &[0x7F], results: &[0x7F] },
];

struct FnAst {
    name: Option<String>,
    export: Option<String>,
    params: Vec<(Option<String>, u8)>,
    results: Vec<u8>,
    locals: Vec<(Option<String>, u8)>,
    body: Vec<Node>,
}

struct CtrlSlot {
    label: Option<String>,
    is_loop: bool,
}

fn push_uleb(out: &mut Vec<u8>, mut n: u32) {
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn push_sleb64(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let sign = (byte & 0x40) != 0;
        let done = (v == 0 && !sign) || (v == -1 && sign);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn push_section(wasm: &mut Vec<u8>, id: u8, payload: &[u8]) {
    wasm.push(id);
    push_uleb(wasm, payload.len() as u32);
    wasm.extend_from_slice(payload);
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn tokenize(src: &str) -> Result<Vec<Tok>, &'static str> {
    if src.len() > MAX_SRC_BYTES {
        return Err("source exceeds 8 KiB limit");
    }
    let b = src.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        if out.len() >= MAX_TOKENS {
            return Err("too many tokens");
        }
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b';' && b.get(i + 1) == Some(&b';') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'(' && b.get(i + 1) == Some(&b';') {
            let mut depth = 1usize;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i] == b'(' && b.get(i + 1) == Some(&b';') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b';' && b.get(i + 1) == Some(&b')') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err("unclosed block comment");
            }
            continue;
        }
        if c == b'(' {
            out.push(Tok::LParen);
            i += 1;
        } else if c == b')' {
            out.push(Tok::RParen);
            i += 1;
        } else if c == b'"' {
            i += 1;
            let mut s = Vec::new();
            let mut closed = false;
            while i < b.len() {
                if b[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if b[i] == b'\\' {
                    i += 1;
                    let esc = *b.get(i).ok_or("unterminated string escape")?;
                    match esc {
                        b'n' => {
                            s.push(b'\n');
                            i += 1;
                        }
                        b'r' => {
                            s.push(b'\r');
                            i += 1;
                        }
                        b't' => {
                            s.push(b'\t');
                            i += 1;
                        }
                        b'\\' | b'"' | b'\'' => {
                            s.push(esc);
                            i += 1;
                        }
                        _ => {
                            let h1 = hex_val(esc).ok_or("bad hex escape")?;
                            let h2 = hex_val(*b.get(i + 1).ok_or("bad hex escape")?).ok_or("bad hex escape")?;
                            s.push((h1 << 4) | h2);
                            i += 2;
                        }
                    }
                } else {
                    s.push(b[i]);
                    i += 1;
                }
            }
            if !closed {
                return Err("unterminated string literal");
            }
            out.push(Tok::Str(s));
        } else {
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'(' && b[i] != b')' && b[i] != b'"' {
                i += 1;
            }
            let atom = core::str::from_utf8(&b[start..i]).map_err(|_| "invalid utf-8")?;
            out.push(Tok::Atom(String::from(atom)));
        }
    }
    Ok(out)
}

fn parse_sexp(toks: &[Tok], pos: &mut usize, depth: usize) -> Result<Node, &'static str> {
    if depth > 64 {
        return Err("nesting too deep");
    }
    match toks.get(*pos) {
        Some(Tok::LParen) => {
            *pos += 1;
            let mut items = Vec::new();
            while *pos < toks.len() {
                if matches!(toks.get(*pos), Some(Tok::RParen)) {
                    *pos += 1;
                    return Ok(Node::List(items));
                }
                items.push(parse_sexp(toks, pos, depth + 1)?);
            }
            Err("unclosed '('")
        }
        Some(Tok::RParen) => Err("unexpected ')'"),
        Some(Tok::Atom(s)) => {
            *pos += 1;
            Ok(Node::Atom(s.clone()))
        }
        Some(Tok::Str(v)) => {
            *pos += 1;
            Ok(Node::Str(v.clone()))
        }
        None => Err("unexpected end of tokens"),
    }
}

fn parse_valtype(s: &str) -> Result<u8, &'static str> {
    match s {
        "i32" => Ok(0x7F),
        "i64" => Ok(0x7E),
        "f32" => Ok(0x7D),
        "f64" => Ok(0x7C),
        _ => Err("unknown value type"),
    }
}

fn parse_int64(s: &str) -> Result<i64, &'static str> {
    let clean = s.strip_prefix('+').unwrap_or(s);
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map(|u| u as i64).map_err(|_| "bad hex integer")
    } else if let Some(neg) = clean.strip_prefix("-0x").or_else(|| clean.strip_prefix("-0X")) {
        u64::from_str_radix(neg, 16)
            .map(|u| (u as i64).wrapping_neg())
            .map_err(|_| "bad hex integer")
    } else {
        clean.parse::<i64>().map_err(|_| "bad integer literal")
    }
}

fn trim_name(s: &str) -> &str {
    s.strip_prefix('$').unwrap_or(s)
}

fn resolve_label(ctrls: &[CtrlSlot], tok: &str) -> Result<u32, &'static str> {
    if let Ok(idx) = tok.parse::<u32>() {
        if (idx as usize) >= ctrls.len() {
            return Err("unknown branch label");
        }
        return Ok(idx);
    }
    let want = tok;
    for (rev, slot) in ctrls.iter().rev().enumerate() {
        if slot.label.as_deref() == Some(want) {
            return Ok(rev as u32);
        }
    }
    Err("unknown branch label")
}

fn resolve_local(ast: &FnAst, tok: &str) -> Result<u32, &'static str> {
    if let Ok(idx) = tok.parse::<u32>() {
        return Ok(idx);
    }
    for (i, (nm, _)) in ast.params.iter().enumerate() {
        if nm.as_deref() == Some(tok) {
            return Ok(i as u32);
        }
    }
    let off = ast.params.len();
    for (i, (nm, _)) in ast.locals.iter().enumerate() {
        if nm.as_deref() == Some(tok) {
            return Ok((off + i) as u32);
        }
    }
    Err("unknown local name")
}

fn scan_host_refs(nodes: &[Node], hosts: &mut Vec<HostDef>) {
    for n in nodes {
        if let Node::List(items) = n {
            if let Some(Node::Atom(op)) = items.first() {
                if op == "call" {
                    if let Some(Node::Atom(target)) = items.get(1) {
                        let raw = trim_name(target);
                        if let Some(h) = KNOWN_HOSTS.iter().find(|h| h.name == raw) {
                            if !hosts.iter().any(|u| u.name == h.name) {
                                hosts.push(*h);
                            }
                        }
                    }
                }
            }
            scan_host_refs(items, hosts);
        }
    }
    for (idx, n) in nodes.iter().enumerate() {
        if let Node::Atom(op) = n {
            if op == "call" {
                if let Some(Node::Atom(target)) = nodes.get(idx + 1) {
                    let raw = trim_name(target);
                    if let Some(h) = KNOWN_HOSTS.iter().find(|h| h.name == raw) {
                        if !hosts.iter().any(|u| u.name == h.name) {
                            hosts.push(*h);
                        }
                    }
                }
            }
        }
    }
}

fn find_func_index(tok: &str, hosts: &[HostDef], fn_names: &[Option<String>]) -> Result<u32, &'static str> {
    if let Ok(n) = tok.parse::<u32>() {
        return Ok(n);
    }
    let raw = trim_name(tok);
    if let Some(pos) = hosts.iter().position(|h| h.name == raw) {
        return Ok(pos as u32);
    }
    for (i, nm) in fn_names.iter().enumerate() {
        if nm.as_deref() == Some(tok) || nm.as_deref().map(trim_name) == Some(raw) {
            return Ok((hosts.len() + i) as u32);
        }
    }
    Err("unknown function")
}

fn opcode_unary(op: &str) -> Option<u8> {
    Some(match op {
        "i32.eqz" => 0x45,
        "i64.eqz" => 0x50,
        "i32.clz" => 0x67,
        "i32.ctz" => 0x68,
        "i32.popcnt" => 0x69,
        "i64.clz" => 0x79,
        "i64.ctz" => 0x7A,
        "i64.popcnt" => 0x7B,
        "i32.wrap_i64" => 0xA7,
        "i64.extend_i32_s" => 0xAC,
        "i64.extend_i32_u" => 0xAD,
        _ => return None,
    })
}

fn opcode_binary(op: &str) -> Option<u8> {
    Some(match op {
        "i32.eq" => 0x46,
        "i32.ne" => 0x47,
        "i32.lt_s" => 0x48,
        "i32.lt_u" => 0x49,
        "i32.gt_s" => 0x4A,
        "i32.gt_u" => 0x4B,
        "i32.le_s" => 0x4C,
        "i32.le_u" => 0x4D,
        "i32.ge_s" => 0x4E,
        "i32.ge_u" => 0x4F,
        "i64.eq" => 0x51,
        "i64.ne" => 0x52,
        "i64.lt_s" => 0x53,
        "i64.lt_u" => 0x54,
        "i64.gt_s" => 0x55,
        "i64.gt_u" => 0x56,
        "i64.le_s" => 0x57,
        "i64.le_u" => 0x58,
        "i64.ge_s" => 0x59,
        "i64.ge_u" => 0x5A,
        "i32.add" => 0x6A,
        "i32.sub" => 0x6B,
        "i32.mul" => 0x6C,
        "i32.div_s" => 0x6D,
        "i32.div_u" => 0x6E,
        "i32.rem_s" => 0x6F,
        "i32.rem_u" => 0x70,
        "i32.and" => 0x71,
        "i32.or" => 0x72,
        "i32.xor" => 0x73,
        "i32.shl" => 0x74,
        "i32.shr_s" => 0x75,
        "i32.shr_u" => 0x76,
        "i32.rotl" => 0x77,
        "i32.rotr" => 0x78,
        "i64.add" => 0x7C,
        "i64.sub" => 0x7D,
        "i64.mul" => 0x7E,
        "i64.div_s" => 0x7F,
        "i64.div_u" => 0x80,
        "i64.rem_s" => 0x81,
        "i64.rem_u" => 0x82,
        "i64.and" => 0x83,
        "i64.or" => 0x84,
        "i64.xor" => 0x85,
        "i64.shl" => 0x86,
        "i64.shr_s" => 0x87,
        "i64.shr_u" => 0x88,
        "i64.rotl" => 0x89,
        "i64.rotr" => 0x8A,
        _ => return None,
    })
}

fn mem_op(op: &str) -> Option<(u8, u32)> {
    Some(match op {
        "i32.load" => (0x28, 2),
        "i64.load" => (0x29, 3),
        "i32.load8_s" => (0x2C, 0),
        "i32.load8_u" => (0x2D, 0),
        "i32.load16_s" => (0x2E, 1),
        "i32.load16_u" => (0x2F, 1),
        "i64.load8_s" => (0x30, 0),
        "i64.load8_u" => (0x31, 0),
        "i64.load16_s" => (0x32, 1),
        "i64.load16_u" => (0x33, 1),
        "i64.load32_s" => (0x34, 2),
        "i64.load32_u" => (0x35, 2),
        "i32.store" => (0x36, 2),
        "i64.store" => (0x37, 3),
        "i32.store8" => (0x3A, 0),
        "i32.store16" => (0x3B, 1),
        "i64.store8" => (0x3C, 0),
        "i64.store16" => (0x3D, 1),
        "i64.store32" => (0x3E, 2),
        _ => return None,
    })
}

fn block_header(items: &[Node], idx: &mut usize) -> Result<(Option<String>, u8), &'static str> {
    let mut lbl = None;
    if let Some(Node::Atom(s)) = items.get(*idx) {
        if s.starts_with('$') {
            lbl = Some(s.clone());
            *idx += 1;
        }
    }
    let mut bt = 0x40u8;
    if let Some(Node::List(res)) = items.get(*idx) {
        if matches!(res.first(), Some(Node::Atom(a)) if a == "result") {
            let t = match res.get(1) {
                Some(Node::Atom(ts)) => parse_valtype(ts)?,
                _ => return Err("bad result block type"),
            };
            bt = t;
            *idx += 1;
        }
    }
    Ok((lbl, bt))
}

fn emit_list_instr(
    items: &[Node],
    ast: &FnAst,
    hosts: &[HostDef],
    fn_names: &[Option<String>],
    globals: &[(Option<String>, u8, bool, i64)],
    ctrls: &mut Vec<CtrlSlot>,
    code: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let op = match items.first() {
        Some(Node::Atom(a)) => a.as_str(),
        _ => return Err("expected instruction name"),
    };
    let mut idx = 1usize;

    match op {
        "block" | "loop" => {
            let (lbl, bt) = block_header(items, &mut idx)?;
            code.push(if op == "block" { 0x02 } else { 0x03 });
            code.push(bt);
            ctrls.push(CtrlSlot { label: lbl, is_loop: op == "loop" });
            emit_nodes(&items[idx..], ast, hosts, fn_names, globals, ctrls, code)?;
            ctrls.pop();
            code.push(0x0B);
            return Ok(());
        }
        "if" => {
            let (lbl, bt) = block_header(items, &mut idx)?;
            let mut then_nodes: Option<&[Node]> = None;
            let mut else_nodes: Option<&[Node]> = None;
            for item in &items[idx..] {
                match item {
                    Node::List(sub) if matches!(sub.first(), Some(Node::Atom(k)) if k == "then") => {
                        then_nodes = Some(&sub[1..]);
                    }
                    Node::List(sub) if matches!(sub.first(), Some(Node::Atom(k)) if k == "else") => {
                        else_nodes = Some(&sub[1..]);
                    }
                    other => {
                        emit_node(other, ast, hosts, fn_names, globals, ctrls, code)?;
                    }
                }
            }
            code.push(0x04);
            code.push(bt);
            ctrls.push(CtrlSlot { label: lbl, is_loop: false });
            if let Some(tn) = then_nodes {
                emit_nodes(tn, ast, hosts, fn_names, globals, ctrls, code)?;
            }
            if let Some(en) = else_nodes {
                code.push(0x05);
                emit_nodes(en, ast, hosts, fn_names, globals, ctrls, code)?;
            }
            ctrls.pop();
            code.push(0x0B);
            return Ok(());
        }
        _ => {}
    }

    // Immediate extraction for folded expressions `(op imm... child_expr...)`
    let mut imms: Vec<&str> = Vec::new();
    while let Some(Node::Atom(a)) = items.get(idx) {
        imms.push(a.as_str());
        idx += 1;
    }
    // Emit any nested operand S-expressions first.
    for child in &items[idx..] {
        emit_node(child, ast, hosts, fn_names, globals, ctrls, code)?;
    }

    emit_single_op(op, &imms, ast, hosts, fn_names, globals, ctrls, code)
}

fn emit_single_op(
    op: &str,
    imms: &[&str],
    ast: &FnAst,
    hosts: &[HostDef],
    fn_names: &[Option<String>],
    globals: &[(Option<String>, u8, bool, i64)],
    ctrls: &mut Vec<CtrlSlot>,
    code: &mut Vec<u8>,
) -> Result<(), &'static str> {
    if let Some(u) = opcode_unary(op) {
        code.push(u);
        return Ok(());
    }
    if let Some(b) = opcode_binary(op) {
        code.push(b);
        return Ok(());
    }
    if let Some((mop, def_align)) = mem_op(op) {
        let mut off = 0u32;
        for &im in imms {
            if let Some(s) = im.strip_prefix("offset=") {
                off = s.parse::<u32>().map_err(|_| "bad memory offset")?;
            }
        }
        code.push(mop);
        push_uleb(code, def_align);
        push_uleb(code, off);
        return Ok(());
    }
    match op {
        "unreachable" => code.push(0x00),
        "nop" => code.push(0x01),
        "return" => code.push(0x0F),
        "drop" => code.push(0x1A),
        "select" => code.push(0x1B),
        "memory.size" => {
            code.push(0x3F);
            code.push(0x00);
        }
        "memory.grow" => {
            code.push(0x40);
            code.push(0x00);
        }
        "i32.const" => {
            let v = parse_int64(*imms.first().ok_or("i32.const needs operand")?)? as i32;
            code.push(0x41);
            push_sleb64(code, i64::from(v));
        }
        "i64.const" => {
            let v = parse_int64(*imms.first().ok_or("i64.const needs operand")?)?;
            code.push(0x42);
            push_sleb64(code, v);
        }
        "local.get" => {
            let i = resolve_local(ast, imms.first().ok_or("local.get needs index")?)?;
            code.push(0x20);
            push_uleb(code, i);
        }
        "local.set" => {
            let i = resolve_local(ast, imms.first().ok_or("local.set needs index")?)?;
            code.push(0x21);
            push_uleb(code, i);
        }
        "local.tee" => {
            let i = resolve_local(ast, imms.first().ok_or("local.tee needs index")?)?;
            code.push(0x22);
            push_uleb(code, i);
        }
        "global.get" => {
            let tok = *imms.first().ok_or("global.get needs index")?;
            let i = tok.parse::<u32>().ok().or_else(|| {
                globals.iter().position(|g| g.0.as_deref() == Some(tok)).map(|x| x as u32)
            }).ok_or("unknown global")?;
            code.push(0x23);
            push_uleb(code, i);
        }
        "global.set" => {
            let tok = *imms.first().ok_or("global.set needs index")?;
            let i = tok.parse::<u32>().ok().or_else(|| {
                globals.iter().position(|g| g.0.as_deref() == Some(tok)).map(|x| x as u32)
            }).ok_or("unknown global")?;
            code.push(0x24);
            push_uleb(code, i);
        }
        "br" => {
            let l = resolve_label(ctrls, imms.first().ok_or("br needs label")?)?;
            code.push(0x0C);
            push_uleb(code, l);
        }
        "br_if" => {
            let l = resolve_label(ctrls, imms.first().ok_or("br_if needs label")?)?;
            code.push(0x0D);
            push_uleb(code, l);
        }
        "call" => {
            let f = find_func_index(imms.first().ok_or("call needs target")?, hosts, fn_names)?;
            code.push(0x10);
            push_uleb(code, f);
        }
        _ => return Err("unsupported WAT instruction"),
    }
    Ok(())
}

fn emit_node(
    n: &Node,
    ast: &FnAst,
    hosts: &[HostDef],
    fn_names: &[Option<String>],
    globals: &[(Option<String>, u8, bool, i64)],
    ctrls: &mut Vec<CtrlSlot>,
    code: &mut Vec<u8>,
) -> Result<(), &'static str> {
    match n {
        Node::List(items) => emit_list_instr(items, ast, hosts, fn_names, globals, ctrls, code),
        _ => Err("unexpected bare token in folded mode"),
    }
}

fn emit_nodes(
    nodes: &[Node],
    ast: &FnAst,
    hosts: &[HostDef],
    fn_names: &[Option<String>],
    globals: &[(Option<String>, u8, bool, i64)],
    ctrls: &mut Vec<CtrlSlot>,
    code: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let mut i = 0usize;
    while i < nodes.len() {
        match &nodes[i] {
            Node::List(items) => {
                emit_list_instr(items, ast, hosts, fn_names, globals, ctrls, code)?;
                i += 1;
            }
            Node::Atom(op) => {
                i += 1;
                match op.as_str() {
                    "block" | "loop" | "if" => {
                        let mut lbl = None;
                        if let Some(Node::Atom(s)) = nodes.get(i) {
                            if s.starts_with('$') {
                                lbl = Some(s.clone());
                                i += 1;
                            }
                        }
                        let bt = if let Some(Node::List(res)) = nodes.get(i) {
                            if matches!(res.first(), Some(Node::Atom(a)) if a == "result") {
                                let t = match res.get(1) {
                                    Some(Node::Atom(ts)) => parse_valtype(ts)?,
                                    _ => return Err("bad block result"),
                                };
                                i += 1;
                                t
                            } else {
                                0x40
                            }
                        } else {
                            0x40
                        };
                        let byte = match op.as_str() {
                            "block" => 0x02,
                            "loop" => 0x03,
                            _ => 0x04,
                        };
                        code.push(byte);
                        code.push(bt);
                        ctrls.push(CtrlSlot { label: lbl, is_loop: op == "loop" });
                    }
                    "else" => code.push(0x05),
                    "end" => {
                        if ctrls.pop().is_none() {
                            return Err("unmatched 'end'");
                        }
                        code.push(0x0B);
                    }
                    "i32.const" | "i64.const" | "local.get" | "local.set" | "local.tee"
                    | "global.get" | "global.set" | "br" | "br_if" | "call" => {
                        let arg = match nodes.get(i) {
                            Some(Node::Atom(a)) => {
                                i += 1;
                                a.as_str()
                            }
                            _ => return Err("missing instruction operand"),
                        };
                        emit_single_op(op, &[arg], ast, hosts, fn_names, globals, ctrls, code)?;
                    }
                    _ => {
                        let mut imms: Vec<&str> = Vec::new();
                        if mem_op(op).is_some() {
                            while let Some(Node::Atom(a)) = nodes.get(i) {
                                if a.starts_with("offset=") {
                                    imms.push(a.as_str());
                                    i += 1;
                                } else {
                                    break;
                                }
                            }
                        }
                        emit_single_op(op, &imms, ast, hosts, fn_names, globals, ctrls, code)?;
                    }
                }
            }
            Node::Str(_) => return Err("unexpected string literal inside function body"),
        }
    }
    Ok(())
}

fn parse_fn(items: &[Node]) -> Result<FnAst, &'static str> {
    let mut name: Option<String> = None;
    let mut export: Option<String> = None;
    let mut params = Vec::new();
    let mut results = Vec::new();
    let mut locals = Vec::new();
    let mut body = Vec::new();
    let mut i = 1usize;

    if let Some(Node::Atom(first)) = items.get(i) {
        if first == "run" {
            export = Some(String::from("run"));
            name = Some(String::from("run"));
            i += 1;
        } else if first.starts_with('$') {
            name = Some(first.clone());
            if trim_name(first) == "run" {
                export = Some(String::from("run"));
            }
            i += 1;
        }
    }

    while i < items.len() {
        match &items[i] {
            Node::List(sub) => {
                if let Some(Node::Atom(tag)) = sub.first() {
                    match tag.as_str() {
                        "export" => {
                            if let Some(Node::Str(b)) = sub.get(1) {
                                export = Some(String::from(core::str::from_utf8(b).map_err(|_| "bad export name")?));
                            } else {
                                return Err("bad (export ...)");
                            }
                            i += 1;
                            continue;
                        }
                        "param" => {
                            let mut j = 1usize;
                            let mut pname = None;
                            if let Some(Node::Atom(s)) = sub.get(j) {
                                if s.starts_with('$') {
                                    pname = Some(s.clone());
                                    j += 1;
                                }
                            }
                            while j < sub.len() {
                                match sub.get(j) {
                                    Some(Node::Atom(ts)) => {
                                        params.push((pname.take(), parse_valtype(ts)?));
                                        j += 1;
                                    }
                                    _ => return Err("bad (param ...)"),
                                }
                            }
                            i += 1;
                            continue;
                        }
                        "result" => {
                            for n in &sub[1..] {
                                match n {
                                    Node::Atom(ts) => results.push(parse_valtype(ts)?),
                                    _ => return Err("bad (result ...)"),
                                }
                            }
                            i += 1;
                            continue;
                        }
                        "local" => {
                            let mut j = 1usize;
                            let mut lname = None;
                            if let Some(Node::Atom(s)) = sub.get(j) {
                                if s.starts_with('$') {
                                    lname = Some(s.clone());
                                    j += 1;
                                }
                            }
                            while j < sub.len() {
                                match sub.get(j) {
                                    Some(Node::Atom(ts)) => {
                                        locals.push((lname.take(), parse_valtype(ts)?));
                                        j += 1;
                                    }
                                    _ => return Err("bad (local ...)"),
                                }
                            }
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                break;
            }
            _ => break,
        }
    }

    body.extend(items[i..].iter().map(clone_node));
    Ok(FnAst { name, export, params, results, locals, body })
}

fn clone_node(n: &Node) -> Node {
    match n {
        Node::Atom(s) => Node::Atom(s.clone()),
        Node::Str(v) => Node::Str(v.clone()),
        Node::List(items) => Node::List(items.iter().map(clone_node).collect()),
    }
}

/// Compile Nia Script / WAT text into a validated WebAssembly 1.0 module.
pub fn compile(src: &str) -> Result<Vec<u8>, &'static str> {
    let toks = tokenize(src)?;
    let mut pos = 0usize;
    let root = parse_sexp(&toks, &mut pos, 0)?;
    if pos != toks.len() {
        return Err("trailing tokens after module");
    }
    let items = match root {
        Node::List(v) if matches!(v.first(), Some(Node::Atom(a)) if a == "module") => v,
        _ => return Err("expected top-level (module ...)"),
    };

    let mut perms: Vec<String> = Vec::new();
    let mut has_perms = false;
    let mut cap_bytes: Option<usize> = None;
    let mut has_mem = false;
    let mut data_segs: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut globals: Vec<(Option<String>, u8, bool, i64)> = Vec::new();
    let mut funcs: Vec<FnAst> = Vec::new();

    for node in &items[1..] {
        let sub = match node {
            Node::List(s) => s,
            _ => return Err("expected top-level declaration in (module ...)"),
        };
        let tag = match sub.first() {
            Some(Node::Atom(a)) => a.as_str(),
            _ => return Err("missing section tag"),
        };
        match tag {
            "perm" | "permissions" => {
                has_perms = true;
                for item in &sub[1..] {
                    let pname = match item {
                        Node::Atom(a) => a.clone(),
                        Node::Str(b) => String::from(core::str::from_utf8(b).map_err(|_| "bad perm utf-8")?),
                        _ => return Err("bad perm entry"),
                    };
                    if !perms.contains(&pname) {
                        perms.push(pname);
                    }
                }
            }
            "cap" | "memory_cap" => {
                let n = match sub.get(1) {
                    Some(Node::Atom(a)) => parse_int64(a)?,
                    _ => return Err("(cap N) requires KiB integer"),
                };
                if n < 4 || n > 64 || (n % 4) != 0 {
                    return Err("cap must be 4..=64 KiB (step 4)");
                }
                cap_bytes = Some((n as usize) * 1024);
            }
            "memory" => {
                has_mem = true;
            }
            "data" => {
                has_mem = true;
                let off = match sub.get(1) {
                    Some(Node::Atom(a)) => parse_int64(a)? as u32,
                    Some(Node::List(expr)) if matches!(expr.first(), Some(Node::Atom(k)) if k == "i32.const") => {
                        parse_int64(match expr.get(1) {
                            Some(Node::Atom(v)) => v,
                            _ => return Err("bad data offset"),
                        })? as u32
                    }
                    _ => return Err("bad (data ...) offset"),
                };
                let bytes = match sub.get(2) {
                    Some(Node::Str(v)) => v.clone(),
                    _ => return Err("bad (data ...) bytes"),
                };
                data_segs.push((off, bytes));
            }
            "global" => {
                let mut gname = None;
                let mut j = 1usize;
                if let Some(Node::Atom(a)) = sub.get(j) {
                    if a.starts_with('$') {
                        gname = Some(a.clone());
                        j += 1;
                    }
                }
                let (vt, mut_flag) = match sub.get(j) {
                    Some(Node::Atom(t)) => {
                        j += 1;
                        (parse_valtype(t)?, false)
                    }
                    Some(Node::List(m)) if matches!(m.first(), Some(Node::Atom(a)) if a == "mut") => {
                        j += 1;
                        let ts = match m.get(1) {
                            Some(Node::Atom(a)) => parse_valtype(a)?,
                            _ => return Err("bad mutable global type"),
                        };
                        (ts, true)
                    }
                    _ => return Err("bad global type"),
                };
                let init = match sub.get(j) {
                    Some(Node::List(expr)) => match expr.get(1) {
                        Some(Node::Atom(v)) => parse_int64(v)?,
                        _ => return Err("bad global init"),
                    },
                    Some(Node::Atom(v)) => parse_int64(v)?,
                    _ => return Err("missing global init"),
                };
                globals.push((gname, vt, mut_flag, init));
            }
            "fn" | "func" => funcs.push(parse_fn(sub)?),
            _ => return Err("unknown top-level form"),
        }
    }

    if funcs.is_empty() {
        return Err("module has no functions");
    }

    let mut hosts: Vec<HostDef> = Vec::new();
    for f in &funcs {
        scan_host_refs(&f.body, &mut hosts);
    }

    let fn_names: Vec<Option<String>> = funcs.iter().map(|f| f.name.clone()).collect();
    let mut sigs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut intern_sig = |p: &[u8], r: &[u8]| -> usize {
        if let Some(pos) = sigs.iter().position(|s| s.0 == p && s.1 == r) {
            return pos;
        }
        let pos = sigs.len();
        sigs.push((p.to_vec(), r.to_vec()));
        pos
    };

    let mut import_type_idxs = Vec::new();
    for h in &hosts {
        import_type_idxs.push(intern_sig(h.params, h.results));
    }
    let mut func_type_idxs = Vec::new();
    for f in &funcs {
        let ps: Vec<u8> = f.params.iter().map(|p| p.1).collect();
        func_type_idxs.push(intern_sig(&ps, &f.results));
    }

    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

    // Section 1: Type
    let mut sec1 = Vec::new();
    push_uleb(&mut sec1, sigs.len() as u32);
    for (ps, rs) in &sigs {
        sec1.push(0x60);
        push_uleb(&mut sec1, ps.len() as u32);
        sec1.extend_from_slice(ps);
        push_uleb(&mut sec1, rs.len() as u32);
        sec1.extend_from_slice(rs);
    }
    push_section(&mut wasm, 1, &sec1);

    // Section 2: Import (module "afri")
    if !hosts.is_empty() {
        let mut sec2 = Vec::new();
        push_uleb(&mut sec2, hosts.len() as u32);
        for (h, ti) in hosts.iter().zip(import_type_idxs.iter()) {
            push_uleb(&mut sec2, 4);
            sec2.extend_from_slice(b"afri");
            push_uleb(&mut sec2, h.name.len() as u32);
            sec2.extend_from_slice(h.name.as_bytes());
            sec2.push(0x00);
            push_uleb(&mut sec2, *ti as u32);
        }
        push_section(&mut wasm, 2, &sec2);
    }

    // Section 3: Function
    let mut sec3 = Vec::new();
    push_uleb(&mut sec3, func_type_idxs.len() as u32);
    for ti in &func_type_idxs {
        push_uleb(&mut sec3, *ti as u32);
    }
    push_section(&mut wasm, 3, &sec3);

    // Section 5: Memory
    if has_mem {
        let sec5 = [1u8, 0x00, 0x01];
        push_section(&mut wasm, 5, &sec5);
    }

    // Section 6: Global
    if !globals.is_empty() {
        let mut sec6 = Vec::new();
        push_uleb(&mut sec6, globals.len() as u32);
        for (_, vt, mut_flag, init) in &globals {
            sec6.push(*vt);
            sec6.push(u8::from(*mut_flag));
            if *vt == 0x7E {
                sec6.push(0x42);
                push_sleb64(&mut sec6, *init);
            } else {
                sec6.push(0x41);
                push_sleb64(&mut sec6, i64::from(*init as i32));
            }
            sec6.push(0x0B);
        }
        push_section(&mut wasm, 6, &sec6);
    }

    // Section 7: Export
    let mut exports: Vec<(String, u32)> = Vec::new();
    for (i, f) in funcs.iter().enumerate() {
        if let Some(ex) = &f.export {
            exports.push((ex.clone(), (hosts.len() + i) as u32));
        }
    }
    if exports.is_empty() && funcs.len() == 1 {
        exports.push((String::from("run"), hosts.len() as u32));
    }
    if !exports.iter().any(|e| e.0 == "run") {
        return Err("module has no 'run' function");
    }
    let mut sec7 = Vec::new();
    push_uleb(&mut sec7, exports.len() as u32);
    for (nm, idx) in &exports {
        push_uleb(&mut sec7, nm.len() as u32);
        sec7.extend_from_slice(nm.as_bytes());
        sec7.push(0x00);
        push_uleb(&mut sec7, *idx);
    }
    push_section(&mut wasm, 7, &sec7);

    // Section 10: Code
    let mut sec10 = Vec::new();
    push_uleb(&mut sec10, funcs.len() as u32);
    for f in &funcs {
        let mut body = Vec::new();
        push_uleb(&mut body, f.locals.len() as u32);
        for &(_, vt) in &f.locals {
            body.push(1);
            body.push(vt);
        }
        let mut ctrls = Vec::new();
        emit_nodes(&f.body, f, &hosts, &fn_names, &globals, &mut ctrls, &mut body)?;
        if !ctrls.is_empty() {
            return Err("unclosed block/loop/if in function");
        }
        body.push(0x0B);
        push_uleb(&mut sec10, body.len() as u32);
        sec10.extend_from_slice(&body);
    }
    push_section(&mut wasm, 10, &sec10);

    // Section 11: Data
    if !data_segs.is_empty() {
        let mut sec11 = Vec::new();
        push_uleb(&mut sec11, data_segs.len() as u32);
        for (off, bytes) in &data_segs {
            sec11.push(0x00);
            sec11.push(0x41);
            push_sleb64(&mut sec11, i64::from(*off as i32));
            sec11.push(0x0B);
            push_uleb(&mut sec11, bytes.len() as u32);
            sec11.extend_from_slice(bytes);
        }
        push_section(&mut wasm, 11, &sec11);
    }

    // Custom section: afri.permissions
    if has_perms {
        let mut sec0 = Vec::new();
        push_uleb(&mut sec0, 16);
        sec0.extend_from_slice(b"afri.permissions");
        push_uleb(&mut sec0, perms.len() as u32);
        for p in &perms {
            push_uleb(&mut sec0, p.len() as u32);
            sec0.extend_from_slice(p.as_bytes());
        }
        push_section(&mut wasm, 0, &sec0);
    }

    // Custom section: afri.memory
    if let Some(cap) = cap_bytes {
        let mut sec0 = Vec::new();
        push_uleb(&mut sec0, 11);
        sec0.extend_from_slice(b"afri.memory");
        push_uleb(&mut sec0, cap as u32);
        push_section(&mut wasm, 0, &sec0);
    }

    super::check::validate(&wasm).map_err(|f| f.why.what)?;
    Ok(wasm)
}
