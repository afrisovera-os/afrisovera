//! Personality 2 (`W0` and `W1a`) Win32 + `msvcrt` call translation for `daraja-win` (AFR-0001 7.8).
//!
//! Written from Microsoft Learn Win32 API specifications (`GetStdHandle`, `WriteFile`, `CreateFileW`, `ReadFile`,
//! `CloseHandle`, `ExitProcess`, `GetLastError`, `GetProcessHeap`, `HeapAlloc`, `HeapReAlloc`, `HeapFree`, `HeapSize`,
//! `VirtualAlloc`, `VirtualProtect`, `VirtualFree`, `VirtualQuery`, `GetEnvironmentStringsW`, `FreeEnvironmentStringsW`,
//! `GetEnvironmentVariableW`/`A`, `SetFilePointerEx`, `DeleteFileW`/`A`, `GetFileAttributesW`/`A`, `TlsAlloc`/`Get`/`Set`/`Free`,
//! `QueryPerformanceCounter`, `GetSystemTimeAsFileTime`, `GetTickCount64`, `Sleep`, `MultiByteToWideChar`,
//! `WideCharToMultiByte`, `GetFileType`, `GetModuleHandleW`/`A`, `GetModuleFileNameW`/`A`, `msvcrt.dll` runtime, and
//! System Error Codes). No Wine, ReactOS, Darling, or Windows SDK source or binary disassembly was read (clean-room).

use crate::{cpio, crt, env, fs, mem, winpath, ENV_VA, PROCESS_HEAP_HANDLE, STUB_DATA_ARGC, STUB_DATA_ARGV, STUB_DATA_ENVIRON, STUB_DATA_INITENV, STUB_DLL_RANGE};

pub const WIN_GET_STD_HANDLE: u64 = 0x2001;
pub const WIN_WRITE_FILE: u64 = 0x2002;
pub const WIN_CREATE_FILE_W: u64 = 0x2003;
pub const WIN_READ_FILE: u64 = 0x2004;
pub const WIN_CLOSE_HANDLE: u64 = 0x2005;
pub const WIN_EXIT_PROCESS: u64 = 0x2007;

pub const WIN_GET_PROCESS_HEAP: u64 = 0x2008;
pub const WIN_HEAP_ALLOC: u64 = 0x2009;
pub const WIN_HEAP_REALLOC: u64 = 0x200A;
pub const WIN_HEAP_FREE: u64 = 0x200B;
pub const WIN_HEAP_SIZE: u64 = 0x200C;
pub const WIN_VIRTUAL_ALLOC: u64 = 0x200D;
pub const WIN_VIRTUAL_PROTECT: u64 = 0x200E;
pub const WIN_VIRTUAL_FREE: u64 = 0x200F;
pub const WIN_GET_ENV_STRINGS_W: u64 = 0x2010;
pub const WIN_FREE_ENV_STRINGS_W: u64 = 0x2011;
pub const WIN_GET_ENV_VAR_W: u64 = 0x2012;
pub const WIN_SET_FILE_POINTER_EX: u64 = 0x2013;
pub const WIN_DELETE_FILE_W: u64 = 0x2014;
pub const WIN_GET_FILE_ATTRS_W: u64 = 0x2015;

pub const WIN_VIRTUAL_QUERY: u64 = 0x2016;
pub const WIN_GET_ENV_VAR_A: u64 = 0x2017;
pub const WIN_TLS_ALLOC: u64 = 0x2018;
pub const WIN_TLS_GET_VALUE: u64 = 0x2019;
pub const WIN_TLS_SET_VALUE: u64 = 0x201A;
pub const WIN_TLS_FREE: u64 = 0x201B;
pub const WIN_GET_MODULE_HANDLE_W: u64 = 0x201C;
pub const WIN_GET_MODULE_HANDLE_A: u64 = 0x201D;
pub const WIN_GET_MODULE_FILE_NAME_W: u64 = 0x201E;
pub const WIN_GET_MODULE_FILE_NAME_A: u64 = 0x201F;
pub const WIN_QPC: u64 = 0x2020;
pub const WIN_QPF: u64 = 0x2021;
pub const WIN_GET_SYSTEM_TIME_FT: u64 = 0x2022;
pub const WIN_GET_TICK_COUNT64: u64 = 0x2023;
pub const WIN_SLEEP: u64 = 0x2024;
pub const WIN_MB_TO_WC: u64 = 0x2025;
pub const WIN_WC_TO_MB: u64 = 0x2026;
pub const WIN_GET_FILE_TYPE: u64 = 0x2027;
pub const WIN_CREATE_FILE_A: u64 = 0x2028;
pub const WIN_DELETE_FILE_A: u64 = 0x2029;
pub const WIN_GET_FILE_ATTRS_A: u64 = 0x202A;
pub const WIN_GET_FILE_SIZE_EX: u64 = 0x202B;

pub const CRT_GETMAINARGS: u64 = 0x2030;
pub const CRT_IOB_FUNC: u64 = 0x2031;
pub const CRT_MALLOC: u64 = 0x2032;
pub const CRT_CALLOC: u64 = 0x2033;
pub const CRT_REALLOC: u64 = 0x2034;
pub const CRT_FREE: u64 = 0x2035;
pub const CRT_EXIT: u64 = 0x2036;
pub const CRT_ABORT: u64 = 0x2037;
pub const CRT_GETENV: u64 = 0x2038;
pub const CRT_FOPEN: u64 = 0x2039;
pub const CRT_FCLOSE: u64 = 0x203A;
pub const CRT_FREAD: u64 = 0x203B;
pub const CRT_FWRITE: u64 = 0x203C;
pub const CRT_FSEEK: u64 = 0x203D;
pub const CRT_FTELL: u64 = 0x203E;
pub const CRT_FFLUSH: u64 = 0x203F;
pub const CRT_FPUTC: u64 = 0x2040;
pub const CRT_FPUTS: u64 = 0x2041;
pub const CRT_PUTS: u64 = 0x2042;
pub const CRT_FPRINTF: u64 = 0x2043;
pub const CRT_VFPRINTF: u64 = 0x2044;
pub const CRT_PRINTF: u64 = 0x2045;
pub const CRT_VPRINTF: u64 = 0x2046;
pub const CRT_SNPRINTF: u64 = 0x2047;
pub const CRT_VSNPRINTF: u64 = 0x2048;
pub const CRT_SPRINTF: u64 = 0x2049;
pub const CRT_REMOVE: u64 = 0x204A;
pub const CRT_STRERROR: u64 = 0x204B;
pub const CRT_FEOF: u64 = 0x204C;
pub const CRT_FERROR: u64 = 0x204D;
pub const CRT_FGETS: u64 = 0x204E;

pub const INVALID_HANDLE_VALUE: u64 = u64::MAX;
pub const INVALID_FILE_ATTRIBUTES: u64 = 0xFFFF_FFFF;
pub const TLS_OUT_OF_INDEXES: u64 = 0xFFFF_FFFF;

pub const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6; // -10
pub const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5; // -11
pub const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4; // -12

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_PATH_NOT_FOUND: u32 = 3;
pub const ERROR_TOO_MANY_OPEN_FILES: u32 = 4;
pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_INVALID_HANDLE: u32 = 6;
pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub const ERROR_FILE_EXISTS: u32 = 80;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_DISK_FULL: u32 = 112;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const ERROR_INVALID_NAME: u32 = 123;
pub const ERROR_MOD_NOT_FOUND: u32 = 126;
pub const ERROR_NEGATIVE_SEEK: u32 = 131;
pub const ERROR_ALREADY_EXISTS: u32 = 183;
pub const ERROR_ENVVAR_NOT_FOUND: u32 = 203;
pub const ERROR_NO_MORE_ITEMS: u32 = 259;

pub const FILE_ATTRIBUTE_READONLY: u32 = 0x01;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

pub const FILE_TYPE_UNKNOWN: u64 = 0;
pub const FILE_TYPE_DISK: u64 = 1;
pub const FILE_TYPE_CHAR: u64 = 2;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const FILE_READ_DATA: u32 = 0x0001;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;

const MAX_FILES: usize = 32;
const HANDLE_BASE: u64 = 4;
const CHUNK: usize = 512;

/// Host operations implemented by the bare-metal bridge (`bridge.rs`) or fake host in tests.
pub trait Host {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()>;
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()>;
    fn out(&mut self, fd: u8, bytes: &[u8]);
    fn set_last_error(&mut self, err: u32) -> Result<(), ()>;
    fn note(&mut self, line: &[u8]);
    fn map_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn unmap_mem(&mut self, addr: u64, len: u64) -> Result<(), i64>;
    fn protect_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn clock_ns(&mut self) -> u64;
    fn utc_now(&mut self) -> Result<(u64, u32, u32), ()>;
    fn sleep_ms(&mut self, ms: u64);
}

struct HostMapper<'a>(&'a mut dyn Host);

impl mem::Mapper for HostMapper<'_> {
    fn map(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
        self.0.map_mem(addr, len, prot)
    }
    fn unmap(&mut self, addr: u64, len: u64) -> Result<(), i64> {
        self.0.unmap_mem(addr, len)
    }
    fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
        self.0.protect_mem(addr, len, prot)
    }
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
        self.0.read_mem(addr, buf)
    }
    fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
        self.0.write_mem(addr, buf)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ret(u64),
    Exit(u64),
}

#[derive(Clone, Copy)]
enum HandleKind<'a> {
    BundleFile { data: &'a [u8] },
    MemFile { id: u16 },
}

#[derive(Clone, Copy)]
struct OpenFile<'a> {
    kind: HandleKind<'a>,
    pos: usize,
    can_read: bool,
    can_write: bool,
}

#[cfg(test)]
static EMPTY_PAGE: [u8; 4096] = [0u8; 4096];

pub struct Files<'a> {
    ar: &'a [u8],
    arena: &'a mut dyn fs::Arena,
    stdin_data: &'a [u8],
    stdin_pos: usize,
    slots: [Option<OpenFile<'a>>; MAX_FILES],
    pub last_error: u32,
    pub mem: mem::MemManager,
    env_p0: &'a [u8; 4096],
    env_p1: &'a [u8; 4096],
    env_layout: env::EnvLayout,
    pe_base: u64,
    pe_sections: [(u64, u64, u32); 16],
    pe_sec_count: usize,
    exe_name_a: [u8; 260],
    exe_name_len: usize,
    tls_used: u64,
    tls_slots: [u64; 64],
    crt_files: [crt::CrtFile; crt::MAX_CRT_FILES],
}

impl<'a> Files<'a> {
    #[cfg(test)]
    pub fn new(ar: &'a [u8], arena: &'a mut dyn fs::Arena) -> Self {
        Self::new_with_env(
            ar,
            arena,
            &EMPTY_PAGE,
            &EMPTY_PAGE,
            env::EnvLayout { argc: 0, argv_va: 0, envp_va: 0, page0_len: 2 },
        )
    }

    pub fn new_with_env(
        ar: &'a [u8],
        arena: &'a mut dyn fs::Arena,
        env_p0: &'a [u8; 4096],
        env_p1: &'a [u8; 4096],
        env_layout: env::EnvLayout,
    ) -> Self {
        let stdin_data = match cpio::find(ar, b"daraja/stdin") {
            Some(cpio::Entry::File(d)) => d,
            _ => &[],
        };
        let mut crt_files = [crt::CrtFile::default(); crt::MAX_CRT_FILES];
        crt_files[0] = crt::CrtFile { open: true, win_handle: 1, can_read: true, ..Default::default() };
        crt_files[1] = crt::CrtFile { open: true, win_handle: 2, can_write: true, ..Default::default() };
        crt_files[2] = crt::CrtFile { open: true, win_handle: 3, can_write: true, ..Default::default() };
        Self {
            ar,
            arena,
            stdin_data,
            stdin_pos: 0,
            slots: [None; MAX_FILES],
            last_error: ERROR_SUCCESS,
            mem: mem::MemManager::new(),
            env_p0,
            env_p1,
            env_layout,
            pe_base: 0,
            pe_sections: [(0, 0, 0); 16],
            pe_sec_count: 0,
            exe_name_a: [0u8; 260],
            exe_name_len: 0,
            tls_used: 0,
            tls_slots: [0u64; 64],
            crt_files,
        }
    }

