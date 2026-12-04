//! Dira W18-B3 bounded, zero-unsafe JavaScript and DOM micro-engine.
//!
//! Pure `#![no_std]` + `alloc` code (`#![forbid(unsafe_code)]`, zero writable statics):
//! - Fuel-bounded (`MAX_STEPS = 8192`) and depth-bounded (`MAX_DEPTH = 16`).
//! - Supports `var`/`let`/`const`, `function`, `if`/`else`, `while`/`for`, `return`,
//!   arrays, arithmetic/logic operators, string concatenation, and DOM updates:
//!   `document.getElementById`, `document.querySelector`, `document.title`,
//!   `document.write`, `console.log`, and `.textContent`/`.innerText`/`.innerHTML`/
//!   `.className`/`.value`/`.style.{display,color,background,backgroundColor}`/`.setAttribute`.
#![forbid(unsafe_code)]
#![allow(dead_code)]

extern crate alloc;

use alloc::vec::Vec;

pub const MAX_STEPS: usize = 8192;
pub const MAX_DEPTH: usize = 16;
pub const MAX_OUT_HTML: usize = 256 * 1024;
const MAX_VARS: usize = 64;
const MAX_FUNCS: usize = 32;
const MAX_ARRAY: usize = 128;
const MAX_LOGS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Val {
    Undefined,
    Null,
    Bool(bool),
    Int(i64),
    Str(Vec<u8>),
    Array(Vec<Val>),
    Obj(Vec<(Vec<u8>, Val)>),
    Elem(Vec<u8>), // Selector/id lookup handle normalized to unique marker or id
}

impl Val {
    fn to_bool(&self) -> bool {
        match self {
            Val::Undefined | Val::Null => false,
            Val::Bool(b) => *b,
            Val::Int(n) => *n != 0,
            Val::Str(s) => !s.is_empty(),
            Val::Array(_) | Val::Obj(_) | Val::Elem(_) => true,
        }
    }

    fn to_int(&self) -> i64 {
        match self {
            Val::Undefined | Val::Null => 0,
            Val::Bool(b) => if *b { 1 } else { 0 },
            Val::Int(n) => *n,
            Val::Str(s) => parse_i64_bytes(s).unwrap_or(0),
            Val::Array(_) | Val::Obj(_) | Val::Elem(_) => 0,
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        match self {
            Val::Undefined => b"undefined".to_vec(),
            Val::Null => b"null".to_vec(),
            Val::Bool(true) => b"true".to_vec(),
            Val::Bool(false) => b"false".to_vec(),
            Val::Int(n) => fmt_i64(*n),
            Val::Str(s) => s.clone(),
            Val::Array(a) => {
                let mut out = Vec::new();
                for (i, item) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(&item.to_bytes());
                    if out.len() > 4096 {
                        break;
                    }
                }
                out
            }
            Val::Obj(_) => b"[object Object]".to_vec(),
            Val::Elem(_) => b"[object Element]".to_vec(),
        }
    }
}

#[derive(Clone)]
struct VarEntry {
    name: Vec<u8>,
    val: Val,
}

#[derive(Clone)]
struct FuncEntry {
    name: Vec<u8>,
    params: Vec<Vec<u8>>,
    body_start: usize, // token index after '{'
    body_end: usize,   // matching '}'
    tokens: Vec<Tok>,
}

pub struct JsRuntime {
    vars: Vec<VarEntry>,
    funcs: Vec<FuncEntry>,
    pub logs: Vec<Vec<u8>>,
    pub steps_used: usize,
    pub fuel_exhausted: bool,
}

impl JsRuntime {
    pub fn new() -> Self {
        Self {
            vars: Vec::new(),
            funcs: Vec::new(),
            logs: Vec::new(),
            steps_used: 0,
            fuel_exhausted: false,
        }
    }

    pub fn reset(&mut self) {
        self.vars.clear();
        self.funcs.clear();
        self.logs.clear();
        self.steps_used = 0;
        self.fuel_exhausted = false;
    }

    fn get_var(&self, name: &[u8]) -> Option<Val> {
        for v in self.vars.iter().rev() {
            if v.name == name {
                return Some(v.val.clone());
            }
        }
        None
    }

    fn set_var(&mut self, name: &[u8], val: Val) {
        for v in self.vars.iter_mut().rev() {
            if v.name == name {
                v.val = val;
                return;
            }
        }
        if self.vars.len() < MAX_VARS {
            self.vars.push(VarEntry { name: name.to_vec(), val });
        }
    }

    fn log_line(&mut self, line: Vec<u8>) {
        if self.logs.len() < MAX_LOGS {
            self.logs.push(line);
        }
    }
}

pub struct JsResult {
    pub html: Vec<u8>,
    pub title: Option<Vec<u8>>,
    pub logs: Vec<Vec<u8>>,
    pub steps_used: usize,
    pub fuel_exhausted: bool,
    pub changed: bool,
}