    pub fn set_pe_info(&mut self, base: u64, secs: &[(u64, u64, u32)], exe_name: &[u8]) {
        self.pe_base = base;
        self.pe_sec_count = secs.len().min(self.pe_sections.len());
        self.pe_sections[..self.pe_sec_count].copy_from_slice(&secs[..self.pe_sec_count]);
        let n = exe_name.len().min(self.exe_name_a.len());
        self.exe_name_a[..n].copy_from_slice(&exe_name[..n]);
        self.exe_name_len = n;
    }

    fn alloc_slot(&mut self, f: OpenFile<'a>) -> Option<u64> {
        let idx = self.slots.iter().position(|s| s.is_none())?;
        self.slots[idx] = Some(f);
        Some(HANDLE_BASE + idx as u64)
    }

    fn slot_mut(&mut self, h: u64) -> Option<&mut OpenFile<'a>> {
        if h < HANDLE_BASE {
            return None;
        }
        let idx = (h - HANDLE_BASE) as usize;
        self.slots.get_mut(idx)?.as_mut()
    }

    fn is_mem_file_open(&self, id: u16) -> bool {
        self.slots.iter().flatten().any(|f| matches!(f.kind, HandleKind::MemFile { id: fid } if fid == id))
    }

    fn close_win_handle(&mut self, h: u64) -> bool {
        if matches!(h, 1 | 2 | 3) {
            return true;
        }
        if h >= HANDLE_BASE {
            let idx = (h - HANDLE_BASE) as usize;
            if let Some(slot) = self.slots.get_mut(idx) {
                if let Some(old) = *slot {
                    *slot = None;
                    if let HandleKind::MemFile { id } = old.kind {
                        if !self.is_mem_file_open(id) {
                            fs::reclaim_if_unlinked(self.arena, id);
                        }
                    }
                    return true;
                }
            }
        }
        false
    }
}

/// Verify that `rip` reported by `SYSCALL` (`insn_addr + 2`) lies strictly inside the sealed `STUB_DLL_RANGE` code.
pub fn stub_rip_ok(rip: u64, stub_code_end: u64) -> bool {
    let min_rip = STUB_DLL_RANGE.start + 2;
    stub_code_end >= min_rip && stub_code_end <= STUB_DLL_RANGE.end && rip >= min_rip && rip <= stub_code_end
}

fn set_err(host: &mut dyn Host, files: &mut Files<'_>, err: u32) {
    files.last_error = err;
    let _ = host.set_last_error(err);
}

fn fail_bool(host: &mut dyn Host, files: &mut Files<'_>, err: u32) -> Action {
    set_err(host, files, err);
    Action::Ret(0)
}

fn fail_handle(host: &mut dyn Host, files: &mut Files<'_>, err: u32) -> Action {
    set_err(host, files, err);
    Action::Ret(INVALID_HANDLE_VALUE)
}

fn read_u16_path(host: &mut dyn Host, ptr: u64, out: &mut [u16; 262]) -> Result<usize, u32> {
    if ptr == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let mut len = 0usize;
    let mut addr = ptr;
    while len < out.len() {
        let mut raw = [0u8; 2];
        if host.read_mem(addr, &mut raw).is_err() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let u = u16::from_le_bytes(raw);
        if u == 0 {
            return Ok(len);
        }
        out[len] = u;
        len += 1;
        addr = addr.checked_add(2).ok_or(ERROR_INVALID_PARAMETER)?;
    }
    Err(ERROR_INVALID_NAME)
}

fn read_and_norm_path<'o>(
    host: &mut dyn Host,
    ptr: u64,
    is_ansi: bool,
    out: &'o mut [u8; 4096],
) -> Result<&'o [u8], u32> {
    if is_ansi {
        let mut raw = [0u8; 262];
        let n = crt::read_cstr(host, ptr, &mut raw).map_err(|_| ERROR_INVALID_PARAMETER)?;
        if n == raw.len() {
            return Err(winpath::ERROR_INVALID_NAME);
        }
        winpath::normalise_utf8(&raw[..n], out)
    } else {
        let mut units = [0u16; 262];
        let ulen = read_u16_path(host, ptr, &mut units)?;
        winpath::normalise_utf16(&units[..ulen], out)
    }
}