/// Fast pre-check so script-free pages do zero heap allocation.
pub fn has_script_tag(html: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 7 < html.len() {
        if html[i] == b'<' && eq_ic(&html[i + 1..i + 7], b"script") {
            let next = html[i + 7];
            if next == b'>' || next.is_ascii_whitespace() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Collect up to 2 external `<script src="...">` URLs in document order.
pub fn collect_script_srcs(html: &[u8]) -> Vec<Vec<u8>> {
    let mut srcs = Vec::new();
    let mut i = 0usize;
    let n = html.len().min(MAX_OUT_HTML);
    while i < n && srcs.len() < 2 {
        if html[i] == b'<' {
            if let Some(next) = skip_comment(html, i) {
                i = next;
                continue;
            }
            if let Some(gt) = find_byte(html, i + 1, b'>') {
                let inside = trim_ascii(&html[i + 1..gt]);
                let tname = first_word(inside);
                if eq_ic(tname, b"script") {
                    if let Some((vs, ve)) = find_attr_span(inside, b"src") {
                        let s = trim_ascii(&inside[vs..ve]);
                        if !s.is_empty() && !s.starts_with(b"data:") && !s.starts_with(b"javascript:") {
                            srcs.push(s.to_vec());
                        }
                    }
                    if inside.last() != Some(&b'/') {
                        if let Some((_, after)) = find_close_tag(html, gt + 1, b"script") {
                            i = after;
                            continue;
                        }
                    }
                }
                i = gt + 1;
                continue;
            }
        }
        i += 1;
    }
    srcs
}

/// Execute all inline `<script>...</script>` blocks in document order against a mutable DOM HTML buffer.
pub fn run_page_scripts(html: &[u8], rt: &mut JsRuntime) -> JsResult {
    run_page_scripts_with_external(html, &[], rt)
}

/// Execute fetched external script bodies followed by inline `<script>...</script>` blocks cleanly.
pub fn run_page_scripts_with_external(html: &[u8], external: &[&[u8]], rt: &mut JsRuntime) -> JsResult {
    rt.reset();
    if external.is_empty() && !has_script_tag(html) {
        return JsResult {
            html: Vec::new(),
            title: None,
            logs: Vec::new(),
            steps_used: 0,
            fuel_exhausted: false,
            changed: false,
        };
    }

    let take = html.len().min(MAX_OUT_HTML);
    let mut dom = Vec::with_capacity(take);
    dom.extend_from_slice(&html[..take]);
    let mut title_out: Option<Vec<u8>> = None;
    let mut changed = false;

    let mut scripts = Vec::new();
    for ext in external.iter().take(4) {
        if !ext.is_empty() {
            scripts.push(ext.to_vec());
        }
    }
    let mut i = 0usize;
    while i < take && scripts.len() < 16 {
        if html[i] == b'<' {
            if let Some(next) = skip_comment(html, i) {
                i = next;
                continue;
            }
            if let Some(gt) = find_byte(html, i + 1, b'>') {
                let inside = trim_ascii(&html[i + 1..gt]);
                let tname = first_word(inside);
                if eq_ic(tname, b"script") && inside.last() != Some(&b'/') {
                    let s0 = gt + 1;
                    if let Some((e, after)) = find_close_tag(html, s0, b"script") {
                        let body = &html[s0..e];
                        if !trim_ascii(body).is_empty() {
                            scripts.push(body.to_vec());
                        }
                        i = after;
                        continue;
                    }
                    let body = &html[s0..take];
                    if !trim_ascii(body).is_empty() {
                        scripts.push(body.to_vec());
                    }
                    break;
                }
                i = gt + 1;
                continue;
            }
        }
        i += 1;
    }

    let mut doc_changed = false;
    for sc in scripts {
        if rt.fuel_exhausted {
            break;
        }
        exec_snippet(&sc, &mut dom, &mut title_out, &mut doc_changed, rt);
    }
    if doc_changed {
        changed = true;
    }

    JsResult {
        html: if changed { dom } else { Vec::new() },
        title: title_out,
        logs: rt.logs.clone(),
        steps_used: rt.steps_used,
        fuel_exhausted: rt.fuel_exhausted,
        changed,
    }
}

/// Execute an inline `onclick="..."` handler against the current HTML DOM buffer.
pub fn run_onclick(html: &[u8], snippet: &[u8], rt: &mut JsRuntime) -> JsResult {
    rt.steps_used = 0;
    rt.fuel_exhausted = false;
    let take = html.len().min(MAX_OUT_HTML);
    let mut dom = Vec::with_capacity(take);
    dom.extend_from_slice(&html[..take]);
    let mut title_out: Option<Vec<u8>> = None;
    let mut changed = false;

    exec_snippet(snippet, &mut dom, &mut title_out, &mut changed, rt);

    JsResult {
        html: if changed { dom } else { Vec::new() },
        title: title_out,
        logs: rt.logs.clone(),
        steps_used: rt.steps_used,
        fuel_exhausted: rt.fuel_exhausted,
        changed,
    }
}

fn exec_snippet(
    src: &[u8],
    dom: &mut Vec<u8>,
    title_out: &mut Option<Vec<u8>>,
    dom_changed: &mut bool,
    rt: &mut JsRuntime,
) {
    let toks = lex(src);
    if toks.is_empty() {
        return;
    }
    let mut exec = Exec {
        toks: &toks,
        pos: 0,
        depth: 0,
        dom,
        title_out,
        dom_changed,
        rt,
        ret_val: None,
    };
    while exec.pos < exec.toks.len() && !exec.rt.fuel_exhausted && exec.ret_val.is_none() {
        exec.exec_stmt();
    }
}

// =========================================================================
// Lexer
// =========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Ident(Vec<u8>),
    Int(i64),
    Str(Vec<u8>),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBrack,
    RBrack,
    Semi,
    Comma,
    Dot,
    Colon,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Eq,
    PlusEq,
    MinusEq,
    EqEq,
    EqEqEq,
    BangEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,
    Bang,
    AndAnd,
    OrOr,
}

fn lex(src: &[u8]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let n = src.len().min(32 * 1024);
    while i < n && out.len() < 4096 {
        let b = src[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < n {
            if src[i + 1] == b'/' {
                i += 2;
                while i < n && src[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if src[i + 1] == b'*' {
                i += 2;
                while i + 1 < n && !(src[i] == b'*' && src[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(n);
                continue;
            }
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            let q = b;
            i += 1;
            let mut s = Vec::new();
            while i < n && src[i] != q {
                if src[i] == b'\\' && i + 1 < n {
                    i += 1;
                    let esc = match src[i] {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        other => other,
                    };
                    if s.len() < 4096 {
                        s.push(esc);
                    }
                    i += 1;
                } else {
                    if s.len() < 4096 {
                        s.push(src[i]);
                    }
                    i += 1;
                }
            }
            if i < n {
                i += 1;
            }
            out.push(Tok::Str(s));
            continue;
        }
        if b.is_ascii_digit() {
            let s = i;
            while i < n && src[i].is_ascii_digit() {
                i += 1;
            }
            if i < n && src[i] == b'.' {
                i += 1;
                while i < n && src[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num = parse_i64_bytes(&src[s..i]).unwrap_or(0);
            out.push(Tok::Int(num));
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let s = i;
            while i < n && (src[i].is_ascii_alphanumeric() || src[i] == b'_' || src[i] == b'$') {
                i += 1;
            }
            out.push(Tok::Ident(src[s..i].to_vec()));
            continue;
        }
        let two = if i + 1 < n { [b, src[i + 1]] } else { [b, 0] };
        let three = if i + 2 < n { [b, src[i + 1], src[i + 2]] } else { [b, 0, 0] };
        if &three == b"===" {
            out.push(Tok::EqEqEq);
            i += 3;
        } else if &three == b"!==" {
            out.push(Tok::BangEqEq);
            i += 3;
        } else if &two == b"++" {
            out.push(Tok::PlusPlus);
            i += 2;
        } else if &two == b"--" {
            out.push(Tok::MinusMinus);
            i += 2;
        } else if &two == b"+=" {
            out.push(Tok::PlusEq);
            i += 2;
        } else if &two == b"-=" {
            out.push(Tok::MinusEq);
            i += 2;
        } else if &two == b"==" {
            out.push(Tok::EqEq);
            i += 2;
        } else if &two == b"!=" {
            out.push(Tok::BangEq);
            i += 2;
        } else if &two == b"<=" {
            out.push(Tok::Le);
            i += 2;
        } else if &two == b">=" {
            out.push(Tok::Ge);
            i += 2;
        } else if &two == b"&&" {
            out.push(Tok::AndAnd);
            i += 2;
        } else if &two == b"||" {
            out.push(Tok::OrOr);
            i += 2;
        } else {
            let t = match b {
                b'(' => Some(Tok::LParen),
                b')' => Some(Tok::RParen),
                b'{' => Some(Tok::LBrace),
                b'}' => Some(Tok::RBrace),
                b'[' => Some(Tok::LBrack),
                b']' => Some(Tok::RBrack),
                b';' => Some(Tok::Semi),
                b',' => Some(Tok::Comma),
                b'.' => Some(Tok::Dot),
                b':' => Some(Tok::Colon),
                b'?' => Some(Tok::Question),
                b'+' => Some(Tok::Plus),
                b'-' => Some(Tok::Minus),
                b'*' => Some(Tok::Star),
                b'/' => Some(Tok::Slash),
                b'%' => Some(Tok::Percent),
                b'=' => Some(Tok::Eq),
                b'<' => Some(Tok::Lt),
                b'>' => Some(Tok::Gt),
                b'!' => Some(Tok::Bang),
                _ => None,
            };
            if let Some(tok) = t {
                out.push(tok);
            }
            i += 1;
        }
    }
    out
}

// =========================================================================
// Evaluator & Statement Interpreter
// =========================================================================

struct Exec<'a> {
    toks: &'a [Tok],
    pos: usize,
    depth: usize,
    dom: &'a mut Vec<u8>,
    title_out: &'a mut Option<Vec<u8>>,
    dom_changed: &'a mut bool,
    rt: &'a mut JsRuntime,
    ret_val: Option<Val>,
}

impl<'a> Exec<'a> {
    fn tick(&mut self) -> bool {
        if self.rt.fuel_exhausted || self.rt.steps_used >= MAX_STEPS {
            self.rt.fuel_exhausted = true;
            return false;
        }
        self.rt.steps_used += 1;
        true
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn at_ident(&self, kw: &[u8]) -> bool {
        matches!(self.peek(), Some(Tok::Ident(s)) if s.as_slice() == kw)
    }

    fn consume(&mut self, want: &Tok) -> bool {
        if self.peek() == Some(want) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_semi(&mut self) {
        while self.consume(&Tok::Semi) {}
    }

    fn exec_stmt(&mut self) {
        if !self.tick() || self.depth >= MAX_DEPTH || self.ret_val.is_some() {
            return;
        }
        self.skip_semi();
        let Some(t) = self.peek().cloned() else {
            return;
        };
        match t {
            Tok::LBrace => self.exec_block(),
            Tok::RBrace => {
                self.pos += 1;
            }
            Tok::Ident(ref kw) if kw == b"var" || kw == b"let" || kw == b"const" => {
                self.pos += 1;
                loop {
                    if let Some(Tok::Ident(name)) = self.peek().cloned() {
                        self.pos += 1;
                        let v = if self.consume(&Tok::Eq) {
                            self.eval_expr()
                        } else {
                            Val::Undefined
                        };
                        self.rt.set_var(&name, v);
                    }
                    if !self.consume(&Tok::Comma) {
                        break;
                    }
                }
                self.skip_semi();
            }
            Tok::Ident(ref kw) if kw == b"function" => self.parse_func_decl(),
            Tok::Ident(ref kw) if kw == b"return" => {
                self.pos += 1;
                let val = if matches!(self.peek(), None | Some(Tok::Semi) | Some(Tok::RBrace)) {
                    Val::Undefined
                } else {
                    self.eval_expr()
                };
                self.ret_val = Some(val);
                self.skip_semi();
            }
            Tok::Ident(ref kw) if kw == b"if" => self.exec_if(),
            Tok::Ident(ref kw) if kw == b"while" => self.exec_while(),
            Tok::Ident(ref kw) if kw == b"for" => self.exec_for(),
            _ => {
                let _ = self.eval_expr();
                self.skip_semi();
            }
        }
    }

    fn exec_block(&mut self) {
        if !self.consume(&Tok::LBrace) || self.depth >= MAX_DEPTH {
            return;
        }
        self.depth += 1;
        while self.pos < self.toks.len()
            && self.peek() != Some(&Tok::RBrace)
            && !self.rt.fuel_exhausted
            && self.ret_val.is_none()
        {
            let before = self.pos;
            self.exec_stmt();
            if self.pos == before {
                self.pos += 1;
            }
        }
        let _ = self.consume(&Tok::RBrace);
        self.depth -= 1;
    }

    fn skip_stmt_or_block(&mut self) {
        if self.peek() == Some(&Tok::LBrace) {
            self.pos += 1;
            let mut d = 1usize;
            while self.pos < self.toks.len() && d > 0 {
                match self.toks[self.pos] {
                    Tok::LBrace => d += 1,
                    Tok::RBrace => d -= 1,
                    _ => {}
                }
                self.pos += 1;
            }
        } else {
            let mut p = 0usize;
            while self.pos < self.toks.len() {
                match self.toks[self.pos] {
                    Tok::LParen => p += 1,
                    Tok::RParen => p = p.saturating_sub(1),
                    Tok::Semi if p == 0 => {
                        self.pos += 1;
                        break;
                    }
                    Tok::RBrace if p == 0 => break,
                    Tok::LBrace if p == 0 => {
                        self.skip_stmt_or_block();
                        break;
                    }
                    _ => {}
                }
                self.pos += 1;
            }
        }
    }

    fn exec_if(&mut self) {
        self.pos += 1; // "if"
        let _ = self.consume(&Tok::LParen);
        let cond = self.eval_expr().to_bool();
        let _ = self.consume(&Tok::RParen);
        if cond {
            self.depth += 1;
            self.exec_stmt();
            self.depth -= 1;
            if self.at_ident(b"else") {
                self.pos += 1;
                self.skip_stmt_or_block();
            }
        } else {
            self.skip_stmt_or_block();
            if self.at_ident(b"else") {
                self.pos += 1;
                self.depth += 1;
                self.exec_stmt();
                self.depth -= 1;
            }
        }
    }

    fn exec_while(&mut self) {
        self.pos += 1; // "while"
        let _ = self.consume(&Tok::LParen);
        let cond_start = self.pos;
        let mut p = 1usize;
        while self.pos < self.toks.len() && p > 0 {
            if self.toks[self.pos] == Tok::LParen { p += 1; }
            if self.toks[self.pos] == Tok::RParen { p -= 1; }
            self.pos += 1;
        }
        let body_start = self.pos;
        self.skip_stmt_or_block();
        let after_loop = self.pos;

        self.depth += 1;
        while self.tick() && !self.rt.fuel_exhausted && self.ret_val.is_none() {
            self.pos = cond_start;
            let cond = self.eval_expr().to_bool();
            if !cond {
                break;
            }
            self.pos = body_start;
            self.exec_stmt();
        }
        self.depth -= 1;
        self.pos = after_loop;
    }

    fn exec_for(&mut self) {
        self.pos += 1; // "for"
        let _ = self.consume(&Tok::LParen);
        // Header spans inside (...)
        if !self.consume(&Tok::Semi) {
            self.exec_stmt();
        }
        let cond_start = self.pos;
        while self.pos < self.toks.len() && self.toks[self.pos] != Tok::Semi {
            self.pos += 1;
        }
        let cond_end = self.pos;
        let _ = self.consume(&Tok::Semi);
        let step_start = self.pos;
        let mut p = 1usize;
        while self.pos < self.toks.len() && p > 0 {
            if self.toks[self.pos] == Tok::LParen { p += 1; }
            if self.toks[self.pos] == Tok::RParen {
                p -= 1;
                if p == 0 {
                    break;
                }
            }
            self.pos += 1;
        }
        let step_end = self.pos;
        let _ = self.consume(&Tok::RParen);
        let body_start = self.pos;
        self.skip_stmt_or_block();
        let after_loop = self.pos;

        self.depth += 1;
        while self.tick() && !self.rt.fuel_exhausted && self.ret_val.is_none() {
            let ok = if cond_start < cond_end {
                self.pos = cond_start;
                self.eval_expr().to_bool()
            } else {
                true
            };
            if !ok {
                break;
            }
            self.pos = body_start;
            self.exec_stmt();
            if self.rt.fuel_exhausted || self.ret_val.is_some() {
                break;
            }
            if step_start < step_end {
                self.pos = step_start;
                let _ = self.eval_expr();
            }
        }
        self.depth -= 1;
        self.pos = after_loop;
    }

    fn parse_func_decl(&mut self) {
        self.pos += 1; // "function"
        let Some(Tok::Ident(name)) = self.peek().cloned() else {
            return;
        };
        self.pos += 1;
        let mut params = Vec::new();
        if self.consume(&Tok::LParen) {
            while let Some(tok) = self.peek().cloned() {
                if tok == Tok::RParen {
                    self.pos += 1;
                    break;
                }
                if let Tok::Ident(pn) = tok {
                    params.push(pn);
                }
                self.pos += 1;
                let _ = self.consume(&Tok::Comma);
            }
        }
        if !self.consume(&Tok::LBrace) {
            return;
        }
        let body_start = self.pos;
        let mut d = 1usize;
        while self.pos < self.toks.len() && d > 0 {
            match self.toks[self.pos] {
                Tok::LBrace => d += 1,
                Tok::RBrace => {
                    d -= 1;
                    if d == 0 {
                        break;
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        let body_end = self.pos;
        let _ = self.consume(&Tok::RBrace);
        let entry = FuncEntry {
            name: name.clone(),
            params,
            body_start: 0,
            body_end: body_end - body_start,
            tokens: self.toks[body_start..body_end].to_vec(),
        };
        for f in &mut self.rt.funcs {
            if f.name == name {
                *f = entry;
                return;
            }
        }
        if self.rt.funcs.len() < MAX_FUNCS {
            self.rt.funcs.push(entry);
        }
    }

    fn eval_expr(&mut self) -> Val {
        if self.depth >= MAX_DEPTH || self.rt.fuel_exhausted {
            return Val::Undefined;
        }
        self.eval_assign()
    }

    fn eval_assign(&mut self) -> Val {
        // Look ahead for simple lvalue assignment: `ident = ...`, `obj.prop = ...`, `obj.style.prop = ...`
        let saved = self.pos;
        if let Some(lval) = self.try_parse_lvalue() {
            match self.peek().cloned() {
                Some(Tok::Eq) => {
                    self.pos += 1;
                    let v = self.eval_assign();
                    self.write_lvalue(&lval, v.clone());
                    return v;
                }
                Some(Tok::PlusEq) => {
                    self.pos += 1;
                    let rhs = self.eval_assign();
                    let cur = self.read_lvalue(&lval);
                    let res = add_vals(cur, rhs);
                    self.write_lvalue(&lval, res.clone());
                    return res;
                }
                Some(Tok::MinusEq) => {
                    self.pos += 1;
                    let rhs = self.eval_assign();
                    let cur = self.read_lvalue(&lval);
                    let res = Val::Int(cur.to_int().wrapping_sub(rhs.to_int()));
                    self.write_lvalue(&lval, res.clone());
                    return res;
                }
                _ => {
                    self.pos = saved;
                }
            }
        } else {
            self.pos = saved;
        }

        let cond = self.eval_or();
        if self.consume(&Tok::Question) {
            let a = self.eval_assign();
            let _ = self.consume(&Tok::Colon);
            let b = self.eval_assign();
            if cond.to_bool() { a } else { b }
        } else {
            cond
        }
    }

    fn eval_or(&mut self) -> Val {
        let mut lhs = self.eval_and();
        while self.consume(&Tok::OrOr) {
            let rhs = self.eval_and();
            lhs = Val::Bool(lhs.to_bool() || rhs.to_bool());
        }
        lhs
    }

    fn eval_and(&mut self) -> Val {
        let mut lhs = self.eval_eq();
        while self.consume(&Tok::AndAnd) {
            let rhs = self.eval_eq();
            lhs = Val::Bool(lhs.to_bool() && rhs.to_bool());
        }
        lhs
    }

    fn eval_eq(&mut self) -> Val {
        let mut lhs = self.eval_cmp();
        loop {
            match self.peek() {
                Some(Tok::EqEq | Tok::EqEqEq) => {
                    self.pos += 1;
                    let rhs = self.eval_cmp();
                    lhs = Val::Bool(vals_eq(&lhs, &rhs));
                }
                Some(Tok::BangEq | Tok::BangEqEq) => {
                    self.pos += 1;
                    let rhs = self.eval_cmp();
                    lhs = Val::Bool(!vals_eq(&lhs, &rhs));
                }
                _ => break,
            }
        }
        lhs
    }

    fn eval_cmp(&mut self) -> Val {
        let mut lhs = self.eval_add();
        loop {
            match self.peek() {
                Some(Tok::Lt) => {
                    self.pos += 1;
                    let rhs = self.eval_add();
                    lhs = Val::Bool(lhs.to_int() < rhs.to_int());
                }
                Some(Tok::Le) => {
                    self.pos += 1;
                    let rhs = self.eval_add();
                    lhs = Val::Bool(lhs.to_int() <= rhs.to_int());
                }
                Some(Tok::Gt) => {
                    self.pos += 1;
                    let rhs = self.eval_add();
                    lhs = Val::Bool(lhs.to_int() > rhs.to_int());
                }
                Some(Tok::Ge) => {
                    self.pos += 1;
                    let rhs = self.eval_add();
                    lhs = Val::Bool(lhs.to_int() >= rhs.to_int());
                }
                _ => break,
            }
        }
        lhs
    }

    fn eval_add(&mut self) -> Val {
        let mut lhs = self.eval_mul();
        loop {
            match self.peek() {
                Some(Tok::Plus) => {
                    self.pos += 1;
                    let rhs = self.eval_mul();
                    lhs = add_vals(lhs, rhs);
                }
                Some(Tok::Minus) => {
                    self.pos += 1;
                    let rhs = self.eval_mul();
                    lhs = Val::Int(lhs.to_int().wrapping_sub(rhs.to_int()));
                }
                _ => break,
            }
        }
        lhs
    }

    fn eval_mul(&mut self) -> Val {
        let mut lhs = self.eval_unary();
        loop {
            match self.peek() {
                Some(Tok::Star) => {
                    self.pos += 1;
                    let rhs = self.eval_unary();
                    lhs = Val::Int(lhs.to_int().wrapping_mul(rhs.to_int()));
                }
                Some(Tok::Slash) => {
                    self.pos += 1;
                    let rhs = self.eval_unary().to_int();
                    lhs = Val::Int(if rhs == 0 { 0 } else { lhs.to_int().checked_div(rhs).unwrap_or(0) });
                }
                Some(Tok::Percent) => {
                    self.pos += 1;
                    let rhs = self.eval_unary().to_int();
                    lhs = Val::Int(if rhs == 0 { 0 } else { lhs.to_int().checked_rem(rhs).unwrap_or(0) });
                }
                _ => break,
            }
        }
        lhs
    }

    fn eval_unary(&mut self) -> Val {
        match self.peek().cloned() {
            Some(Tok::Bang) => {
                self.pos += 1;
                Val::Bool(!self.eval_unary().to_bool())
            }
            Some(Tok::Minus) => {
                self.pos += 1;
                Val::Int(self.eval_unary().to_int().wrapping_neg())
            }
            Some(Tok::PlusPlus) => {
                self.pos += 1;
                if let Some(Tok::Ident(name)) = self.peek().cloned() {
                    self.pos += 1;
                    let next = Val::Int(self.rt.get_var(&name).unwrap_or(Val::Int(0)).to_int().wrapping_add(1));
                    self.rt.set_var(&name, next.clone());
                    next
                } else {
                    Val::Int(0)
                }
            }
            Some(Tok::MinusMinus) => {
                self.pos += 1;
                if let Some(Tok::Ident(name)) = self.peek().cloned() {
                    self.pos += 1;
                    let next = Val::Int(self.rt.get_var(&name).unwrap_or(Val::Int(0)).to_int().wrapping_sub(1));
                    self.rt.set_var(&name, next.clone());
                    next
                } else {
                    Val::Int(0)
                }
            }
            Some(Tok::Ident(kw)) if kw == b"typeof" => {
                self.pos += 1;
                let v = self.eval_unary();
                let s = match v {
                    Val::Undefined => b"undefined".as_slice(),
                    Val::Null | Val::Array(_) | Val::Obj(_) | Val::Elem(_) => b"object".as_slice(),
                    Val::Bool(_) => b"boolean".as_slice(),
                    Val::Int(_) => b"number".as_slice(),
                    Val::Str(_) => b"string".as_slice(),
                };
                Val::Str(s.to_vec())
            }
            _ => self.eval_postfix(),
        }
    }

    fn eval_postfix(&mut self) -> Val {
        let root_var = match self.peek() {
            Some(Tok::Ident(n)) => Some(n.clone()),
            _ => None,
        };
        let mut val = self.eval_primary();
        let mut direct_var = root_var;
        loop {
            match self.peek().cloned() {
                Some(Tok::PlusPlus) => {
                    self.pos += 1;
                    if let Some(Tok::Ident(ref name)) = self.pos.checked_sub(2).and_then(|p| self.toks.get(p)).cloned() {
                        let old = val.to_int();
                        self.rt.set_var(name, Val::Int(old.wrapping_add(1)));
                        val = Val::Int(old);
                    }
                    direct_var = None;
                }
                Some(Tok::MinusMinus) => {
                    self.pos += 1;
                    if let Some(Tok::Ident(ref name)) = self.pos.checked_sub(2).and_then(|p| self.toks.get(p)).cloned() {
                        let old = val.to_int();
                        self.rt.set_var(name, Val::Int(old.wrapping_sub(1)));
                        val = Val::Int(old);
                    }
                    direct_var = None;
                }
                Some(Tok::Dot) => {
                    self.pos += 1;
                    let Some(Tok::Ident(prop)) = self.peek().cloned() else {
                        break;
                    };
                    self.pos += 1;
                    if self.consume(&Tok::LParen) {
                        let args = self.parse_args();
                        if prop == b"push" {
                            if let (Some(ref vname), Val::Array(mut arr)) = (&direct_var, val.clone()) {
                                for a in &args {
                                    if arr.len() < MAX_ARRAY {
                                        arr.push(a.clone());
                                    }
                                }
                                let nlen = arr.len() as i64;
                                self.rt.set_var(vname, Val::Array(arr));
                                val = Val::Int(nlen);
                                direct_var = None;
                                continue;
                            }
                        }
                        val = self.call_method(val, &prop, &args);
                    } else {
                        val = self.get_prop(val, &prop);
                    }
                    direct_var = None;
                }
                Some(Tok::LBrack) => {
                    self.pos += 1;
                    let idx = self.eval_expr();
                    let _ = self.consume(&Tok::RBrack);
                    val = match val {
                        Val::Array(arr) => {
                            let i = idx.to_int();
                            if i >= 0 && (i as usize) < arr.len() {
                                arr[i as usize].clone()
                            } else {
                                Val::Undefined
                            }
                        }
                        Val::Obj(entries) => {
                            let key = idx.to_bytes();
                            entries.into_iter().rev().find(|(k, _)| k == &key).map_or(Val::Undefined, |(_, v)| v)
                        }
                        Val::Str(s) => {
                            let i = idx.to_int();
                            if i >= 0 && (i as usize) < s.len() {
                                Val::Str(alloc::vec![s[i as usize]])
                            } else {
                                Val::Undefined
                            }
                        }
                        _ => Val::Undefined,
                    };
                    direct_var = None;
                }
                _ => break,
            }
        }
        val
    }

    fn eval_primary(&mut self) -> Val {
        let Some(t) = self.peek().cloned() else {
            return Val::Undefined;
        };
        match t {
            Tok::Int(n) => {
                self.pos += 1;
                Val::Int(n)
            }
            Tok::Str(s) => {
                self.pos += 1;
                Val::Str(s)
            }
            Tok::LParen => {
                self.pos += 1;
                let v = self.eval_expr();
                let _ = self.consume(&Tok::RParen);
                v
            }
            Tok::LBrack => {
                self.pos += 1;
                let mut arr = Vec::new();
                while self.pos < self.toks.len() && self.peek() != Some(&Tok::RBrack) {
                    let v = self.eval_expr();
                    if arr.len() < MAX_ARRAY {
                        arr.push(v);
                    }
                    if !self.consume(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.consume(&Tok::RBrack);
                Val::Array(arr)
            }
            Tok::LBrace => {
                self.pos += 1;
                let mut entries: Vec<(Vec<u8>, Val)> = Vec::new();
                while self.pos < self.toks.len() && self.peek() != Some(&Tok::RBrace) {
                    let key = match self.peek().cloned() {
                        Some(Tok::Ident(k)) | Some(Tok::Str(k)) => {
                            self.pos += 1;
                            k
                        }
                        _ => break,
                    };
                    if !self.consume(&Tok::Colon) {
                        break;
                    }
                    let v = self.eval_expr();
                    if entries.len() < 32 {
                        entries.push((key, v));
                    }
                    if !self.consume(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.consume(&Tok::RBrace);
                Val::Obj(entries)
            }
            Tok::Ident(name) => {
                self.pos += 1;
                if name == b"function" {
                    let mut params = Vec::new();
                    if self.consume(&Tok::LParen) {
                        while let Some(tok) = self.peek().cloned() {
                            if tok == Tok::RParen {
                                self.pos += 1;
                                break;
                            }
                            if let Tok::Ident(pn) = tok {
                                params.push(pn);
                            }
                            self.pos += 1;
                            let _ = self.consume(&Tok::Comma);
                        }
                    }
                    if self.consume(&Tok::LBrace) {
                        let body_start = self.pos;
                        let mut d = 1usize;
                        while self.pos < self.toks.len() && d > 0 {
                            match self.toks[self.pos] {
                                Tok::LBrace => d += 1,
                                Tok::RBrace => {
                                    d -= 1;
                                    if d == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            self.pos += 1;
                        }
                        let body_end = self.pos;
                        let _ = self.consume(&Tok::RBrace);
                        if self.rt.funcs.len() < MAX_FUNCS {
                            let mut anon = b"__fn".to_vec();
                            anon.extend_from_slice(&fmt_i64(self.rt.funcs.len() as i64));
                            self.rt.funcs.push(FuncEntry {
                                name: anon.clone(),
                                params,
                                body_start,
                                body_end,
                                tokens: self.toks.to_vec(),
                            });
                            let mut tag = b"__fn:".to_vec();
                            tag.extend_from_slice(&anon);
                            return Val::Str(tag);
                        }
                    }
                    return Val::Undefined;
                }
                match name.as_slice() {
                    b"true" => return Val::Bool(true),
                    b"false" => return Val::Bool(false),
                    b"null" => return Val::Null,
                    b"undefined" => return Val::Undefined,
                    b"document" => return Val::Str(b"__doc__".to_vec()),
                    b"console" => return Val::Str(b"__con__".to_vec()),
                    b"JSON" => return Val::Str(b"__json__".to_vec()),
                    b"Array" => return Val::Str(b"__arr__".to_vec()),
                    _ => {}
                }
                if self.consume(&Tok::LParen) {
                    let args = self.parse_args();
                    return self.call_fn(&name, &args);
                }
                if let Some(v) = self.rt.get_var(&name) {
                    v
                } else if self.rt.funcs.iter().any(|f| f.name == name) {
                    let mut tag = b"__fn:".to_vec();
                    tag.extend_from_slice(&name);
                    Val::Str(tag)
                } else {
                    Val::Undefined
                }
            }
            _ => {
                self.pos += 1;
                Val::Undefined
            }
        }
    }

    fn parse_args(&mut self) -> Vec<Val> {
        let mut args = Vec::new();
        while self.pos < self.toks.len() && self.peek() != Some(&Tok::RParen) {
            args.push(self.eval_expr());
            if !self.consume(&Tok::Comma) {
                break;
            }
        }
        let _ = self.consume(&Tok::RParen);
        args
    }

    fn call_fn(&mut self, name: &[u8], args: &[Val]) -> Val {
        if name == b"parseInt" {
            return Val::Int(args.first().map_or(0, |v| v.to_int()));
        }
        if name == b"String" {
            return Val::Str(args.first().map_or_else(Vec::new, |v| v.to_bytes()));
        }
        if name == b"Number" {
            return Val::Int(args.first().map_or(0, |v| v.to_int()));
        }
        if self.depth >= MAX_DEPTH || self.rt.fuel_exhausted {
            return Val::Undefined;
        }
        let found = self.rt.funcs.iter().find(|f| f.name == name).cloned();
        let Some(f) = found else {
            return Val::Undefined;
        };
        let saved_vars = self.rt.vars.clone();
        for (idx, p) in f.params.iter().enumerate() {
            let v = args.get(idx).cloned().unwrap_or(Val::Undefined);
            self.rt.set_var(p, v);
        }
        let sub_toks = &f.tokens[f.body_start..f.body_end];
        let mut sub = Exec {
            toks: sub_toks,
            pos: 0,
            depth: self.depth + 1,
            dom: self.dom,
            title_out: self.title_out,
            dom_changed: self.dom_changed,
            rt: self.rt,
            ret_val: None,
        };
        while sub.pos < sub.toks.len() && !sub.rt.fuel_exhausted && sub.ret_val.is_none() {
            sub.exec_stmt();
        }
        let ret = sub.ret_val.unwrap_or(Val::Undefined);
        // Preserve mutations to existing outer variables, restore only shadow/param vars
        for v in &mut self.rt.vars {
            if f.params.iter().any(|p| p == &v.name) {
                if let Some(old) = saved_vars.iter().rev().find(|sv| sv.name == v.name) {
                    v.val = old.val.clone();
                }
            }
        }
        ret
    }

    fn call_method(&mut self, recv: Val, method: &[u8], args: &[Val]) -> Val {
        if let Val::Str(ref tag) = recv {
            if tag == b"__doc__" {
                match method {
                    b"getElementById" => {
                        let id = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                        let mut sel = Vec::with_capacity(id.len() + 1);
                        sel.push(b'#');
                        sel.extend_from_slice(&id);
                        return if find_dom_elem(self.dom, &sel).is_some() {
                            Val::Elem(sel)
                        } else {
                            Val::Null
                        };
                    }
                    b"querySelector" => {
                        let sel = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                        return if find_dom_elem(self.dom, &sel).is_some() {
                            Val::Elem(sel)
                        } else {
                            Val::Null
                        };
                    }
                    b"write" => {
                        let mut chunk = Vec::new();
                        for a in args {
                            chunk.extend_from_slice(&a.to_bytes());
                        }
                        if !chunk.is_empty() && dom_append_write(self.dom, &chunk) {
                            *self.dom_changed = true;
                        }
                        return Val::Undefined;
                    }
                    _ => return Val::Undefined,
                }
            }
            if tag == b"__con__" && method == b"log" {
                let mut line = Vec::new();
                for (idx, a) in args.iter().enumerate() {
                    if idx > 0 {
                        line.push(b' ');
                    }
                    line.extend_from_slice(&a.to_bytes());
                }
                self.rt.log_line(line);
                return Val::Undefined;
            }
            if tag == b"__json__" && method == b"parse" {
                let raw = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                let mut ji = 0usize;
                return parse_json_val(&raw, &mut ji, 0).unwrap_or(Val::Null);
            }
            if tag == b"__arr__" && method == b"isArray" {
                return Val::Bool(matches!(args.first(), Some(Val::Array(_))));
            }
        }
        if let Val::Elem(ref sel) = recv {
            if let Some(elem_sel) = sel.strip_prefix(b"__cl:") {
                let cls = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                let cur = get_elem_attr(self.dom, elem_sel, b"class").unwrap_or_default();
                let has = !cls.is_empty() && cur.split(|b| b.is_ascii_whitespace()).any(|w| w == cls.as_slice());
                match method {
                    b"contains" => return Val::Bool(has),
                    b"add" => {
                        if !cls.is_empty() && !has {
                            let mut next = trim_ascii(&cur).to_vec();
                            if !next.is_empty() {
                                next.push(b' ');
                            }
                            next.extend_from_slice(&cls);
                            if set_elem_attr(self.dom, elem_sel, b"class", &next) {
                                *self.dom_changed = true;
                            }
                        }
                        return Val::Undefined;
                    }
                    b"remove" => {
                        if has {
                            let mut next = Vec::new();
                            for w in cur.split(|b| b.is_ascii_whitespace()) {
                                if !w.is_empty() && w != cls.as_slice() {
                                    if !next.is_empty() { next.push(b' '); }
                                    next.extend_from_slice(w);
                                }
                            }
                            if set_elem_attr(self.dom, elem_sel, b"class", &next) {
                                *self.dom_changed = true;
                            }
                        }
                        return Val::Undefined;
                    }
                    b"toggle" => {
                        let mut next = Vec::new();
                        if has {
                            for w in cur.split(|b| b.is_ascii_whitespace()) {
                                if !w.is_empty() && w != cls.as_slice() {
                                    if !next.is_empty() { next.push(b' '); }
                                    next.extend_from_slice(w);
                                }
                            }
                        } else {
                            next.extend_from_slice(trim_ascii(&cur));
                            if !next.is_empty() && !cls.is_empty() { next.push(b' '); }
                            next.extend_from_slice(&cls);
                        }
                        if set_elem_attr(self.dom, elem_sel, b"class", &next) {
                            *self.dom_changed = true;
                        }
                        return Val::Bool(!has);
                    }
                    _ => return Val::Undefined,
                }
            }
            match method {
                b"getAttribute" => {
                    let key = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                    return get_elem_attr(self.dom, sel, &key)
                        .map(Val::Str)
                        .unwrap_or(Val::Null);
                }
                b"setAttribute" => {
                    if args.len() >= 2 {
                        let k = args[0].to_bytes();
                        let v = args[1].to_bytes();
                        if set_elem_attr(self.dom, sel, &k, &v) {
                            *self.dom_changed = true;
                        }
                    }
                    return Val::Undefined;
                }
                b"addEventListener" => {
                    if args.len() >= 2 {
                        let evt = args[0].to_bytes();
                        if eq_ic(&evt, b"click") {
                            let h = args[1].to_bytes();
                            let code = if let Some(fname) = h.strip_prefix(b"__fn:") {
                                let mut c = fname.to_vec();
                                c.extend_from_slice(b"()");
                                c
                            } else {
                                h
                            };
                            if !code.is_empty() && set_elem_attr(self.dom, sel, b"onclick", &code) {
                                *self.dom_changed = true;
                            }
                        }
                    }
                    return Val::Undefined;
                }
                _ => {}
            }
        }
        if let Val::Str(ref s) = recv {
            match method {
                b"trim" => return Val::Str(trim_ascii(s).to_vec()),
                b"toLowerCase" => return Val::Str(s.iter().map(|b| b.to_ascii_lowercase()).collect()),
                b"toUpperCase" => return Val::Str(s.iter().map(|b| b.to_ascii_uppercase()).collect()),
                b"includes" => {
                    let sub = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                    let found = sub.is_empty() || s.windows(sub.len()).any(|w| w == sub.as_slice());
                    return Val::Bool(found);
                }
                b"indexOf" => {
                    let sub = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                    if sub.is_empty() {
                        return Val::Int(0);
                    }
                    return Val::Int(s.windows(sub.len()).position(|w| w == sub.as_slice()).map_or(-1, |i| i as i64));
                }
                b"slice" => {
                    let n = s.len() as i64;
                    let norm = |idx: i64| -> usize {
                        if idx < 0 { (n + idx).max(0).min(n) as usize } else { idx.min(n) as usize }
                    };
                    let a = norm(args.first().map_or(0, |v| v.to_int()));
                    let b = norm(args.get(1).map_or(n, |v| v.to_int()));
                    return Val::Str(if a < b { s[a..b].to_vec() } else { Vec::new() });
                }
                b"split" => {
                    let sep = args.first().map_or_else(Vec::new, |v| v.to_bytes());
                    let mut out = Vec::new();
                    if sep.is_empty() {
                        for &ch in s.iter().take(MAX_ARRAY) {
                            out.push(Val::Str(alloc::vec![ch]));
                        }
                    } else {
                        let mut pos = 0usize;
                        while pos <= s.len() && out.len() < MAX_ARRAY {
                            if let Some(rel) = s[pos..].windows(sep.len()).position(|w| w == sep.as_slice()) {
                                out.push(Val::Str(s[pos..pos + rel].to_vec()));
                                pos += rel + sep.len();
                            } else {
                                out.push(Val::Str(s[pos..].to_vec()));
                                break;
                            }
                        }
                    }
                    return Val::Array(out);
                }
                b"replace" => {
                    if args.len() >= 2 {
                        let pat = args[0].to_bytes();
                        let rep = args[1].to_bytes();
                        if !pat.is_empty() {
                            if let Some(pos) = s.windows(pat.len()).position(|w| w == pat.as_slice()) {
                                let mut out = Vec::with_capacity(s.len() + rep.len());
                                out.extend_from_slice(&s[..pos]);
                                out.extend_from_slice(&rep);
                                out.extend_from_slice(&s[pos + pat.len()..]);
                                return Val::Str(out);
                            }
                        }
                    }
                    return Val::Str(s.clone());
                }
                _ => {}
            }
        }
        Val::Undefined
    }

    fn get_prop(&mut self, recv: Val, prop: &[u8]) -> Val {
        match recv {
            Val::Array(a) if prop == b"length" => Val::Int(a.len() as i64),
            Val::Obj(entries) => entries.into_iter().rev().find(|(k, _)| k == prop).map_or(Val::Undefined, |(_, v)| v),
            Val::Str(ref tag) if tag == b"__doc__" && prop == b"title" => {
                Val::Str(read_doc_title(self.dom).unwrap_or_default())
            }
            Val::Str(s) if prop == b"length" => Val::Int(s.len() as i64),
            Val::Elem(sel) => match prop {
                b"textContent" | b"innerText" | b"innerHTML" => {
                    Val::Str(get_elem_inner(self.dom, &sel).unwrap_or_default())
                }
                b"className" => Val::Str(get_elem_attr(self.dom, &sel, b"class").unwrap_or_default()),
                b"value" => Val::Str(get_elem_attr(self.dom, &sel, b"value").unwrap_or_default()),
                b"classList" => Val::Elem({
                    let mut cl = Vec::with_capacity(sel.len() + 5);
                    cl.extend_from_slice(b"__cl:");
                    cl.extend_from_slice(&sel);
                    cl
                }),
                b"style" => Val::Elem({
                    let mut st = Vec::with_capacity(sel.len() + 8);
                    st.extend_from_slice(b"__sty:");
                    st.extend_from_slice(&sel);
                    st
                }),
                _ => Val::Undefined,
            },
            _ => Val::Undefined,
        }
    }

    fn try_parse_lvalue(&mut self) -> Option<LValue> {
        let Tok::Ident(root) = self.peek()?.clone() else {
            return None;
        };
        self.pos += 1;
        if !self.consume(&Tok::Dot) {
            return Some(LValue::Var(root));
        }
        let Tok::Ident(p1) = self.peek()?.clone() else {
            return None;
        };
        self.pos += 1;
        if root == b"document" && p1 == b"title" {
            return Some(LValue::DocTitle);
        }
        let (sel, prop) = if root == b"document" && (p1 == b"getElementById" || p1 == b"querySelector") {
            if !self.consume(&Tok::LParen) {
                return None;
            }
            let args = self.parse_args();
            let raw = args.first().map(|v| v.to_bytes()).unwrap_or_default();
            let mut s = Vec::with_capacity(raw.len() + 1);
            if p1 == b"getElementById" {
                s.push(b'#');
            }
            s.extend_from_slice(&raw);
            if !self.consume(&Tok::Dot) {
                return None;
            }
            let Tok::Ident(prop) = self.peek()?.clone() else {
                return None;
            };
            self.pos += 1;
            (s, prop)
        } else {
            let Some(Val::Elem(s)) = self.rt.get_var(&root) else {
                return None;
            };
            (s, p1)
        };
        if prop == b"style" {
            if !self.consume(&Tok::Dot) {
                return None;
            }
            let Tok::Ident(css_prop) = self.peek()?.clone() else {
                return None;
            };
            self.pos += 1;
            return Some(LValue::ElemStyle(sel, css_prop));
        }
        Some(LValue::ElemProp(sel, prop))
    }

    fn read_lvalue(&self, lv: &LValue) -> Val {
        match lv {
            LValue::Var(n) => self.rt.get_var(n).unwrap_or(Val::Undefined),
            LValue::DocTitle => Val::Str(read_doc_title(self.dom).unwrap_or_default()),
            LValue::ElemProp(sel, p) => match p.as_slice() {
                b"textContent" | b"innerText" | b"innerHTML" => {
                    Val::Str(get_elem_inner(self.dom, sel).unwrap_or_default())
                }
                b"className" => Val::Str(get_elem_attr(self.dom, sel, b"class").unwrap_or_default()),
                b"value" => Val::Str(get_elem_attr(self.dom, sel, b"value").unwrap_or_default()),
                _ => Val::Undefined,
            },
            LValue::ElemStyle(_, _) => Val::Str(Vec::new()),
        }
    }

    fn write_lvalue(&mut self, lv: &LValue, v: Val) {
        match lv {
            LValue::Var(n) => self.rt.set_var(n, v),
            LValue::DocTitle => {
                let bytes = v.to_bytes();
                if set_doc_title(self.dom, &bytes) {
                    *self.dom_changed = true;
                }
                *self.title_out = Some(bytes);
            }
            LValue::ElemProp(sel, prop) => {
                let bytes = v.to_bytes();
                let ok = match prop.as_slice() {
                    b"textContent" | b"innerText" => set_elem_inner(self.dom, sel, &escape_html(&bytes)),
                    b"innerHTML" => set_elem_inner(self.dom, sel, &bytes),
                    b"className" => set_elem_attr(self.dom, sel, b"class", &bytes),
                    b"value" => set_elem_attr(self.dom, sel, b"value", &bytes),
                    _ => false,
                };
                if ok {
                    *self.dom_changed = true;
                }
            }
            LValue::ElemStyle(sel, prop) => {
                let bytes = v.to_bytes();
                let css_k = match prop.as_slice() {
                    b"backgroundColor" => b"background-color".as_slice(),
                    other => other,
                };
                if set_elem_inline_style(self.dom, sel, css_k, &bytes) {
                    *self.dom_changed = true;
                }
            }
        }
    }
}

enum LValue {
    Var(Vec<u8>),
    DocTitle,
    ElemProp(Vec<u8>, Vec<u8>),
    ElemStyle(Vec<u8>, Vec<u8>),
}

fn add_vals(lhs: Val, rhs: Val) -> Val {
    match (&lhs, &rhs) {
        (Val::Str(_), _) | (_, Val::Str(_)) => {
            let mut out = lhs.to_bytes();
            let rb = rhs.to_bytes();
            let room = 8192usize.saturating_sub(out.len());
            out.extend_from_slice(&rb[..rb.len().min(room)]);
            Val::Str(out)
        }
        _ => Val::Int(lhs.to_int().wrapping_add(rhs.to_int())),
    }
}

fn vals_eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => x == y,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Str(x), Val::Str(y)) => x == y,
        (Val::Null, Val::Null) | (Val::Undefined, Val::Undefined) => true,
        (Val::Null, Val::Undefined) | (Val::Undefined, Val::Null) => true,
        (Val::Elem(x), Val::Elem(y)) => x == y,
        _ => false,
    }
}

// =========================================================================
// HTML DOM Span Locator & Mutator
// =========================================================================

struct ElemSpan {
    tag_open: usize,  // '<'
    tag_close: usize, // after '>'
    inner_end: Option<usize>, // start of '</tag>'
}

fn find_dom_elem(html: &[u8], sel: &[u8]) -> Option<ElemSpan> {
    let sel = trim_ascii(sel);
    if sel.is_empty() {
        return None;
    }
    let (mode, target) = if sel[0] == b'#' {
        (0u8, &sel[1..])
    } else if sel[0] == b'.' {
        (1u8, &sel[1..])
    } else {
        (2u8, sel)
    };
    if target.is_empty() {
        return None;
    }
    let mut i = 0usize;
    while i < html.len() {
        if html[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(next) = skip_comment(html, i) {
            i = next;
            continue;
        }
        let Some(gt) = find_byte(html, i + 1, b'>') else {
            break;
        };
        let inside = trim_ascii(&html[i + 1..gt]);
        if !inside.is_empty() && inside[0] != b'/' && inside[0] != b'!' {
            let tname = first_word(inside);
            let matched = match mode {
                0 => find_attr(inside, b"id").is_some_and(|v| v == target),
                1 => find_attr(inside, b"class").is_some_and(|cls| {
                    cls.split(|&c| c.is_ascii_whitespace()).any(|w| w == target)
                }),
                _ => eq_ic(tname, target),
            };
            if matched {
                let inner_end = if inside.last() == Some(&b'/') {
                    None
                } else {
                    find_matching_close(html, gt + 1, tname)
                };
                return Some(ElemSpan {
                    tag_open: i,
                    tag_close: gt + 1,
                    inner_end,
                });
            }
        }
        i = gt + 1;
    }
    None
}

fn find_matching_close(html: &[u8], start: usize, tname: &[u8]) -> Option<usize> {
    let mut i = start;
    let mut depth = 1usize;
    while i < html.len() {
        if html[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(next) = skip_comment(html, i) {
            i = next;
            continue;
        }
        let Some(gt) = find_byte(html, i + 1, b'>') else {
            return None;
        };
        let inside = trim_ascii(&html[i + 1..gt]);
        if inside.starts_with(b"/") {
            let cn = first_word(trim_ascii(&inside[1..]));
            if eq_ic(cn, tname) {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        } else if !inside.is_empty() && inside[0] != b'!' && inside.last() != Some(&b'/') {
            let ot = first_word(inside);
            if eq_ic(ot, tname) {
                depth += 1;
            }
        }
        i = gt + 1;
    }
    None
}

fn get_elem_inner(dom: &[u8], sel: &[u8]) -> Option<Vec<u8>> {
    let sp = find_dom_elem(dom, sel)?;
    let end = sp.inner_end?;
    Some(dom[sp.tag_close..end].to_vec())
}

fn set_elem_inner(dom: &mut Vec<u8>, sel: &[u8], new_inner: &[u8]) -> bool {
    let Some(sp) = find_dom_elem(dom, sel) else {
        return false;
    };
    let Some(end) = sp.inner_end else {
        return false;
    };
    replace_range(dom, sp.tag_close, end, new_inner)
}

fn get_elem_attr(dom: &[u8], sel: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let sp = find_dom_elem(dom, sel)?;
    let inside = trim_ascii(&dom[sp.tag_open + 1..sp.tag_close - 1]);
    find_attr(inside, key).map(|s| s.to_vec())
}

fn set_elem_attr(dom: &mut Vec<u8>, sel: &[u8], key: &[u8], val: &[u8]) -> bool {
    let Some(sp) = find_dom_elem(dom, sel) else {
        return false;
    };
    if let Some((vs, ve)) = find_attr_span(&dom[sp.tag_open + 1..sp.tag_close - 1], key) {
        let base = sp.tag_open + 1;
        return replace_range(dom, base + vs, base + ve, &escape_attr(val));
    }
    // Insert key="val" before '>' (or before '/>')
    let insert_at = if sp.tag_close >= 2 && dom[sp.tag_close - 2] == b'/' {
        sp.tag_close - 2
    } else {
        sp.tag_close - 1
    };
    let mut add = Vec::new();
    add.push(b' ');
    add.extend_from_slice(key);
    add.extend_from_slice(b"=\"");
    add.extend_from_slice(&escape_attr(val));
    add.push(b'"');
    replace_range(dom, insert_at, insert_at, &add)
}

fn set_elem_inline_style(dom: &mut Vec<u8>, sel: &[u8], prop: &[u8], val: &[u8]) -> bool {
    let cur = get_elem_attr(dom, sel, b"style").unwrap_or_default();
    let mut next = Vec::with_capacity(cur.len() + prop.len() + val.len() + 4);
    if !cur.is_empty() {
        next.extend_from_slice(&cur);
        if !next.ends_with(b";") {
            next.push(b';');
        }
    }
    next.extend_from_slice(prop);
    next.push(b':');
    next.extend_from_slice(val);
    next.push(b';');
    set_elem_attr(dom, sel, b"style", &next)
}

fn read_doc_title(dom: &[u8]) -> Option<Vec<u8>> {
    let sp = find_dom_elem(dom, b"title")?;
    let end = sp.inner_end?;
    Some(dom[sp.tag_close..end].to_vec())
}

fn set_doc_title(dom: &mut Vec<u8>, title: &[u8]) -> bool {
    if let Some(sp) = find_dom_elem(dom, b"title") {
        if let Some(end) = sp.inner_end {
            return replace_range(dom, sp.tag_close, end, &escape_html(title));
        }
    }
    let mut blk = Vec::new();
    blk.extend_from_slice(b"<title>");
    blk.extend_from_slice(&escape_html(title));
    blk.extend_from_slice(b"</title>");
    replace_range(dom, 0, 0, &blk)
}

fn dom_append_write(dom: &mut Vec<u8>, chunk: &[u8]) -> bool {
    let mut pos = dom.len();
    let mut i = 0usize;
    while i + 6 < dom.len() {
        if dom[i] == b'<' && eq_ic(&dom[i + 1..i + 7], b"/body>") {
            pos = i;
            break;
        }
        i += 1;
    }
    replace_range(dom, pos, pos, chunk)
}

fn replace_range(buf: &mut Vec<u8>, start: usize, end: usize, rep: &[u8]) -> bool {
    if start > end || end > buf.len() {
        return false;
    }
    let new_len = buf.len() - (end - start) + rep.len();
    if new_len > MAX_OUT_HTML {
        return false;
    }
    let mut out = Vec::with_capacity(new_len);
    out.extend_from_slice(&buf[..start]);
    out.extend_from_slice(rep);
    out.extend_from_slice(&buf[end..]);
    *buf = out;
    true
}

fn escape_html(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for &b in s {
        match b {
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            b'&' => out.extend_from_slice(b"&amp;"),
            _ => out.push(b),
        }
    }
    out
}

fn escape_attr(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for &b in s {
        match b {
            b'"' => out.extend_from_slice(b"&quot;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            _ => out.push(b),
        }
    }
    out
}

// =========================================================================
// Byte Helpers
// =========================================================================

fn parse_i64_bytes(s: &[u8]) -> Option<i64> {
    let s = trim_ascii(s);
    if s.is_empty() {
        return None;
    }
    let mut neg = false;
    let mut i = 0usize;
    if s[0] == b'-' {
        neg = true;
        i = 1;
    } else if s[0] == b'+' {
        i = 1;
    }
    if i >= s.len() || !s[i].is_ascii_digit() {
        return None;
    }
    let mut acc = 0i64;
    while i < s.len() && s[i].is_ascii_digit() {
        acc = acc.saturating_mul(10).saturating_add((s[i] - b'0') as i64);
        i += 1;
    }
    Some(if neg { acc.wrapping_neg() } else { acc })
}

fn fmt_i64(v: i64) -> Vec<u8> {
    if v == 0 {
        return alloc::vec![b'0'];
    }
    let neg = v < 0;
    let mut n = v.unsigned_abs();
    let mut tmp = [0u8; 24];
    let mut k = 0usize;
    while n > 0 {
        tmp[k] = b'0' + (n % 10) as u8;
        k += 1;
        n /= 10;
    }
    let mut out = Vec::with_capacity(k + 1);
    if neg {
        out.push(b'-');
    }
    while k > 0 {
        k -= 1;
        out.push(tmp[k]);
    }
    out
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((&f, rest)) = s.split_first() {
        if f.is_ascii_whitespace() { s = rest; } else { break; }
    }
    while let Some((&l, rest)) = s.split_last() {
        if l.is_ascii_whitespace() { s = rest; } else { break; }
    }
    s
}

fn parse_json_ws(s: &[u8], i: &mut usize) {
    while *i < s.len() && s[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn parse_json_str(s: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    if s.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out = Vec::new();
    while *i < s.len() && out.len() < 4096 {
        let ch = s[*i];
        *i += 1;
        if ch == b'"' {
            return Some(out);
        }
        if ch == b'\\' && *i < s.len() {
            let esc = s[*i];
            *i += 1;
            out.push(match esc {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                other => other,
            });
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_json_val(s: &[u8], i: &mut usize, depth: usize) -> Option<Val> {
    if depth >= MAX_DEPTH {
        return None;
    }
    parse_json_ws(s, i);
    let &b = s.get(*i)?;
    match b {
        b'"' => parse_json_str(s, i).map(Val::Str),
        b'{' => {
            *i += 1;
            let mut entries = Vec::new();
            parse_json_ws(s, i);
            if s.get(*i) == Some(&b'}') {
                *i += 1;
                return Some(Val::Obj(entries));
            }
            while *i < s.len() && entries.len() < 32 {
                parse_json_ws(s, i);
                let k = parse_json_str(s, i)?;
                parse_json_ws(s, i);
                if s.get(*i) != Some(&b':') { return None; }
                *i += 1;
                let v = parse_json_val(s, i, depth + 1)?;
                entries.push((k, v));
                parse_json_ws(s, i);
                if s.get(*i) == Some(&b',') {
                    *i += 1;
                } else {
                    break;
                }
            }
            parse_json_ws(s, i);
            if s.get(*i) == Some(&b'}') { *i += 1; }
            Some(Val::Obj(entries))
        }
        b'[' => {
            *i += 1;
            let mut arr = Vec::new();
            parse_json_ws(s, i);
            if s.get(*i) == Some(&b']') {
                *i += 1;
                return Some(Val::Array(arr));
            }
            while *i < s.len() && arr.len() < MAX_ARRAY {
                arr.push(parse_json_val(s, i, depth + 1)?);
                parse_json_ws(s, i);
                if s.get(*i) == Some(&b',') {
                    *i += 1;
                } else {
                    break;
                }
            }
            parse_json_ws(s, i);
            if s.get(*i) == Some(&b']') { *i += 1; }
            Some(Val::Array(arr))
        }
        b't' if s[*i..].starts_with(b"true") => { *i += 4; Some(Val::Bool(true)) }
        b'f' if s[*i..].starts_with(b"false") => { *i += 5; Some(Val::Bool(false)) }
        b'n' if s[*i..].starts_with(b"null") => { *i += 4; Some(Val::Null) }
        b'-' | b'0'..=b'9' => {
            let st = *i;
            if s[*i] == b'-' { *i += 1; }
            while *i < s.len() && s[*i].is_ascii_digit() { *i += 1; }
            let n = parse_i64_bytes(&s[st..*i])?;
            if matches!(s.get(*i), Some(&b'.')) {
                *i += 1;
                while *i < s.len() && s[*i].is_ascii_digit() { *i += 1; }
            }
            Some(Val::Int(n))
        }
        _ => None,
    }
}

fn eq_ic(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn find_byte(s: &[u8], mut i: usize, target: u8) -> Option<usize> {
    while i < s.len() {
        if s[i] == target {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn first_word(raw: &[u8]) -> &[u8] {
    let s = trim_ascii(raw);
    let mut e = 0usize;
    while e < s.len() && !s[e].is_ascii_whitespace() && s[e] != b'/' && s[e] != b'>' {
        e += 1;
    }
    &s[..e]
}

fn skip_comment(html: &[u8], mut i: usize) -> Option<usize> {
    if i + 3 < html.len() && &html[i..i + 4] == b"<!--" {
        i += 4;
        while i + 2 < html.len() && &html[i..i + 3] != b"-->" {
            i += 1;
        }
        return Some((i + 3).min(html.len()));
    }
    None
}

fn find_close_tag(html: &[u8], mut i: usize, name: &[u8]) -> Option<(usize, usize)> {
    while i + 2 + name.len() <= html.len() {
        if html[i] == b'<' && html[i + 1] == b'/' && eq_ic(&html[i + 2..i + 2 + name.len()], name) {
            let after = i + 2 + name.len();
            if after == html.len() || html[after] == b'>' || html[after].is_ascii_whitespace() {
                let end = find_byte(html, after, b'>').map_or(html.len(), |gt| gt + 1);
                return Some((i, end));
            }
        }
        i += 1;
    }
    None
}

fn find_attr_span(tag: &[u8], want: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0usize;
    while i < tag.len() && !tag[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < tag.len() {
        while i < tag.len() && (tag[i].is_ascii_whitespace() || tag[i] == b'/') {
            i += 1;
        }
        let ns = i;
        while i < tag.len() && !tag[i].is_ascii_whitespace() && tag[i] != b'=' && tag[i] != b'/' {
            i += 1;
        }
        let name = &tag[ns..i];
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() || tag[i] != b'=' {
            continue;
        }
        i += 1;
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() {
            break;
        }
        let (vs, ve) = if tag[i] == b'"' || tag[i] == b'\'' {
            let q = tag[i];
            i += 1;
            let s = i;
            while i < tag.len() && tag[i] != q {
                i += 1;
            }
            let e = i;
            if i < tag.len() {
                i += 1;
            }
            (s, e)
        } else {
            let s = i;
            while i < tag.len() && !tag[i].is_ascii_whitespace() && tag[i] != b'>' {
                i += 1;
            }
            (s, i)
        };
        if eq_ic(name, want) {
            return Some((vs, ve));
        }
    }
    None
}

fn find_attr<'a>(tag: &'a [u8], want: &[u8]) -> Option<&'a [u8]> {
    let (s, e) = find_attr_span(tag, want)?;
    Some(&tag[s..e])
}