pub fn handle(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    nr: u64,
    a: [u64; 6],
    rsp: u64,
) -> Action {
    match nr {
        WIN_GET_STD_HANDLE => {
            let which = a[0] as u32;
            match which {
                STD_INPUT_HANDLE => Action::Ret(1),
                STD_OUTPUT_HANDLE => Action::Ret(2),
                STD_ERROR_HANDLE => Action::Ret(3),
                _ => fail_handle(host, files, ERROR_INVALID_PARAMETER),
            }
        }
        WIN_WRITE_FILE => write_file(host, files, a[0], a[1], a[2] as u32, a[3], a[4]),
        WIN_CREATE_FILE_W => create_file_u16(host, files, a[0], a[1] as u32, a[4] as u32, rsp, false),
        WIN_CREATE_FILE_A => create_file_u16(host, files, a[0], a[1] as u32, a[4] as u32, rsp, true),
        WIN_READ_FILE => read_file(host, files, a[0], a[1], a[2] as u32, a[3], a[4]),
        WIN_CLOSE_HANDLE => {
            if files.close_win_handle(a[0]) {
                Action::Ret(1)
            } else {
                fail_bool(host, files, ERROR_INVALID_HANDLE)
            }
        }
        WIN_EXIT_PROCESS => Action::Exit((a[0] as u32 & 0xFF) as u64),

        // W1a ProcessHeap (`0x2008..0x200C`)
        WIN_GET_PROCESS_HEAP => Action::Ret(PROCESS_HEAP_HANDLE),
        WIN_HEAP_ALLOC => {
            if a[0] != PROCESS_HEAP_HANDLE {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let mut mapper = HostMapper(host);
            match files.mem.heap_alloc(&mut mapper, a[1] as u32, a[2] as usize) {
                Ok(p) => Action::Ret(p),
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_HEAP_REALLOC => {
            if a[0] != PROCESS_HEAP_HANDLE {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let mut mapper = HostMapper(host);
            match files.mem.heap_realloc(&mut mapper, a[1] as u32, a[2], a[3] as usize) {
                Ok(p) => Action::Ret(p),
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_HEAP_FREE => {
            if a[0] != PROCESS_HEAP_HANDLE {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let mut mapper = HostMapper(host);
            match files.mem.heap_free(&mut mapper, a[2]) {
                Ok(()) => Action::Ret(1),
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_HEAP_SIZE => {
            if a[0] != PROCESS_HEAP_HANDLE {
                set_err(host, files, ERROR_INVALID_PARAMETER);
                return Action::Ret(u64::MAX);
            }
            match files.mem.heap_size(a[2]) {
                Ok(sz) => Action::Ret(sz),
                Err(e) => {
                    set_err(host, files, e);
                    Action::Ret(u64::MAX)
                }
            }
        }

        // W1a VirtualAlloc / VirtualProtect / VirtualFree / VirtualQuery (`0x200D..0x200F`, `0x2016`)
        WIN_VIRTUAL_ALLOC => {
            let mut mapper = HostMapper(host);
            match files.mem.virtual_alloc(&mut mapper, a[0], a[1] as usize, a[2] as u32, a[3] as u32) {
                Ok(p) => Action::Ret(p),
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_VIRTUAL_PROTECT => {
            if a[3] == 0 || host.write_mem(a[3], &0u32.to_le_bytes()).is_err() {
                // Still check W^X before parameter error if flNewProtect is executable? Win32 checks pointer; check W^X if valid.
                if (a[2] as u32) & (mem::PAGE_EXECUTE | mem::PAGE_EXECUTE_READ | mem::PAGE_EXECUTE_READWRITE | mem::PAGE_EXECUTE_WRITECOPY) != 0 {
                    return fail_bool(host, files, ERROR_ACCESS_DENIED);
                }
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let mut mapper = HostMapper(host);
            match files.mem.virtual_protect(&mut mapper, a[0], a[1] as usize, a[2] as u32) {
                Ok(old) => {
                    let _ = host.write_mem(a[3], &old.to_le_bytes());
                    Action::Ret(1)
                }
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_VIRTUAL_FREE => {
            let mut mapper = HostMapper(host);
            match files.mem.virtual_free(&mut mapper, a[0], a[1] as usize, a[2] as u32) {
                Ok(()) => Action::Ret(1),
                Err(e) => fail_bool(host, files, e),
            }
        }
        WIN_VIRTUAL_QUERY => virtual_query(host, files, a[0], a[1], a[2] as usize),

        // W1a Environment (`0x2010..0x2012`, `0x2017`)
        WIN_GET_ENV_STRINGS_W => Action::Ret(ENV_VA),
        WIN_FREE_ENV_STRINGS_W => {
            if a[0] == ENV_VA {
                Action::Ret(1)
            } else {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            }
        }
        WIN_GET_ENV_VAR_W => get_env_var_w(host, files, a[0], a[1], a[2] as u32),
        WIN_GET_ENV_VAR_A => get_env_var_a(host, files, a[0], a[1], a[2] as u32),

        // W1a/W1b File pointer / Size / Delete / Attributes (`0x2013..0x2015`, `0x2027..0x202B`)
        WIN_SET_FILE_POINTER_EX => set_file_pointer_ex(host, files, a[0], a[1] as i64, a[2], a[3] as u32),
        WIN_DELETE_FILE_W => delete_file_u16(host, files, a[0], false),
        WIN_DELETE_FILE_A => delete_file_u16(host, files, a[0], true),
        WIN_GET_FILE_ATTRS_W => get_file_attrs_u16(host, files, a[0], false),
        WIN_GET_FILE_ATTRS_A => get_file_attrs_u16(host, files, a[0], true),
        WIN_GET_FILE_SIZE_EX => get_file_size_ex(host, files, a[0], a[1]),
        WIN_GET_FILE_TYPE => {
            if matches!(a[0], 1 | 2 | 3) {
                Action::Ret(FILE_TYPE_CHAR)
            } else if files.slot_mut(a[0]).is_some() {
                Action::Ret(FILE_TYPE_DISK)
            } else {
                set_err(host, files, ERROR_INVALID_HANDLE);
                Action::Ret(FILE_TYPE_UNKNOWN)
            }
        }

        // W1a TLS & runtime helpers (`0x2018..0x2026`)
        WIN_TLS_ALLOC => {
            if let Some(idx) = (0..64u32).find(|&i| (files.tls_used & (1u64 << i)) == 0) {
                files.tls_used |= 1u64 << idx;
                files.tls_slots[idx as usize] = 0;
                Action::Ret(idx as u64)
            } else {
                set_err(host, files, ERROR_NO_MORE_ITEMS);
                Action::Ret(TLS_OUT_OF_INDEXES)
            }
        }
        WIN_TLS_GET_VALUE => {
            let idx = a[0] as u32;
            if idx < 64 && (files.tls_used & (1u64 << idx)) != 0 {
                set_err(host, files, ERROR_SUCCESS);
                Action::Ret(files.tls_slots[idx as usize])
            } else {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            }
        }
        WIN_TLS_SET_VALUE => {
            let idx = a[0] as u32;
            if idx < 64 && (files.tls_used & (1u64 << idx)) != 0 {
                files.tls_slots[idx as usize] = a[1];
                Action::Ret(1)
            } else {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            }
        }
        WIN_TLS_FREE => {
            let idx = a[0] as u32;
            if idx < 64 && (files.tls_used & (1u64 << idx)) != 0 {
                files.tls_used &= !(1u64 << idx);
                files.tls_slots[idx as usize] = 0;
                Action::Ret(1)
            } else {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            }
        }
        WIN_GET_MODULE_HANDLE_W => get_module_handle(host, files, a[0], false),
        WIN_GET_MODULE_HANDLE_A => get_module_handle(host, files, a[0], true),
        WIN_GET_MODULE_FILE_NAME_W => get_module_filename(host, files, a[0], a[1], a[2] as u32, true),
        WIN_GET_MODULE_FILE_NAME_A => get_module_filename(host, files, a[0], a[1], a[2] as u32, false),
        WIN_QPC => {
            if a[0] == 0 {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let ticks = (host.clock_ns() / 100).max(1);
            if host.write_mem(a[0], &ticks.to_le_bytes()).is_err() {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            } else {
                Action::Ret(1)
            }
        }
        WIN_QPF => {
            if a[0] == 0 || host.write_mem(a[0], &10_000_000u64.to_le_bytes()).is_err() {
                fail_bool(host, files, ERROR_INVALID_PARAMETER)
            } else {
                Action::Ret(1)
            }
        }
        WIN_GET_SYSTEM_TIME_FT => {
            if a[0] == 0 {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            let ft = match host.utc_now() {
                Ok((sec, ns, _)) => (sec.saturating_add(11_644_473_600)) * 10_000_000 + (ns as u64 / 100),
                Err(()) => 11_644_473_600 * 10_000_000,
            };
            let _ = host.write_mem(a[0], &ft.to_le_bytes());
            Action::Ret(0)
        }
        WIN_GET_TICK_COUNT64 => Action::Ret(host.clock_ns() / 1_000_000),
        WIN_SLEEP => {
            let ms = (a[0] as u32).min(5_000) as u64;
            if ms > 0 {
                host.sleep_ms(ms);
            }
            Action::Ret(0)
        }
        WIN_MB_TO_WC => mb_to_wc(host, files, a[2], a[3] as i32, a[4], a[5] as i32),
        WIN_WC_TO_MB => wc_to_mb(host, files, a[2], a[3] as i32, a[4], a[5] as i32),

        // W1a msvcrt runtime (`0x2030..0x204E`)
        CRT_GETMAINARGS => {
            let argc = files.env_layout.argc as i32;
            let _ = host.write_mem(a[0], &argc.to_le_bytes());
            let _ = host.write_mem(a[1], &files.env_layout.argv_va.to_le_bytes());
            let _ = host.write_mem(a[2], &files.env_layout.envp_va.to_le_bytes());
            let _ = host.write_mem(STUB_DATA_ARGC, &argc.to_le_bytes());
            let _ = host.write_mem(STUB_DATA_ARGV, &files.env_layout.argv_va.to_le_bytes());
            let _ = host.write_mem(STUB_DATA_INITENV, &files.env_layout.envp_va.to_le_bytes());
            let _ = host.write_mem(STUB_DATA_ENVIRON, &files.env_layout.envp_va.to_le_bytes());
            Action::Ret(0)
        }
        CRT_IOB_FUNC => Action::Ret(crt::file_ptr_for_slot(0)),
        CRT_MALLOC => {
            let mut mapper = HostMapper(host);
            match files.mem.heap_alloc(&mut mapper, 0, a[0] as usize) {
                Ok(p) => Action::Ret(p),
                Err(_) => {
                    crt::set_errno(host, crt::ENOMEM);
                    Action::Ret(0)
                }
            }
        }
        CRT_CALLOC => {
            let Some(total) = (a[0] as usize).checked_mul(a[1] as usize) else {
                crt::set_errno(host, crt::ENOMEM);
                return Action::Ret(0);
            };
            let mut mapper = HostMapper(host);
            match files.mem.heap_alloc(&mut mapper, mem::HEAP_ZERO_MEMORY, total) {
                Ok(p) => Action::Ret(p),
                Err(_) => {
                    crt::set_errno(host, crt::ENOMEM);
                    Action::Ret(0)
                }
            }
        }
        CRT_REALLOC => {
            let mut mapper = HostMapper(host);
            match files.mem.heap_realloc(&mut mapper, 0, a[0], a[1] as usize) {
                Ok(p) => Action::Ret(p),
                Err(_) => {
                    crt::set_errno(host, crt::ENOMEM);
                    Action::Ret(0)
                }
            }
        }
        CRT_FREE => {
            let mut mapper = HostMapper(host);
            let _ = files.mem.heap_free(&mut mapper, a[0]);
            Action::Ret(0)
        }
        CRT_EXIT => Action::Exit((a[0] as u32 & 0xFF) as u64),
        CRT_ABORT => Action::Exit(3),
        CRT_GETENV => crt_getenv(host, files, a[0]),
        CRT_FOPEN => crt_fopen(host, files, a[0], a[1]),
        CRT_FCLOSE => crt_fclose(host, files, a[0]),
        CRT_FREAD => crt_fread(host, files, a[0], a[1] as usize, a[2] as usize, a[3]),
        CRT_FWRITE => crt_fwrite(host, files, a[0], a[1] as usize, a[2] as usize, a[3]),
        CRT_FSEEK => crt_fseek(host, files, a[0], a[1] as i64, a[2] as i32),
        CRT_FTELL => crt_ftell(host, files, a[0]),
        CRT_FFLUSH => Action::Ret(0),
        CRT_FPUTC => crt_fputc(host, files, a[0] as u8, a[1]),
        CRT_FPUTS => crt_fputs(host, files, a[0], a[1], false),
        CRT_PUTS => crt_fputs(host, files, a[0], crt::file_ptr_for_slot(1), true),
        CRT_FPRINTF => crt_vfprintf(host, files, a[0], a[1], crt::VaSource::Mem(a[2])),
        CRT_VFPRINTF => crt_vfprintf(host, files, a[0], a[1], crt::VaSource::Mem(a[2])),
        CRT_PRINTF => crt_vfprintf(
            host,
            files,
            crt::file_ptr_for_slot(1),
            a[0],
            crt::VaSource::Regs {
                regs: [a[1], a[2], a[3]],
                stack_tail: rsp.saturating_add(0x28),
            },
        ),
        CRT_VPRINTF => crt_vfprintf(host, files, crt::file_ptr_for_slot(1), a[0], crt::VaSource::Mem(a[1])),
        CRT_SNPRINTF => crt_vsnprintf(host, a[0], a[1] as usize, a[2], crt::VaSource::Mem(a[3])),
        CRT_VSNPRINTF => crt_vsnprintf(host, a[0], a[1] as usize, a[2], crt::VaSource::Mem(a[3])),
        CRT_SPRINTF => crt_vsnprintf(host, a[0], usize::MAX, a[1], crt::VaSource::Mem(a[2])),
        CRT_REMOVE => {
            let Action::Ret(ok) = delete_file_u16(host, files, a[0], true) else {
                return Action::Ret(u64::MAX);
            };
            if ok == 1 {
                Action::Ret(0)
            } else {
                crt::set_errno(host, crt::win_err_to_errno(files.last_error));
                Action::Ret((-1i64) as u64)
            }
        }
        CRT_STRERROR => Action::Ret(crt::write_strerror(host, a[0] as i32)),
        CRT_FEOF => {
            if let Some(slot) = crt::file_slot_from_ptr(a[0]) {
                Action::Ret(if files.crt_files[slot].open && files.crt_files[slot].eof { 1 } else { 0 })
            } else {
                Action::Ret(0)
            }
        }
        CRT_FERROR => {
            if let Some(slot) = crt::file_slot_from_ptr(a[0]) {
                Action::Ret(if files.crt_files[slot].open && files.crt_files[slot].err { 1 } else { 0 })
            } else {
                Action::Ret(0)
            }
        }
        CRT_FGETS => crt_fgets(host, files, a[0], a[1] as i32, a[2]),

        _ => {
            host.note(b"[daraja-win] unknown Win32 syscall refused");
            fail_bool(host, files, ERROR_INVALID_PARAMETER)
        }
    }
}

fn write_file_inner(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    h: u64,
    buf_ptr: u64,
    len: usize,
) -> Result<usize, u32> {
    if len > 0 && buf_ptr == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    match h {
        2 | 3 => {
            let fd = if h == 2 { 1 } else { 2 };
            let mut done = 0usize;
            let mut tmp = [0u8; CHUNK];
            while done < len {
                let k = (len - done).min(CHUNK);
                let src = buf_ptr.checked_add(done as u64).ok_or(ERROR_INVALID_PARAMETER)?;
                host.read_mem(src, &mut tmp[..k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
                host.out(fd, &tmp[..k]);
                done += k;
            }
            Ok(done)
        }
        1 => Err(ERROR_ACCESS_DENIED),
        _ => {
            let f = files.slot_mut(h).ok_or(ERROR_INVALID_HANDLE)?;
            if !f.can_write {
                return Err(ERROR_ACCESS_DENIED);
            }
            let HandleKind::MemFile { id } = f.kind else {
                return Err(ERROR_ACCESS_DENIED);
            };
            let mut pos = f.pos;
            if let Err(e) = fs::check_write_room(files.arena, id, pos, len) {
                return Err(match e {
                    fs::FsErr::DiskFull | fs::FsErr::NoArena => ERROR_DISK_FULL,
                    _ => ERROR_ACCESS_DENIED,
                });
            }
            let mut done = 0usize;
            let mut tmp = [0u8; CHUNK];
            while done < len {
                let k = (len - done).min(CHUNK);
                let src = buf_ptr.checked_add(done as u64).ok_or(ERROR_INVALID_PARAMETER)?;
                host.read_mem(src, &mut tmp[..k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
                match fs::write_at(files.arena, id, pos, &tmp[..k]) {
                    Ok(w) => {
                        pos += w;
                        done += w;
                    }
                    Err(fs::FsErr::DiskFull) | Err(fs::FsErr::NoArena) => {
                        if let Some(slot) = files.slot_mut(h) {
                            slot.pos = pos;
                        }
                        return Err(ERROR_DISK_FULL);
                    }
                    Err(_) => return Err(ERROR_ACCESS_DENIED),
                }
            }
            if let Some(slot) = files.slot_mut(h) {
                slot.pos = pos;
            }
            Ok(done)
        }
    }
}

fn write_file(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    h: u64,
    buf_ptr: u64,
    n_bytes: u32,
    written_ptr: u64,
    overlapped_ptr: u64,
) -> Action {
    if overlapped_ptr != 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    if written_ptr != 0 && host.write_mem(written_ptr, &0u32.to_le_bytes()).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    match write_file_inner(host, files, h, buf_ptr, n_bytes as usize) {
        Ok(done) => {
            if written_ptr != 0 && host.write_mem(written_ptr, &(done as u32).to_le_bytes()).is_err() {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            Action::Ret(1)
        }
        Err(e) => fail_bool(host, files, e),
    }
}

fn read_file_inner(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    h: u64,
    buf_ptr: u64,
    want: usize,
) -> Result<usize, u32> {
    if want > 0 && buf_ptr == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    match h {
        1 => {
            let avail = files.stdin_data.len().saturating_sub(files.stdin_pos);
            let take = avail.min(want);
            if take > 0 {
                let slice = &files.stdin_data[files.stdin_pos..files.stdin_pos + take];
                let mut done = 0usize;
                while done < take {
                    let k = (take - done).min(CHUNK);
                    let dst = buf_ptr.checked_add(done as u64).ok_or(ERROR_INVALID_PARAMETER)?;
                    host.write_mem(dst, &slice[done..done + k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
                    done += k;
                }
                files.stdin_pos += take;
            }
            Ok(take)
        }
        2 | 3 => Err(ERROR_INVALID_HANDLE),
        _ => {
            let (kind, pos, can_read) = {
                let f = files.slot_mut(h).ok_or(ERROR_INVALID_HANDLE)?;
                (f.kind, f.pos, f.can_read)
            };
            if !can_read {
                return Err(ERROR_ACCESS_DENIED);
            }
            let mut done = 0usize;
            match kind {
                HandleKind::BundleFile { data } => {
                    let avail = data.len().saturating_sub(pos);
                    let take = avail.min(want);
                    while done < take {
                        let k = (take - done).min(CHUNK);
                        let dst = buf_ptr.checked_add(done as u64).ok_or(ERROR_INVALID_PARAMETER)?;
                        host.write_mem(dst, &data[pos + done..pos + done + k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
                        done += k;
                    }
                }
                HandleKind::MemFile { id } => {
                    let mut tmp = [0u8; CHUNK];
                    while done < want {
                        let k = (want - done).min(CHUNK);
                        let n = fs::read_at(files.arena, id, pos + done, &mut tmp[..k]);
                        if n == 0 {
                            break;
                        }
                        let dst = buf_ptr.checked_add(done as u64).ok_or(ERROR_INVALID_PARAMETER)?;
                        host.write_mem(dst, &tmp[..n]).map_err(|_| ERROR_INVALID_PARAMETER)?;
                        done += n;
                        if n < k {
                            break;
                        }
                    }
                }
            }
            if let Some(slot) = files.slot_mut(h) {
                slot.pos = pos + done;
            }
            Ok(done)
        }
    }
}

fn read_file(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    h: u64,
    buf_ptr: u64,
    n_bytes: u32,
    read_ptr: u64,
    overlapped_ptr: u64,
) -> Action {
    if overlapped_ptr != 0 || read_ptr == 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    if host.write_mem(read_ptr, &0u32.to_le_bytes()).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    match read_file_inner(host, files, h, buf_ptr, n_bytes as usize) {
        Ok(done) => {
            if host.write_mem(read_ptr, &(done as u32).to_le_bytes()).is_err() {
                return fail_bool(host, files, ERROR_INVALID_PARAMETER);
            }
            Action::Ret(1)
        }
        Err(e) => fail_bool(host, files, e),
    }
}

fn is_allowed_bundle_path(norm: &[u8]) -> bool {
    norm == b"data" || norm.starts_with(b"data/")
}

fn create_file_inner(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    norm: &[u8],
    desired_access: u32,
    disp_raw: u32,
) -> Result<u64, u32> {
    if !fs::is_mem_path(norm) && !is_allowed_bundle_path(norm) {
        return Err(ERROR_ACCESS_DENIED);
    }

    let disp = match disp_raw {
        1 => fs::Disp::CreateNew,
        2 => fs::Disp::CreateAlways,
        3 => fs::Disp::OpenExisting,
        4 => fs::Disp::OpenAlways,
        5 => fs::Disp::TruncateExisting,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };

    let wants_write = (desired_access & (GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA | FILE_APPEND_DATA)) != 0;
    let wants_read = (desired_access & (GENERIC_READ | GENERIC_ALL | FILE_READ_DATA)) != 0;
    if !wants_read && !wants_write {
        return Err(ERROR_ACCESS_DENIED);
    }

    if fs::is_mem_path(norm) {
        match fs::open_file(files.arena, norm, disp, wants_write) {
            Ok((id, existed)) => {
                let open = OpenFile {
                    kind: HandleKind::MemFile { id },
                    pos: 0,
                    can_read: wants_read,
                    can_write: wants_write,
                };
                let h = files.alloc_slot(open).ok_or(ERROR_TOO_MANY_OPEN_FILES)?;
                if matches!(disp, fs::Disp::CreateAlways | fs::Disp::OpenAlways) {
                    set_err(host, files, if existed { ERROR_ALREADY_EXISTS } else { ERROR_SUCCESS });
                }
                Ok(h)
            }
            Err(fs::FsErr::NotFound) => Err(ERROR_FILE_NOT_FOUND),
            Err(fs::FsErr::PathNotFound) => Err(ERROR_PATH_NOT_FOUND),
            Err(fs::FsErr::AccessDenied) => Err(ERROR_ACCESS_DENIED),
            Err(fs::FsErr::AlreadyExists) => Err(ERROR_FILE_EXISTS),
            Err(fs::FsErr::DiskFull) | Err(fs::FsErr::NoArena) => Err(ERROR_DISK_FULL),
        }
    } else {
        if wants_write || matches!(disp, fs::Disp::CreateNew | fs::Disp::CreateAlways | fs::Disp::TruncateExisting) {
            return Err(ERROR_ACCESS_DENIED);
        }
        match cpio::find(files.ar, norm) {
            Some(cpio::Entry::File(data)) => {
                let open = OpenFile {
                    kind: HandleKind::BundleFile { data },
                    pos: 0,
                    can_read: wants_read,
                    can_write: false,
                };
                let h = files.alloc_slot(open).ok_or(ERROR_TOO_MANY_OPEN_FILES)?;
                if disp == fs::Disp::OpenAlways {
                    set_err(host, files, ERROR_ALREADY_EXISTS);
                }
                Ok(h)
            }
            Some(cpio::Entry::Dir) => Err(ERROR_ACCESS_DENIED),
            None => {
                if disp == fs::Disp::OpenAlways {
                    return Err(ERROR_ACCESS_DENIED);
                }
                let parent = norm.rsplitn(2, |&c| c == b'/').nth(1).unwrap_or(b"");
                if !parent.is_empty() && !matches!(cpio::find(files.ar, parent), Some(cpio::Entry::Dir)) {
                    Err(ERROR_PATH_NOT_FOUND)
                } else {
                    Err(ERROR_FILE_NOT_FOUND)
                }
            }
        }
    }
}

fn create_file_u16(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    name_ptr: u64,
    desired_access: u32,
    disp_raw: u32,
    rsp: u64,
    is_ansi: bool,
) -> Action {
    // Microsoft x64 ABI: 7th arg `hTemplateFile` sits at [rsp + 0x38] on entry to the stub.
    let mut tpl = [0u8; 8];
    let Some(tpl_addr) = rsp.checked_add(0x38) else {
        return fail_handle(host, files, ERROR_INVALID_PARAMETER);
    };
    if host.read_mem(tpl_addr, &mut tpl).is_err() || u64::from_le_bytes(tpl) != 0 {
        return fail_handle(host, files, ERROR_INVALID_PARAMETER);
    }
    let mut norm_buf = [0u8; 4096];
    let norm = match read_and_norm_path(host, name_ptr, is_ansi, &mut norm_buf) {
        Ok(p) => p,
        Err(e) => return fail_handle(host, files, e),
    };
    match create_file_inner(host, files, norm, desired_access, disp_raw) {
        Ok(h) => Action::Ret(h),
        Err(e) => fail_handle(host, files, e),
    }
}

fn set_file_pointer_ex(
    host: &mut dyn Host,
    files: &mut Files<'_>,
    h: u64,
    dist: i64,
    new_ptr: u64,
    method: u32,
) -> Action {
    if method > 2 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let Some(f) = files.slot_mut(h) else {
        return fail_bool(host, files, ERROR_INVALID_HANDLE);
    };
    let kind = f.kind;
    let cur = f.pos as i64;
    let end_len = match kind {
        HandleKind::BundleFile { data } => data.len() as i64,
        HandleKind::MemFile { id } => fs::file_len(files.arena, id) as i64,
    };
    let base = match method {
        0 => 0i64,
        1 => cur,
        _ => end_len,
    };
    let Some(target) = base.checked_add(dist) else {
        return fail_bool(host, files, ERROR_NEGATIVE_SEEK);
    };
    if target < 0 {
        return fail_bool(host, files, ERROR_NEGATIVE_SEEK);
    }
    if let Some(slot) = files.slot_mut(h) {
        slot.pos = target as usize;
    }
    if new_ptr != 0 && host.write_mem(new_ptr, &(target as u64).to_le_bytes()).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    Action::Ret(1)
}

fn get_file_size_ex(host: &mut dyn Host, files: &mut Files<'_>, h: u64, out_ptr: u64) -> Action {
    if out_ptr == 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let Some(f) = files.slot_mut(h) else {
        return fail_bool(host, files, ERROR_INVALID_HANDLE);
    };
    let len = match f.kind {
        HandleKind::BundleFile { data } => data.len() as i64,
        HandleKind::MemFile { id } => fs::file_len(files.arena, id) as i64,
    };
    if host.write_mem(out_ptr, &len.to_le_bytes()).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    Action::Ret(1)
}

fn delete_file_u16(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64, is_ansi: bool) -> Action {
    let mut norm_buf = [0u8; 4096];
    let norm = match read_and_norm_path(host, name_ptr, is_ansi, &mut norm_buf) {
        Ok(p) => p,
        Err(e) => return fail_bool(host, files, e),
    };
    if !fs::is_mem_path(norm) {
        if !is_allowed_bundle_path(norm) || cpio::find(files.ar, norm).is_some() {
            return fail_bool(host, files, ERROR_ACCESS_DENIED);
        }
        return fail_bool(host, files, ERROR_FILE_NOT_FOUND);
    }
    let slots = &files.slots;
    let res = fs::delete_file(files.arena, norm, |id| {
        slots.iter().flatten().any(|f| matches!(f.kind, HandleKind::MemFile { id: fid } if fid == id))
    });
    match res {
        Ok(()) => Action::Ret(1),
        Err(fs::FsErr::NotFound) => fail_bool(host, files, ERROR_FILE_NOT_FOUND),
        Err(fs::FsErr::PathNotFound) => fail_bool(host, files, ERROR_PATH_NOT_FOUND),
        Err(_) => fail_bool(host, files, ERROR_ACCESS_DENIED),
    }
}

fn get_file_attrs_u16(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64, is_ansi: bool) -> Action {
    let mut norm_buf = [0u8; 4096];
    let norm = match read_and_norm_path(host, name_ptr, is_ansi, &mut norm_buf) {
        Ok(p) => p,
        Err(e) => {
            set_err(host, files, e);
            return Action::Ret(INVALID_FILE_ATTRIBUTES);
        }
    };
    if fs::is_mem_path(norm) {
        match fs::stat_path(files.arena, norm) {
            Some((true, _)) => Action::Ret(FILE_ATTRIBUTE_DIRECTORY as u64),
            Some((false, _)) => Action::Ret(FILE_ATTRIBUTE_NORMAL as u64),
            None => {
                set_err(host, files, ERROR_FILE_NOT_FOUND);
                Action::Ret(INVALID_FILE_ATTRIBUTES)
            }
        }
    } else if is_allowed_bundle_path(norm) {
        match cpio::find(files.ar, norm) {
            Some(cpio::Entry::Dir) => Action::Ret((FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_DIRECTORY) as u64),
            Some(cpio::Entry::File(_)) => Action::Ret(FILE_ATTRIBUTE_READONLY as u64),
            None => {
                set_err(host, files, ERROR_FILE_NOT_FOUND);
                Action::Ret(INVALID_FILE_ATTRIBUTES)
            }
        }
    } else {
        set_err(host, files, ERROR_ACCESS_DENIED);
        Action::Ret(INVALID_FILE_ATTRIBUTES)
    }
}

fn get_env_var_w(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64, buf_ptr: u64, n_size: u32) -> Action {
    let mut units = [0u16; 262];
    let Ok(ulen) = read_u16_path(host, name_ptr, &mut units) else {
        return fail_bool(host, files, ERROR_ENVVAR_NOT_FOUND);
    };
    let Some(val_bytes) = env::lookup_w(files.env_p0, &units[..ulen]) else {
        return fail_bool(host, files, ERROR_ENVVAR_NOT_FOUND);
    };
    let chars = val_bytes.len() / 2;
    let need = chars + 1;
    if (n_size as usize) < need {
        return Action::Ret(need as u64);
    }
    if buf_ptr == 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    if !val_bytes.is_empty() && host.write_mem(buf_ptr, val_bytes).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    if host.write_mem(buf_ptr + val_bytes.len() as u64, &0u16.to_le_bytes()).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    Action::Ret(chars as u64)
}

fn get_env_var_a(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64, buf_ptr: u64, n_size: u32) -> Action {
    let mut name = [0u8; 260];
    let Ok(nlen) = crt::read_cstr(host, name_ptr, &mut name) else {
        return fail_bool(host, files, ERROR_ENVVAR_NOT_FOUND);
    };
    let Some(val_va) = env::lookup_a_va(files.env_p1, &name[..nlen]) else {
        return fail_bool(host, files, ERROR_ENVVAR_NOT_FOUND);
    };
    let mut val = [0u8; 512];
    let vlen = crt::read_cstr(host, val_va, &mut val).unwrap_or(0);
    let need = vlen + 1;
    if (n_size as usize) < need {
        return Action::Ret(need as u64);
    }
    if buf_ptr == 0 || (vlen > 0 && host.write_mem(buf_ptr, &val[..vlen]).is_err()) || host.write_mem(buf_ptr + vlen as u64, &[0]).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    Action::Ret(vlen as u64)
}

fn virtual_query(host: &mut dyn Host, files: &mut Files<'_>, addr: u64, buf_ptr: u64, buf_len: usize) -> Action {
    const MBI_SIZE: usize = 48;
    if buf_ptr == 0 || buf_len < MBI_SIZE {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let (base, abase, aprot, rsize, state, prot, ty) =
        files.mem.query_va(addr, &files.pe_sections[..files.pe_sec_count], files.pe_base);
    let mut mbi = [0u8; MBI_SIZE];
    mbi[0..8].copy_from_slice(&base.to_le_bytes());
    mbi[8..16].copy_from_slice(&abase.to_le_bytes());
    mbi[16..20].copy_from_slice(&aprot.to_le_bytes());
    mbi[24..32].copy_from_slice(&rsize.to_le_bytes());
    mbi[32..36].copy_from_slice(&state.to_le_bytes());
    mbi[36..40].copy_from_slice(&prot.to_le_bytes());
    mbi[40..44].copy_from_slice(&ty.to_le_bytes());
    if host.write_mem(buf_ptr, &mbi).is_err() {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    Action::Ret(MBI_SIZE as u64)
}

fn eq_ascii_icase(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(&x, &y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn get_module_handle(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64, is_ansi: bool) -> Action {
    if name_ptr == 0 {
        return Action::Ret(files.pe_base);
    }
    let mut name = [0u8; 128];
    let nlen = if is_ansi {
        crt::read_cstr(host, name_ptr, &mut name).unwrap_or(0)
    } else {
        let mut u = [0u16; 262];
        let Ok(ul) = read_u16_path(host, name_ptr, &mut u) else {
            return fail_bool(host, files, ERROR_MOD_NOT_FOUND);
        };
        let mut k = 0usize;
        for &c in &u[..ul] {
            if k < name.len() && c < 0x80 {
                name[k] = c as u8;
                k += 1;
            }
        }
        k
    };
    let s = &name[..nlen];
    if eq_ascii_icase(s, b"kernel32.dll")
        || eq_ascii_icase(s, b"kernel32")
        || eq_ascii_icase(s, b"msvcrt.dll")
        || eq_ascii_icase(s, b"msvcrt")
        || eq_ascii_icase(s, b"ntdll.dll")
    {
        return Action::Ret(STUB_DLL_RANGE.start);
    }
    if eq_ascii_icase(s, &files.exe_name_a[..files.exe_name_len]) {
        return Action::Ret(files.pe_base);
    }
    fail_bool(host, files, ERROR_MOD_NOT_FOUND)
}

fn get_module_filename(host: &mut dyn Host, files: &mut Files<'_>, hmod: u64, buf_ptr: u64, n_size: u32, wide: bool) -> Action {
    if buf_ptr == 0 || n_size == 0 || (hmod != 0 && hmod != files.pe_base) {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let src = &files.exe_name_a[..files.exe_name_len];
    let cap = (n_size as usize).saturating_sub(1);
    let take = src.len().min(cap);
    if wide {
        for (i, &b) in src[..take].iter().enumerate() {
            let _ = host.write_mem(buf_ptr + (i * 2) as u64, &(b as u16).to_le_bytes());
        }
        let _ = host.write_mem(buf_ptr + (take * 2) as u64, &0u16.to_le_bytes());
    } else {
        let _ = host.write_mem(buf_ptr, &src[..take]);
        let _ = host.write_mem(buf_ptr + take as u64, &[0]);
    }
    if src.len() > cap {
        set_err(host, files, ERROR_INSUFFICIENT_BUFFER);
        Action::Ret(n_size as u64)
    } else {
        Action::Ret(take as u64)
    }
}

fn mb_to_wc(host: &mut dyn Host, files: &mut Files<'_>, src: u64, cb_src: i32, dst: u64, cch_dst: i32) -> Action {
    if src == 0 || cb_src == 0 || cch_dst < 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let mut raw = [0u8; 512];
    let slen = if cb_src < 0 {
        let Ok(n) = crt::read_cstr(host, src, &mut raw) else {
            return fail_bool(host, files, ERROR_INVALID_PARAMETER);
        };
        if n < raw.len() { raw[n] = 0; }
        n + 1
    } else {
        let take = (cb_src as usize).min(raw.len());
        if host.read_mem(src, &mut raw[..take]).is_err() {
            return fail_bool(host, files, ERROR_INVALID_PARAMETER);
        }
        take
    };
    let mut u16_count = 0usize;
    let mut i = 0usize;
    while i < slen {
        let b0 = raw[i];
        let (cp, step) = if b0 < 0x80 {
            (b0 as u32, 1)
        } else if (b0 & 0xE0) == 0xC0 && i + 1 < slen && (raw[i + 1] & 0xC0) == 0x80 {
            ((((b0 & 0x1F) as u32) << 6) | ((raw[i + 1] & 0x3F) as u32), 2)
        } else if (b0 & 0xF0) == 0xE0 && i + 2 < slen && (raw[i + 1] & 0xC0) == 0x80 && (raw[i + 2] & 0xC0) == 0x80 {
            ((((b0 & 0x0F) as u32) << 12) | (((raw[i + 1] & 0x3F) as u32) << 6) | ((raw[i + 2] & 0x3F) as u32), 3)
        } else if (b0 & 0xF8) == 0xF0 && i + 3 < slen && (raw[i + 1] & 0xC0) == 0x80 && (raw[i + 2] & 0xC0) == 0x80 && (raw[i + 3] & 0xC0) == 0x80 {
            ((((b0 & 0x07) as u32) << 18) | (((raw[i + 1] & 0x3F) as u32) << 12) | (((raw[i + 2] & 0x3F) as u32) << 6) | ((raw[i + 3] & 0x3F) as u32), 4)
        } else {
            (b0 as u32, 1)
        };
        i += step;
        let pair: [u16; 2] = if cp >= 0x1_0000 && cp <= 0x10_FFFF {
            let v = cp - 0x1_0000;
            [(0xD800 + (v >> 10)) as u16, (0xDC00 + (v & 0x3FF)) as u16]
        } else {
            [cp as u16, 0]
        };
        let n_u16 = if cp >= 0x1_0000 && cp <= 0x10_FFFF { 2 } else { 1 };
        for &u in &pair[..n_u16] {
            if cch_dst > 0 {
                if u16_count >= cch_dst as usize {
                    return fail_bool(host, files, ERROR_INSUFFICIENT_BUFFER);
                }
                let _ = host.write_mem(dst + (u16_count * 2) as u64, &u.to_le_bytes());
            }
            u16_count += 1;
        }
    }
    Action::Ret(u16_count as u64)
}

fn wc_to_mb(host: &mut dyn Host, files: &mut Files<'_>, src: u64, cch_src: i32, dst: u64, cb_dst: i32) -> Action {
    if src == 0 || cch_src == 0 || cb_dst < 0 {
        return fail_bool(host, files, ERROR_INVALID_PARAMETER);
    }
    let mut units = [0u16; 262];
    let mut ulen = 0usize;
    let limit = if cch_src < 0 { units.len() } else { (cch_src as usize).min(units.len()) };
    while ulen < limit {
        let mut r = [0u8; 2];
        if host.read_mem(src + (ulen * 2) as u64, &mut r).is_err() {
            return fail_bool(host, files, ERROR_INVALID_PARAMETER);
        }
        let u = u16::from_le_bytes(r);
        units[ulen] = u;
        ulen += 1;
        if cch_src < 0 && u == 0 {
            break;
        }
    }
    let mut out_n = 0usize;
    for &u in &units[..ulen] {
        let mut enc = [0u8; 3];
        let n = if u < 0x80 {
            enc[0] = u as u8;
            1
        } else if u < 0x800 {
            enc[0] = 0xC0 | ((u >> 6) as u8);
            enc[1] = 0x80 | ((u & 0x3F) as u8);
            2
        } else {
            enc[0] = 0xE0 | ((u >> 12) as u8);
            enc[1] = 0x80 | (((u >> 6) & 0x3F) as u8);
            enc[2] = 0x80 | ((u & 0x3F) as u8);
            3
        };
        if cb_dst > 0 {
            if out_n + n > cb_dst as usize {
                return fail_bool(host, files, ERROR_INSUFFICIENT_BUFFER);
            }
            let _ = host.write_mem(dst + out_n as u64, &enc[..n]);
        }
        out_n += n;
    }
    Action::Ret(out_n as u64)
}

fn crt_getenv(host: &mut dyn Host, files: &mut Files<'_>, name_ptr: u64) -> Action {
    let mut name = [0u8; 260];
    let Ok(nlen) = crt::read_cstr(host, name_ptr, &mut name) else {
        return Action::Ret(0);
    };
    Action::Ret(env::lookup_a_va(files.env_p1, &name[..nlen]).unwrap_or(0))
}

fn crt_fopen(host: &mut dyn Host, files: &mut Files<'_>, path_ptr: u64, mode_ptr: u64) -> Action {
    let mut mode = [0u8; 16];
    let Ok(mlen) = crt::read_cstr(host, mode_ptr, &mut mode) else {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret(0);
    };
    let m = &mode[..mlen];
    let plus = m.contains(&b'+');
    let (access, disp, can_r, can_w, append) = if m.starts_with(b"r") {
        let acc = if plus { GENERIC_READ | GENERIC_WRITE } else { GENERIC_READ };
        (acc, 3u32, true, plus, false)
    } else if m.starts_with(b"w") {
        let acc = if plus { GENERIC_READ | GENERIC_WRITE } else { GENERIC_WRITE };
        (acc, 2u32, plus, true, false)
    } else if m.starts_with(b"a") {
        let acc = if plus { GENERIC_READ | GENERIC_WRITE } else { GENERIC_WRITE };
        (acc, 4u32, plus, true, true)
    } else {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret(0);
    };

    let Some(crt_slot) = (3..crt::MAX_CRT_FILES).find(|&i| !files.crt_files[i].open) else {
        crt::set_errno(host, crt::EMFILE);
        return Action::Ret(0);
    };
    let mut norm_buf = [0u8; 4096];
    let norm = match read_and_norm_path(host, path_ptr, true, &mut norm_buf) {
        Ok(p) => p,
        Err(e) => {
            crt::set_errno(host, crt::win_err_to_errno(e));
            return Action::Ret(0);
        }
    };
    let win_h = match create_file_inner(host, files, norm, access, disp) {
        Ok(h) => h,
        Err(e) => {
            crt::set_errno(host, crt::win_err_to_errno(e));
            return Action::Ret(0);
        }
    };
    if append {
        let _ = set_file_pointer_ex(host, files, win_h, 0, 0, 2);
    }
    files.crt_files[crt_slot] = crt::CrtFile {
        open: true,
        win_handle: win_h,
        can_read: can_r,
        can_write: can_w,
        append,
        eof: false,
        err: false,
    };
    Action::Ret(crt::file_ptr_for_slot(crt_slot))
}

fn crt_fclose(host: &mut dyn Host, files: &mut Files<'_>, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret((-1i64) as u64);
    };
    if !files.crt_files[slot].open {
        return Action::Ret((-1i64) as u64);
    }
    let wh = files.crt_files[slot].win_handle;
    files.crt_files[slot] = crt::CrtFile::default();
    if slot >= 3 {
        let _ = files.close_win_handle(wh);
    }
    Action::Ret(0)
}

fn crt_fread(host: &mut dyn Host, files: &mut Files<'_>, buf_ptr: u64, size: usize, count: usize, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret(0);
    };
    let cf = files.crt_files[slot];
    if !cf.open || !cf.can_read || size == 0 || count == 0 {
        return Action::Ret(0);
    }
    let Some(want) = size.checked_mul(count) else {
        return Action::Ret(0);
    };
    match read_file_inner(host, files, cf.win_handle, buf_ptr, want) {
        Ok(got) => {
            if got < want {
                files.crt_files[slot].eof = true;
            }
            Action::Ret((got / size) as u64)
        }
        Err(_) => {
            files.crt_files[slot].err = true;
            Action::Ret(0)
        }
    }
}

fn crt_fwrite(host: &mut dyn Host, files: &mut Files<'_>, buf_ptr: u64, size: usize, count: usize, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret(0);
    };
    let cf = files.crt_files[slot];
    if !cf.open || !cf.can_write || size == 0 || count == 0 {
        return Action::Ret(0);
    }
    let Some(want) = size.checked_mul(count) else {
        return Action::Ret(0);
    };
    if cf.append && cf.win_handle >= HANDLE_BASE {
        let _ = set_file_pointer_ex(host, files, cf.win_handle, 0, 0, 2);
    }
    match write_file_inner(host, files, cf.win_handle, buf_ptr, want) {
        Ok(done) => Action::Ret((done / size) as u64),
        Err(e) => {
            files.crt_files[slot].err = true;
            crt::set_errno(host, crt::win_err_to_errno(e));
            Action::Ret(0)
        }
    }
}

fn crt_fseek(host: &mut dyn Host, files: &mut Files<'_>, fptr: u64, offset: i64, whence: i32) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret((-1i64) as u64);
    };
    let cf = files.crt_files[slot];
    if !cf.open || cf.win_handle < HANDLE_BASE || !(0..=2).contains(&whence) {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret((-1i64) as u64);
    }
    let Action::Ret(ok) = set_file_pointer_ex(host, files, cf.win_handle, offset, 0, whence as u32) else {
        return Action::Ret((-1i64) as u64);
    };
    if ok == 1 {
        files.crt_files[slot].eof = false;
        Action::Ret(0)
    } else {
        crt::set_errno(host, crt::EINVAL);
        Action::Ret((-1i64) as u64)
    }
}

fn crt_ftell(host: &mut dyn Host, files: &mut Files<'_>, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret((-1i64) as u64);
    };
    let cf = files.crt_files[slot];
    if !cf.open || cf.win_handle < HANDLE_BASE {
        crt::set_errno(host, crt::EINVAL);
        return Action::Ret((-1i64) as u64);
    }
    if let Some(f) = files.slot_mut(cf.win_handle) {
        Action::Ret(f.pos as u64)
    } else {
        Action::Ret((-1i64) as u64)
    }
}

fn crt_write_bytes(host: &mut dyn Host, files: &mut Files<'_>, slot: usize, bytes: &[u8]) -> Result<(), ()> {
    let cf = files.crt_files[slot];
    if !cf.open || !cf.can_write {
        return Err(());
    }
    match cf.win_handle {
        2 | 3 => {
            let fd = if cf.win_handle == 2 { 1 } else { 2 };
            host.out(fd, bytes);
            Ok(())
        }
        h if h >= HANDLE_BASE => {
            if cf.append {
                let _ = set_file_pointer_ex(host, files, h, 0, 0, 2);
            }
            let f = files.slot_mut(h).ok_or(())?;
            let HandleKind::MemFile { id } = f.kind else {
                return Err(());
            };
            let pos = f.pos;
            fs::check_write_room(files.arena, id, pos, bytes.len()).map_err(|_| ())?;
            let w = fs::write_at(files.arena, id, pos, bytes).map_err(|_| ())?;
            if let Some(s) = files.slot_mut(h) {
                s.pos = pos + w;
            }
            Ok(())
        }
        _ => Err(()),
    }
}

fn crt_fputc(host: &mut dyn Host, files: &mut Files<'_>, ch: u8, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret((-1i64) as u64);
    };
    if crt_write_bytes(host, files, slot, &[ch]).is_ok() {
        Action::Ret(ch as u64)
    } else {
        files.crt_files[slot].err = true;
        Action::Ret((-1i64) as u64)
    }
}

fn crt_fputs(host: &mut dyn Host, files: &mut Files<'_>, str_ptr: u64, fptr: u64, newline: bool) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret((-1i64) as u64);
    };
    let mut buf = [0u8; 1024];
    let Ok(n) = crt::read_cstr(host, str_ptr, &mut buf) else {
        return Action::Ret((-1i64) as u64);
    };
    if crt_write_bytes(host, files, slot, &buf[..n]).is_err() {
        files.crt_files[slot].err = true;
        return Action::Ret((-1i64) as u64);
    }
    if newline && crt_write_bytes(host, files, slot, b"\n").is_err() {
        files.crt_files[slot].err = true;
        return Action::Ret((-1i64) as u64);
    }
    Action::Ret(0)
}

fn crt_vfprintf(host: &mut dyn Host, files: &mut Files<'_>, fptr: u64, fmt_ptr: u64, va: crt::VaSource) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret((-1i64) as u64);
    };
    let cf = files.crt_files[slot];
    if !cf.open || !cf.can_write {
        return Action::Ret((-1i64) as u64);
    }
    let mut out = [0u8; 2048];
    let Ok((total, olen)) = crt::format_va(host, fmt_ptr, va, &mut out) else {
        files.crt_files[slot].err = true;
        return Action::Ret((-1i64) as u64);
    };
    if olen > 0 && crt_write_bytes(host, files, slot, &out[..olen]).is_err() {
        files.crt_files[slot].err = true;
        return Action::Ret((-1i64) as u64);
    }
    Action::Ret(total as u64)
}

fn crt_vsnprintf(host: &mut dyn Host, dst_ptr: u64, cap: usize, fmt_ptr: u64, va: crt::VaSource) -> Action {
    let mut out = [0u8; 2048];
    let Ok((total, olen)) = crt::format_va(host, fmt_ptr, va, &mut out) else {
        return Action::Ret((-1i64) as u64);
    };
    if dst_ptr != 0 && cap > 0 {
        let copy_n = olen.min(cap.saturating_sub(1));
        if copy_n > 0 && host.write_mem(dst_ptr, &out[..copy_n]).is_err() {
            return Action::Ret((-1i64) as u64);
        }
        let _ = host.write_mem(dst_ptr + copy_n as u64, &[0]);
    }
    Action::Ret(total as u64)
}

fn crt_fgets(host: &mut dyn Host, files: &mut Files<'_>, dst_ptr: u64, n_max: i32, fptr: u64) -> Action {
    let Some(slot) = crt::file_slot_from_ptr(fptr) else {
        return Action::Ret(0);
    };
    let cf = files.crt_files[slot];
    if !cf.open || !cf.can_read || n_max <= 0 || dst_ptr == 0 {
        return Action::Ret(0);
    }
    if n_max == 1 {
        let _ = host.write_mem(dst_ptr, &[0]);
        return Action::Ret(dst_ptr);
    }
    let mut count = 0usize;
    let limit = (n_max - 1) as usize;
    while count < limit {
        let mut b = [0u8; 1];
        let got = match cf.win_handle {
            1 => {
                if files.stdin_pos < files.stdin_data.len() {
                    b[0] = files.stdin_data[files.stdin_pos];
                    files.stdin_pos += 1;
                    1
                } else {
                    0
                }
            }
            h if h >= HANDLE_BASE => {
                let Some((kind, pos)) = files.slot_mut(h).map(|f| (f.kind, f.pos)) else {
                    break;
                };
                let n = match kind {
                    HandleKind::BundleFile { data } => {
                        if pos < data.len() {
                            b[0] = data[pos];
                            1
                        } else {
                            0
                        }
                    }
                    HandleKind::MemFile { id } => fs::read_at(files.arena, id, pos, &mut b),
                };
                if n > 0 {
                    if let Some(s) = files.slot_mut(h) {
                        s.pos += 1;
                    }
                }
                n
            }
            _ => 0,
        };
        if got == 0 {
            files.crt_files[slot].eof = true;
            break;
        }
        if host.write_mem(dst_ptr + count as u64, &b).is_err() {
            return Action::Ret(0);
        }
        count += 1;
        if b[0] == b'\n' {
            break;
        }
    }
    if count == 0 {
        return Action::Ret(0);
    }
    let _ = host.write_mem(dst_ptr + count as u64, &[0]);
    Action::Ret(dst_ptr)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    struct FakeArena(Option<Vec<u8>>);
    impl fs::Arena for FakeArena {
        fn get(&mut self) -> Option<&mut [u8]> {
            self.0.as_deref_mut()
        }
        fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]> {
            if self.0.is_none() {
                self.0 = Some(std::vec![0u8; min_bytes]);
            }
            self.0.as_deref_mut()
        }
    }

    struct FakeHost {
        mem: BTreeMap<u64, u8>,
        mapped: BTreeMap<u64, u64>,
        max_bytes: usize,
        used_bytes: usize,
        out1: Vec<u8>,
        out2: Vec<u8>,
        last_error: u32,
        notes: Vec<Vec<u8>>,
    }

    impl FakeHost {
        fn new() -> Self {
            Self::with_limit(16 << 20)
        }
        fn with_limit(max_bytes: usize) -> Self {
            Self {
                mem: BTreeMap::new(),
                mapped: BTreeMap::new(),
                max_bytes,
                used_bytes: 0,
                out1: Vec::new(),
                out2: Vec::new(),
                last_error: 0,
                notes: Vec::new(),
            }
        }
        fn put(&mut self, addr: u64, bytes: &[u8]) {
            for (i, &b) in bytes.iter().enumerate() {
                self.mem.insert(addr + i as u64, b);
            }
        }
        fn put_u16_str(&mut self, addr: u64, units: &[u16]) {
            for (i, &u) in units.iter().enumerate() {
                self.put(addr + (i * 2) as u64, &u.to_le_bytes());
            }
            self.put(addr + (units.len() * 2) as u64, &0u16.to_le_bytes());
        }
        fn get_u32(&self, addr: u64) -> u32 {
            let mut b = [0u8; 4];
            for i in 0..4 {
                b[i] = *self.mem.get(&(addr + i as u64)).unwrap();
            }
            u32::from_le_bytes(b)
        }
        fn get_u64(&self, addr: u64) -> u64 {
            let mut b = [0u8; 8];
            for i in 0..8 {
                b[i] = *self.mem.get(&(addr + i as u64)).unwrap();
            }
            u64::from_le_bytes(b)
        }
        fn get_bytes(&self, addr: u64, len: usize) -> Vec<u8> {
            (0..len).map(|i| *self.mem.get(&(addr + i as u64)).unwrap()).collect()
        }
    }

    impl Host for FakeHost {
        fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
            for (i, dst) in buf.iter_mut().enumerate() {
                *dst = *self.mem.get(&(addr + i as u64)).ok_or(())?;
            }
            Ok(())
        }
        fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
            for (i, &b) in buf.iter().enumerate() {
                self.mem.entry(addr + i as u64).or_insert(0);
                *self.mem.get_mut(&(addr + i as u64)).unwrap() = b;
            }
            Ok(())
        }
        fn out(&mut self, fd: u8, bytes: &[u8]) {
            if fd == 1 {
                self.out1.extend_from_slice(bytes);
            } else {
                self.out2.extend_from_slice(bytes);
            }
        }
        fn set_last_error(&mut self, err: u32) -> Result<(), ()> {
            self.last_error = err;
            Ok(())
        }
        fn note(&mut self, line: &[u8]) {
            self.notes.push(line.to_vec());
        }
        fn map_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
            if self.used_bytes + len as usize > self.max_bytes {
                return Err(-6);
            }
            for i in 0..(len / 4096) {
                let p = addr + i * 4096;
                self.mapped.insert(p, prot);
                for k in 0..4096 {
                    self.mem.insert(p + k, 0);
                }
            }
            self.used_bytes += len as usize;
            Ok(())
        }
        fn unmap_mem(&mut self, addr: u64, len: u64) -> Result<(), i64> {
            for i in 0..(len / 4096) {
                let p = addr + i * 4096;
                if let Some(old) = self.mapped.remove(&p) {
                    if old != 0 {
                        self.used_bytes -= 4096;
                    }
                }
            }
            Ok(())
        }
        fn protect_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
            for i in 0..(len / 4096) {
                let p = addr + i * 4096;
                let cur = *self.mapped.get(&p).ok_or(-5i64)?;
                if prot & !cur != 0 {
                    return Err(-1);
                }
                if prot == 0 && cur != 0 {
                    self.used_bytes -= 4096;
                }
                self.mapped.insert(p, prot);
            }
            Ok(())
        }
        fn clock_ns(&mut self) -> u64 {
            123_456_000
        }
        fn utc_now(&mut self) -> Result<(u64, u32, u32), ()> {
            Ok((1_760_000_000, 0, 0))
        }
        fn sleep_ms(&mut self, _ms: u64) {}
    }

    fn cpio_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let namesize = name.len() + 1;
        let h = std::format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            1, mode, 0, 0, 1, 0, data.len(), 0, 0, 0, 0, namesize, 0
        );
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    fn test_bundle() -> Vec<u8> {
        let mut a = Vec::new();
        cpio_entry(&mut a, "data", 0o040755, b"");
        cpio_entry(&mut a, "data/greeting.txt", 0o100644, b"Habari\n");
        cpio_entry(&mut a, "daraja/stdin", 0o100644, b"in");
        cpio_entry(&mut a, "TRAILER!!!", 0, b"");
        a
    }

    #[test]
    fn rip_guard_enforces_stub_range_boundaries() {
        let end = STUB_DLL_RANGE.start + 0x200;
        assert!(!stub_rip_ok(STUB_DLL_RANGE.start, end));
        assert!(!stub_rip_ok(STUB_DLL_RANGE.start + 1, end));
        assert!(stub_rip_ok(STUB_DLL_RANGE.start + 2, end));
        assert!(stub_rip_ok(end, end));
        assert!(!stub_rip_ok(end + 1, end));
        assert!(!stub_rip_ok(0x100_0040_1020, end));
    }

    #[test]
    fn readfile_eof_lasterror_and_createfilew_rules() {
        let ar = test_bundle();
        let mut arena = FakeArena(None);
        let mut files = Files::new(&ar, &mut arena);
        let mut host = FakeHost::new();

        let rsp = 0x100_3FFF_E000u64;
        host.put(rsp + 0x38, &0u64.to_le_bytes());
        host.put(0x2000, &[0u8; 64]);
        host.put(0x3000, &[0u8; 4]);

        let p_greet: Vec<u16> = r"data\greeting.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_greet);
        let h_greet = match handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp) {
            Action::Ret(h) => h,
            _ => panic!("expected handle"),
        };
        assert!(h_greet >= HANDLE_BASE);
        assert_eq!(host.last_error, 0);

        assert_eq!(handle(&mut host, &mut files, WIN_READ_FILE, [h_greet, 0x2000, 64, 0x3000, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u32(0x3000), 7);
        assert_eq!(host.get_bytes(0x2000, 7), b"Habari\n");

        assert_eq!(handle(&mut host, &mut files, WIN_READ_FILE, [h_greet, 0x2000, 64, 0x3000, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u32(0x3000), 0);
        assert_eq!(handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [h_greet, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        assert_eq!(handle(&mut host, &mut files, WIN_GET_STD_HANDLE, [0, 0, 0, 0, 0, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_INVALID_PARAMETER);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_STD_HANDLE, [STD_OUTPUT_HANDLE as u64, 0, 0, 0, 0, 0], rsp), Action::Ret(2));
        assert_eq!(host.last_error, ERROR_INVALID_PARAMETER);

        let p_tmp: Vec<u16> = r"tmp\w0.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_tmp);
        let h_w = match handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, (GENERIC_WRITE | GENERIC_READ) as u64, 0, 0, 2, 0], rsp) {
            Action::Ret(h) => h,
            _ => panic!("expected handle"),
        };
        assert_ne!(h_w, INVALID_HANDLE_VALUE);
        assert_eq!(host.last_error, 0);
        assert_eq!(handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [h_w, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        let h_w2 = match handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 4, 0], rsp) {
            Action::Ret(h) => h,
            _ => panic!("expected handle"),
        };
        assert_ne!(h_w2, INVALID_HANDLE_VALUE);
        assert_eq!(host.last_error, ERROR_ALREADY_EXISTS);
        assert_eq!(handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [h_w2, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(h_w2));
        assert_eq!(handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [h_w2, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        host.put_u16_str(0x1000, &p_greet);
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_WRITE as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_ACCESS_DENIED);

        host.put_u16_str(0x1000, &r"tmp\..\data\greeting.txt".encode_utf16().collect::<Vec<u16>>());
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_PATH_NOT_FOUND);

        host.put_u16_str(0x1000, &r"C:\tmp\x.txt".encode_utf16().collect::<Vec<u16>>());
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_INVALID_NAME);

        host.put_u16_str(0x1000, &[b't' as u16, 0xD800]);
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_INVALID_NAME);

        host.put(rsp + 0x38, &1u64.to_le_bytes());
        host.put_u16_str(0x1000, &p_tmp);
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_INVALID_PARAMETER);
    }

    #[test]
    fn writefile_multichunk_disk_full_is_atomic() {
        let ar = test_bundle();
        let mut arena = FakeArena(None);
        let mut files = Files::new(&ar, &mut arena);
        let mut host = FakeHost::new();

        let rsp = 0x100_3FFF_E000u64;
        host.put(rsp + 0x38, &0u64.to_le_bytes());
        host.put(0x3000, &[0u8; 4]);

        let p_fill: Vec<u16> = r"tmp\fill.bin".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_fill);
        let Action::Ret(h_fill) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, (GENERIC_WRITE | GENERIC_READ) as u64, 0, 0, 2, 0], rsp) else {
            panic!("expected fill handle");
        };

        let fill_bytes = fs::DATA_CAP - 600;
        let fill_buf = std::vec![0x41u8; 65536];
        host.put(0x10000, &fill_buf);
        let mut remaining = fill_bytes;
        while remaining > 0 {
            let chunk = remaining.min(fill_buf.len());
            assert_eq!(
                handle(&mut host, &mut files, WIN_WRITE_FILE, [h_fill, 0x10000, chunk as u64, 0x3000, 0, 0], rsp),
                Action::Ret(1)
            );
            assert_eq!(host.get_u32(0x3000), chunk as u32);
            remaining -= chunk;
        }
        assert_eq!(handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [h_fill, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        let p_target: Vec<u16> = r"tmp\target.bin".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_target);
        let Action::Ret(h_t) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, (GENERIC_WRITE | GENERIC_READ) as u64, 0, 0, 2, 0], rsp) else {
            panic!("expected target handle");
        };
        let seed = [0x5Au8; 16];
        host.put(0x2000, &seed);
        assert_eq!(handle(&mut host, &mut files, WIN_WRITE_FILE, [h_t, 0x2000, seed.len() as u64, 0x3000, 0, 0], rsp), Action::Ret(1));

        let big = [0x77u8; 1024];
        host.put(0x4000, &big);
        assert_eq!(handle(&mut host, &mut files, WIN_WRITE_FILE, [h_t, 0x4000, big.len() as u64, 0x3000, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_DISK_FULL);
        assert_eq!(host.get_u32(0x3000), 0);

        let slot_id = match files.slot_mut(h_t).unwrap().kind {
            HandleKind::MemFile { id } => id,
            _ => panic!("expected mem file"),
        };
        assert_eq!(files.slot_mut(h_t).unwrap().pos, seed.len());
        let mut check = [0u8; 32];
        assert_eq!(fs::read_at(files.arena, slot_id, 0, &mut check), seed.len());
        assert_eq!(&check[..seed.len()], &seed);
    }

    #[test]
    fn w1a_heap_valloc_wx_env_seek_delete_attrs_and_crt_stdio() {
        let ar = test_bundle();
        let mut arena = FakeArena(None);
        let mut p0 = [0u8; 4096];
        let mut p1 = [0u8; 4096];
        let layout = env::build(Some(b"AFRI_KEY=karibu\n"), b"test.exe\0arg1\0", &mut p0, &mut p1);
        let mut files = Files::new_with_env(&ar, &mut arena, &p0, &p1, layout);
        let mut host = FakeHost::with_limit(512 * 1024);
        let rsp = 0x100_3FFF_E000u64;
        host.put(rsp + 0x38, &0u64.to_le_bytes());

        // 1. GetProcessHeap & HeapAlloc/ReAlloc/Free/Size
        assert_eq!(handle(&mut host, &mut files, WIN_GET_PROCESS_HEAP, [0; 6], rsp), Action::Ret(PROCESS_HEAP_HANDLE));
        let Action::Ret(p) = handle(&mut host, &mut files, WIN_HEAP_ALLOC, [PROCESS_HEAP_HANDLE, mem::HEAP_ZERO_MEMORY as u64, 64, 0, 0, 0], rsp) else {
            panic!("HeapAlloc failed");
        };
        assert_ne!(p, 0);
        assert_eq!(handle(&mut host, &mut files, WIN_HEAP_SIZE, [PROCESS_HEAP_HANDLE, 0, p, 0, 0, 0], rsp), Action::Ret(64));
        assert_eq!(handle(&mut host, &mut files, WIN_HEAP_FREE, [PROCESS_HEAP_HANDLE, 0, p, 0, 0, 0], rsp), Action::Ret(1));

        // 2. VirtualAlloc W^X refusal (ERROR_ACCESS_DENIED = 5)
        assert_eq!(
            handle(&mut host, &mut files, WIN_VIRTUAL_ALLOC, [0, 4096, (mem::MEM_RESERVE | mem::MEM_COMMIT) as u64, mem::PAGE_EXECUTE_READWRITE as u64, 0, 0], rsp),
            Action::Ret(0)
        );
        assert_eq!(host.last_error, ERROR_ACCESS_DENIED);

        // 3. GetEnvironmentVariableW
        let q: Vec<u16> = "afri_key".encode_utf16().collect();
        host.put_u16_str(0x1000, &q);
        host.put(0x2000, &[0u8; 32]);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_ENV_VAR_W, [0x1000, 0x2000, 16, 0, 0, 0], rsp), Action::Ret(6));
        assert_eq!(host.get_bytes(0x2000, 14), "karibu\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect::<Vec<u8>>());

        // 4. SetFilePointerEx & negative seek refusal
        let p_greet: Vec<u16> = r"data\greeting.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_greet);
        let Action::Ret(hg) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp) else {
            panic!("open greet");
        };
        host.put(0x3000, &[0u8; 8]);
        assert_eq!(handle(&mut host, &mut files, WIN_SET_FILE_POINTER_EX, [hg, (-1i64) as u64, 0x3000, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_NEGATIVE_SEEK);
        assert_eq!(handle(&mut host, &mut files, WIN_SET_FILE_POINTER_EX, [hg, 2, 0x3000, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u64(0x3000), 2);
        let _ = handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [hg, 0, 0, 0, 0, 0], rsp);

        // 5. DeleteFileW read-only refusal + GetFileAttributesW
        assert_eq!(handle(&mut host, &mut files, WIN_DELETE_FILE_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_ACCESS_DENIED);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_ATTRS_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(FILE_ATTRIBUTE_READONLY as u64));

        let p_tmp: Vec<u16> = r"tmp\del.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_tmp);
        let Action::Ret(ht) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_WRITE as u64, 0, 0, 2, 0], rsp) else {
            panic!("create tmp");
        };
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_ATTRS_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(FILE_ATTRIBUTE_NORMAL as u64));
        let _ = handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [ht, 0, 0, 0, 0, 0], rsp);
        assert_eq!(handle(&mut host, &mut files, WIN_DELETE_FILE_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_ATTRS_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(INVALID_FILE_ATTRIBUTES));
        assert_eq!(host.last_error, ERROR_FILE_NOT_FOUND);
    }

    #[test]
    fn w1a_crt_fopen_fprintf_snprintf_and_tls() {
        let ar = test_bundle();
        let mut arena = FakeArena(None);
        let mut p0 = [0u8; 4096];
        let mut p1 = [0u8; 4096];
        let layout = env::build(Some(b"AFRI_KEY=karibu\n"), b"test.exe\0", &mut p0, &mut p1);
        let mut files = Files::new_with_env(&ar, &mut arena, &p0, &p1, layout);
        let mut host = FakeHost::new();
        let rsp = 0x100_3FFF_E000u64;

        // 1. TLS alloc / set / get / free
        let Action::Ret(slot) = handle(&mut host, &mut files, WIN_TLS_ALLOC, [0; 6], rsp) else {
            panic!("TlsAlloc failed");
        };
        assert!(slot < 64);
        assert_eq!(handle(&mut host, &mut files, WIN_TLS_SET_VALUE, [slot, 0xCAFE_BABEu64, 0, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(handle(&mut host, &mut files, WIN_TLS_GET_VALUE, [slot, 0, 0, 0, 0, 0], rsp), Action::Ret(0xCAFE_BABEu64));
        assert_eq!(handle(&mut host, &mut files, WIN_TLS_FREE, [slot, 0, 0, 0, 0, 0], rsp), Action::Ret(1));

        // 2. printf / snprintf formatting
        host.put(0x1000, b"val=%d str=%s\0");
        host.put(0x1100, b"w1a\0");
        host.put(0x1200, &[0u8; 64]);
        host.put(0x1300, &42u64.to_le_bytes());
        host.put(0x1308, &0x1100u64.to_le_bytes());
        let Action::Ret(slen) = handle(&mut host, &mut files, CRT_VSNPRINTF, [0x1200, 64, 0x1000, 0x1300, 0, 0], rsp) else {
            panic!("vsnprintf");
        };
        assert_eq!(slen, 14);
        assert_eq!(host.get_bytes(0x1200, 14), b"val=42 str=w1a");
        assert_eq!(handle(&mut host, &mut files, CRT_PRINTF, [0x1000, 7, 0x1100, 0, 0, 0], rsp), Action::Ret(13));
        assert_eq!(host.out1, b"val=7 str=w1a");

        // 3. fopen / fwrite / fseek / ftell / fread / fclose / remove
        host.put(0x2000, b"tmp/crt.txt\0");
        host.put(0x2020, b"wb+\0");
        let Action::Ret(fp) = handle(&mut host, &mut files, CRT_FOPEN, [0x2000, 0x2020, 0, 0, 0, 0], rsp) else {
            panic!("fopen");
        };
        assert_ne!(fp, 0);
        host.put(0x2100, b"hello-crt");
        assert_eq!(handle(&mut host, &mut files, CRT_FWRITE, [0x2100, 1, 9, fp, 0, 0], rsp), Action::Ret(9));
        assert_eq!(handle(&mut host, &mut files, CRT_FTELL, [fp, 0, 0, 0, 0, 0], rsp), Action::Ret(9));
        assert_eq!(handle(&mut host, &mut files, CRT_FSEEK, [fp, 0, crt::SEEK_SET as u64, 0, 0, 0], rsp), Action::Ret(0));
        host.put(0x2200, &[0u8; 16]);
        assert_eq!(handle(&mut host, &mut files, CRT_FREAD, [0x2200, 1, 9, fp, 0, 0], rsp), Action::Ret(9));
        assert_eq!(host.get_bytes(0x2200, 9), b"hello-crt");
        assert_eq!(handle(&mut host, &mut files, CRT_FCLOSE, [fp, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(handle(&mut host, &mut files, CRT_REMOVE, [0x2000, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
    }

    #[test]
    fn w1b_get_file_size_ex_work_dir_and_path_confinement() {
        let mut ar = test_bundle();
        // Put an out-of-scope secret entry into the archive to prove confinement checks run BEFORE lookup.
        let pos = ar.len();
        ar.truncate(pos - 124); // strip TRAILER!!! (header 110 + "TRAILER!!!\0" 11 -> padded 124)
        cpio_entry(&mut ar, "etc/afrihost/site.conf", 0o100644, b"secret");
        cpio_entry(&mut ar, "TRAILER!!!", 0, b"");

        let mut arena = FakeArena(None);
        let mut files = Files::new(&ar, &mut arena);
        let mut host = FakeHost::new();
        let rsp = 0x100_3FFF_E000u64;
        host.put(rsp + 0x38, &0u64.to_le_bytes());

        // 1. GetFileSizeEx on bundle file and /work file + invalid/std handle checks.
        let p_greet: Vec<u16> = r"data\greeting.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_greet);
        let Action::Ret(hg) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp) else {
            panic!("open data\\greeting.txt");
        };
        host.put(0x3000, &[0xFFu8; 8]);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [hg, 0x3000, 0, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u64(0x3000), 7);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [hg, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_INVALID_PARAMETER);
        for bad_h in [0u64, 1, 2, 3, 99] {
            assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [bad_h, 0x3000, 0, 0, 0, 0], rsp), Action::Ret(0));
            assert_eq!(host.last_error, ERROR_INVALID_HANDLE);
        }
        let _ = handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [hg, 0, 0, 0, 0, 0], rsp);

        // /work create, write, GetFileSizeEx, seek from FILE_END, close.
        let p_work: Vec<u16> = r"work\w1b.dat".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_work);
        let Action::Ret(hw) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, (GENERIC_WRITE | GENERIC_READ) as u64, 0, 0, 2, 0], rsp) else {
            panic!("open work\\w1b.dat");
        };
        host.put(0x2000, b"Daraja-W1b!");
        host.put(0x2800, &[0u8; 4]);
        assert_eq!(handle(&mut host, &mut files, WIN_WRITE_FILE, [hw, 0x2000, 11, 0x2800, 0, 0], rsp), Action::Ret(1));
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [hw, 0x3000, 0, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u64(0x3000), 11);
        assert_eq!(handle(&mut host, &mut files, WIN_SET_FILE_POINTER_EX, [hw, (-20i64) as u64, 0x3000, 2, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_NEGATIVE_SEEK);
        let _ = handle(&mut host, &mut files, WIN_CLOSE_HANDLE, [hw, 0, 0, 0, 0, 0], rsp);

        // 2. Deterministic ERROR_ACCESS_DENIED (5) on out-of-scope paths (even if absent or present in archive).
        for denied in [r"\system\secret", r"\etc\afrihost\site.conf", r"\daraja\stdin", r"sibling\secret.txt"] {
            let u: Vec<u16> = denied.encode_utf16().collect();
            host.put_u16_str(0x1000, &u);
            assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
            assert_eq!(host.last_error, ERROR_ACCESS_DENIED);
            assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_ATTRS_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(INVALID_FILE_ATTRIBUTES));
            assert_eq!(host.last_error, ERROR_ACCESS_DENIED);
            assert_eq!(handle(&mut host, &mut files, WIN_DELETE_FILE_W, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
            assert_eq!(host.last_error, ERROR_ACCESS_DENIED);
        }

        // 3. Invalid names -> 123; traversal -> 3.
        for bad in [r"C:\Windows\win.ini", r"\\server\share\x", r"tmp\a:stream", r"tmp\a*b"] {
            let u: Vec<u16> = bad.encode_utf16().collect();
            host.put_u16_str(0x1000, &u);
            assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
            assert_eq!(host.last_error, ERROR_INVALID_NAME);
        }
        let esc: Vec<u16> = r"..\secret".encode_utf16().collect();
        host.put_u16_str(0x1000, &esc);
        assert_eq!(handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp), Action::Ret(INVALID_HANDLE_VALUE));
        assert_eq!(host.last_error, ERROR_PATH_NOT_FOUND);
    }

    #[test]
    fn w14_get_file_size_ex_preserves_out_on_invalid_handle() {
        let ar = test_bundle();
        let mut arena = FakeArena(None);
        let mut files = Files::new(&ar, &mut arena);
        let mut host = FakeHost::new();
        let rsp = 0x100_3FFF_E000u64;
        let sentinel = 0xDEAD_BEEF_CAFE_BABEu64;
        for bad_h in [0u64, 1, 2, 3, 42] {
            host.put(0x3000, &sentinel.to_le_bytes());
            assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [bad_h, 0x3000, 0, 0, 0, 0], rsp), Action::Ret(0));
            assert_eq!(host.last_error, ERROR_INVALID_HANDLE);
            assert_eq!(host.get_u64(0x3000), sentinel);
        }
        // Null out_ptr on valid handle returns ERROR_INVALID_PARAMETER; valid out_ptr returns file size.
        host.put(rsp + 0x38, &0u64.to_le_bytes());
        let p_greet: Vec<u16> = r"data\greeting.txt".encode_utf16().collect();
        host.put_u16_str(0x1000, &p_greet);
        let Action::Ret(hg) = handle(&mut host, &mut files, WIN_CREATE_FILE_W, [0x1000, GENERIC_READ as u64, 0, 0, 3, 0], rsp) else {
            panic!("open data\\greeting.txt");
        };
        assert!(hg >= HANDLE_BASE);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [hg, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.last_error, ERROR_INVALID_PARAMETER);
        assert_eq!(handle(&mut host, &mut files, WIN_GET_FILE_SIZE_EX, [hg, 0x3000, 0, 0, 0, 0], rsp), Action::Ret(1));
        assert_eq!(host.get_u64(0x3000), 7);
    }
}
