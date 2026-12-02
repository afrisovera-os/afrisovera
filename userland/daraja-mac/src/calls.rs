//! Personality 3 (`Stage M1`, AFR-0001 7.11) clean-room POSIX / BSD / `libSystem` call handler for `daraja-mac`.
//! Written strictly from System V AMD64 ABI and POSIX/BSD specifications.

use crate::{cpio, crt, env, fs, mem, STUB_DATA_ERRNO, STUB_DYLIB_RANGE};

pub const MAC_EXIT: u64 = 0x3001;
pub const MAC_ABORT: u64 = 0x3002;
pub const MAC_OPEN: u64 = 0x3003;
pub const MAC_READ: u64 = 0x3004;
pub const MAC_WRITE: u64 = 0x3005;
pub const MAC_LSEEK: u64 = 0x3006;
pub const MAC_CLOSE: u64 = 0x3007;
pub const MAC_FSTAT: u64 = 0x3008;
pub const MAC_UNLINK: u64 = 0x3009;
pub const MAC_GETCWD: u64 = 0x300A;
pub const MAC_GETENV: u64 = 0x300B;
pub const MAC_PUTS: u64 = 0x300C;
pub const MAC_PUTCHAR: u64 = 0x300D;
pub const MAC_PRINTF: u64 = 0x300E;
pub const MAC_FPRINTF: u64 = 0x300F;
pub const MAC_SNPRINTF: u64 = 0x3010;
pub const MAC_FOPEN: u64 = 0x3011;
pub const MAC_FCLOSE: u64 = 0x3012;
pub const MAC_FREAD: u64 = 0x3013;
pub const MAC_FWRITE: u64 = 0x3014;
pub const MAC_FSEEK: u64 = 0x3015;
pub const MAC_FTELL: u64 = 0x3016;
pub const MAC_FFLUSH: u64 = 0x3017;
pub const MAC_MALLOC: u64 = 0x3018;
pub const MAC_CALLOC: u64 = 0x3019;
pub const MAC_REALLOC: u64 = 0x301A;
pub const MAC_FREE: u64 = 0x301B;
pub const MAC_MMAP: u64 = 0x301C;
pub const MAC_MPROTECT: u64 = 0x301D;
pub const MAC_MUNMAP: u64 = 0x301E;
pub const MAC_CLOCK_GETTIME: u64 = 0x301F;
pub const MAC_MACH_TIMEBASE: u64 = 0x3020;
pub const MAC_MACH_ABS_TIME: u64 = 0x3021;
pub const MAC_ARC4RANDOM_BUF: u64 = 0x3022;
pub const MAC_REMOVE: u64 = 0x3023;

pub const EPERM: i32 = 1;
pub const ENOENT: i32 = 2;
pub const EBADF: i32 = 9;
pub const ENOMEM: i32 = 12;
pub const EACCES: i32 = 13;
pub const EFAULT: i32 = 14;
pub const EINVAL: i32 = 22;
pub const EMFILE: i32 = 24;
pub const ENOSPC: i32 = 28;
pub const ERANGE: i32 = 34;

// macOS <fcntl.h> open flags (x86-64 Darwin)
const O_ACCMODE: u32 = 0x0003;
const O_RDONLY: u32 = 0x0000;
const O_WRONLY: u32 = 0x0001;
const O_RDWR: u32 = 0x0002;
const O_APPEND: u32 = 0x0008;
const O_CREAT: u32 = 0x0200;
const O_TRUNC: u32 = 0x0400;

const MAX_FDS: usize = 32;
const FD_BASE: i32 = 3;
const CHUNK: usize = 512;

pub trait Host {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()>;
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()>;
    fn out(&mut self, fd: u8, bytes: &[u8]);
    fn map_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn unmap_mem(&mut self, addr: u64, len: u64) -> Result<(), i64>;
    fn protect_mem(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn clock_ns(&mut self) -> u64;
    fn utc_now(&mut self) -> Result<(u64, u32, u32), ()>;
    fn fill_random(&mut self, buf: &mut [u8]) -> bool;
}

struct HostMapper<'a>(&'a mut dyn Host);

impl mem::Mapper for HostMapper<'_> {
    fn map(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> { self.0.map_mem(addr, len, prot) }
    fn unmap(&mut self, addr: u64, len: u64) -> Result<(), i64> { self.0.unmap_mem(addr, len) }
    fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> { self.0.protect_mem(addr, len, prot) }
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> { self.0.read_mem(addr, buf) }
    fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> { self.0.write_mem(addr, buf) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ret(u64),
    Exit(u64),
}

#[derive(Clone, Copy)]
enum FdKind<'a> {
    BundleFile { data: &'a [u8] },
    MemFile { id: u16 },
}

#[derive(Clone, Copy)]
struct OpenFd<'a> {
    kind: FdKind<'a>,
    pos: usize,
    can_read: bool,
    can_write: bool,
    append: bool,
}

#[cfg(test)]
static EMPTY_PAGE: [u8; 4096] = [0u8; 4096];

pub struct State<'a> {
    ar: &'a [u8],
    arena: &'a mut dyn fs::Arena,
    stdin_data: &'a [u8],
    stdin_pos: usize,
    fds: [Option<OpenFd<'a>>; MAX_FDS],
    pub mem: mem::MemManager,
    env_p0: &'a [u8; 4096],
    env_p1: &'a [u8; 4096],
    crt_files: [crt::CrtFile; crt::MAX_CRT_FILES],
}

impl<'a> State<'a> {
    #[cfg(test)]
    pub fn new(ar: &'a [u8], arena: &'a mut dyn fs::Arena) -> Self {
        Self::new_with_env(ar, arena, &EMPTY_PAGE, &EMPTY_PAGE)
    }

    pub fn new_with_env(
        ar: &'a [u8],
        arena: &'a mut dyn fs::Arena,
        env_p0: &'a [u8; 4096],
        env_p1: &'a [u8; 4096],
    ) -> Self {
        let stdin_data = match cpio::find(ar, b"daraja/stdin") {
            Some(cpio::Entry::File(d)) => d,
            _ => &[],
        };
        let mut crt_files = [crt::CrtFile::default(); crt::MAX_CRT_FILES];
        crt_files[0] = crt::CrtFile { open: true, fd: 0, can_read: true, ..Default::default() };
        crt_files[1] = crt::CrtFile { open: true, fd: 1, can_write: true, ..Default::default() };
        crt_files[2] = crt::CrtFile { open: true, fd: 2, can_write: true, ..Default::default() };
        Self {
            ar,
            arena,
            stdin_data,
            stdin_pos: 0,
            fds: [None; MAX_FDS],
            mem: mem::MemManager::new(),
            env_p0,
            env_p1,
            crt_files,
        }
    }

    fn alloc_fd(&mut self, f: OpenFd<'a>) -> Option<i32> {
        let idx = self.fds.iter().position(|s| s.is_none())?;
        self.fds[idx] = Some(f);
        Some(FD_BASE + idx as i32)
    }

    fn fd_mut(&mut self, fd: i32) -> Option<&mut OpenFd<'a>> {
        if fd < FD_BASE {
            return None;
        }
        let idx = (fd - FD_BASE) as usize;
        self.fds.get_mut(idx)?.as_mut()
    }

    fn close_fd(&mut self, fd: i32) -> bool {
        if matches!(fd, 0 | 1 | 2) {
            return true;
        }
        if fd < FD_BASE {
            return false;
        }
        let idx = (fd - FD_BASE) as usize;
        if let Some(slot) = self.fds.get_mut(idx) {
            if let Some(f) = slot.take() {
                if let FdKind::MemFile { id } = f.kind {
                    if !self.has_memfile_open(id) {
                        fs::release_unlinked(self.arena, id);
                    }
                }
                return true;
            }
        }
        false
    }

    fn has_memfile_open(&self, id: u16) -> bool {
        self.fds
            .iter()
            .flatten()
            .any(|f| matches!(f.kind, FdKind::MemFile { id: fid } if fid == id))
    }
}

pub fn stub_rip_ok(rip: u64, stub_code_end: u64) -> bool {
    rip >= STUB_DYLIB_RANGE.start && rip < stub_code_end && stub_code_end <= STUB_DYLIB_RANGE.end
}

fn set_errno(host: &mut dyn Host, err: i32) {
    let _ = host.write_mem(STUB_DATA_ERRNO, &err.to_le_bytes());
}

fn neg_one() -> u64 {
    (-1i64) as u64
}

fn read_stack_args(host: &mut dyn Host, rsp: u64, regs: &[u64], out: &mut [u64; 10]) -> usize {
    let mut n = 0usize;
    for &v in regs {
        if n < out.len() {
            out[n] = v;
            n += 1;
        }
    }
    let mut sp_i = 0usize;
    while n < out.len() {
        let mut raw = [0u8; 8];
        if host.read_mem(rsp + 8 + (sp_i as u64) * 8, &mut raw).is_err() {
            break;
        }
        out[n] = u64::from_le_bytes(raw);
        n += 1;
        sp_i += 1;
    }
    n
}

#[inline(never)]
fn do_open(host: &mut dyn Host, st: &mut State<'_>, path_va: u64, oflag: u32) -> i32 {
    let mut pbuf = [0u8; 512];
    let Ok(n) = crt::read_cstr(host, path_va, &mut pbuf) else {
        set_errno(host, EFAULT);
        return -1;
    };
    let mut norm_buf = [0u8; 512];
    let (scope, m) = fs::normalise_posix(&pbuf[..n], &mut norm_buf);
    let norm = &norm_buf[..m];
    let acc = oflag & O_ACCMODE;
    if acc == 3 {
        set_errno(host, EINVAL);
        return -1;
    }
    let want_read = matches!(acc, O_RDONLY | O_RDWR);
    let want_write = matches!(acc, O_WRONLY | O_RDWR);

    match scope {
        fs::ScopedPath::Invalid => {
            set_errno(host, ENOENT);
            -1
        }
        fs::ScopedPath::Forbidden => {
            set_errno(host, EACCES);
            -1
        }
        fs::ScopedPath::BundleData => {
            if want_write || (oflag & (O_CREAT | O_TRUNC)) != 0 {
                set_errno(host, EACCES);
                return -1;
            }
            let Some(cpio::Entry::File(data)) = cpio::find(st.ar, norm) else {
                set_errno(host, ENOENT);
                return -1;
            };
            let Some(fd) = st.alloc_fd(OpenFd {
                kind: FdKind::BundleFile { data },
                pos: 0,
                can_read: want_read || acc == O_RDONLY,
                can_write: false,
                append: false,
            }) else {
                set_errno(host, EMFILE);
                return -1;
            };
            fd
        }
        fs::ScopedPath::Tmp | fs::ScopedPath::Work => {
            let create = (oflag & O_CREAT) != 0;
            let trunc = (oflag & O_TRUNC) != 0;
            let id = match fs::open_or_create(st.arena, norm, create, trunc) {
                Ok(id) => id,
                Err(fs::FsErr::NotFound) => {
                    set_errno(host, ENOENT);
                    return -1;
                }
                Err(fs::FsErr::AccessDenied) => {
                    set_errno(host, EACCES);
                    return -1;
                }
                Err(fs::FsErr::DiskFull) | Err(fs::FsErr::NoArena) => {
                    set_errno(host, ENOSPC);
                    return -1;
                }
                Err(fs::FsErr::AlreadyExists) => {
                    set_errno(host, EINVAL);
                    return -1;
                }
            };
            let Some(fd) = st.alloc_fd(OpenFd {
                kind: FdKind::MemFile { id },
                pos: 0,
                can_read: want_read,
                can_write: want_write,
                append: (oflag & O_APPEND) != 0,
            }) else {
                set_errno(host, EMFILE);
                return -1;
            };
            fd
        }
    }
}

fn do_read(host: &mut dyn Host, st: &mut State<'_>, fd: i32, buf_va: u64, count: usize) -> i64 {
    if count == 0 {
        return 0;
    }
    if fd == 0 {
        let avail = st.stdin_data.len().saturating_sub(st.stdin_pos).min(count);
        let mut done = 0usize;
        while done < avail {
            let k = (avail - done).min(CHUNK);
            let Some(va) = buf_va.checked_add(done as u64) else {
                set_errno(host, EFAULT);
                return -1;
            };
            if host.write_mem(va, &st.stdin_data[st.stdin_pos + done..st.stdin_pos + done + k]).is_err() {
                set_errno(host, EFAULT);
                return -1;
            }
            done += k;
        }
        st.stdin_pos += avail;
        return avail as i64;
    }
    let Some(f) = st.fd_mut(fd) else {
        set_errno(host, EBADF);
        return -1;
    };
    if !f.can_read {
        set_errno(host, EBADF);
        return -1;
    }
    let f_copy = *f;
    let mut done = 0usize;
    let mut chunk = [0u8; CHUNK];
    match f_copy.kind {
        FdKind::BundleFile { data } => {
            let avail = data.len().saturating_sub(f_copy.pos).min(count);
            while done < avail {
                let k = (avail - done).min(CHUNK);
                let Some(va) = buf_va.checked_add(done as u64) else {
                    set_errno(host, EFAULT);
                    return -1;
                };
                if host.write_mem(va, &data[f_copy.pos + done..f_copy.pos + done + k]).is_err() {
                    set_errno(host, EFAULT);
                    return -1;
                }
                done += k;
            }
        }
        FdKind::MemFile { id } => {
            while done < count {
                let k = (count - done).min(CHUNK);
                let Some(off) = f_copy.pos.checked_add(done) else { break };
                let r = fs::read_at(st.arena, id, off, &mut chunk[..k]).unwrap_or(0);
                if r == 0 {
                    break;
                }
                let Some(va) = buf_va.checked_add(done as u64) else {
                    set_errno(host, EFAULT);
                    return -1;
                };
                if host.write_mem(va, &chunk[..r]).is_err() {
                    set_errno(host, EFAULT);
                    return -1;
                }
                done += r;
                if r < k {
                    break;
                }
            }
        }
    }
    if let Some(f) = st.fd_mut(fd) {
        f.pos += done;
    }
    done as i64
}

fn do_write(host: &mut dyn Host, st: &mut State<'_>, fd: i32, buf_va: u64, count: usize) -> i64 {
    if count == 0 {
        return 0;
    }
    if fd == 1 || fd == 2 {
        let mut tmp = [0u8; CHUNK];
        let mut done = 0usize;
        while done < count {
            let k = (count - done).min(CHUNK);
            let Some(va) = buf_va.checked_add(done as u64) else {
                set_errno(host, EFAULT);
                return -1;
            };
            if host.read_mem(va, &mut tmp[..k]).is_err() {
                set_errno(host, EFAULT);
                return -1;
            }
            host.out(fd as u8, &tmp[..k]);
            done += k;
        }
        return count as i64;
    }
    let Some(f) = st.fd_mut(fd) else {
        set_errno(host, EBADF);
        return -1;
    };
    if !f.can_write {
        set_errno(host, EBADF);
        return -1;
    }
    let FdKind::MemFile { id } = f.kind else {
        set_errno(host, EACCES);
        return -1;
    };
    let pos = if f.append { fs::file_size(st.arena, id) } else { f.pos };
    let mut tmp = [0u8; CHUNK];
    let mut done = 0usize;
    while done < count {
        let k = (count - done).min(CHUNK);
        let Some(va) = buf_va.checked_add(done as u64) else {
            set_errno(host, EFAULT);
            return -1;
        };
        if host.read_mem(va, &mut tmp[..k]).is_err() {
            set_errno(host, EFAULT);
            return -1;
        }
        let Some(wpos) = pos.checked_add(done) else {
            set_errno(host, ENOSPC);
            return -1;
        };
        match fs::write_at(st.arena, id, wpos, &tmp[..k]) {
            Ok(w) => done += w,
            Err(_) => {
                set_errno(host, ENOSPC);
                return -1;
            }
        }
    }
    if let Some(f) = st.fd_mut(fd) {
        f.pos = pos + done;
    }
    done as i64
}

fn do_lseek(host: &mut dyn Host, st: &mut State<'_>, fd: i32, off: i64, whence: i32) -> i64 {
    let Some(f) = st.fd_mut(fd) else {
        set_errno(host, EBADF);
        return -1;
    };
    let size = match f.kind {
        FdKind::BundleFile { data } => data.len() as i64,
        FdKind::MemFile { id } => fs::file_size(st.arena, id) as i64,
    };
    let Some(f) = st.fd_mut(fd) else { return -1 };
    let base: i64 = match whence {
        crt::SEEK_SET => 0,
        crt::SEEK_CUR => f.pos as i64,
        crt::SEEK_END => size,
        _ => {
            set_errno(host, EINVAL);
            return -1;
        }
    };
    let Some(next) = base.checked_add(off) else {
        set_errno(host, EINVAL);
        return -1;
    };
    if next < 0 {
        set_errno(host, EINVAL);
        return -1;
    }
    f.pos = next as usize;
    next
}

#[inline(never)]
fn do_printf_like(host: &mut dyn Host, st: &mut State<'_>, nr: u64, a: [u64; 6], rsp: u64) -> Action {
    match nr {
        MAC_PRINTF => {
            let mut fbuf = [0u8; 512];
            let Ok(fnlen) = crt::read_cstr(host, a[0], &mut fbuf) else {
                return Action::Ret(neg_one());
            };
            let mut vals = [0u64; 10];
            let vc = read_stack_args(host, rsp, &a[1..], &mut vals);
            let mut out = [0u8; 1024];
            let n = crt::format_c(host, &fbuf[..fnlen], &vals[..vc], &mut out);
            let emit = n.min(out.len());
            host.out(1, &out[..emit]);
            Action::Ret(n as u64)
        }
        MAC_FPRINTF => {
            let Some(slot) = crt::file_slot_from_ptr(a[0]) else {
                return Action::Ret(neg_one());
            };
            let cf = st.crt_files[slot];
            if !cf.open || !cf.can_write {
                return Action::Ret(neg_one());
            }
            let mut fbuf = [0u8; 512];
            let Ok(fnlen) = crt::read_cstr(host, a[1], &mut fbuf) else {
                return Action::Ret(neg_one());
            };
            let mut vals = [0u64; 10];
            let vc = read_stack_args(host, rsp, &a[2..], &mut vals);
            let mut out = [0u8; 1024];
            let n = crt::format_c(host, &fbuf[..fnlen], &vals[..vc], &mut out);
            let emit = n.min(out.len());
            if cf.fd == 1 || cf.fd == 2 {
                host.out(cf.fd as u8, &out[..emit]);
            }
            Action::Ret(n as u64)
        }
        _ => {
            let dst = a[0];
            let cap = a[1] as usize;
            let mut fbuf = [0u8; 512];
            let Ok(fnlen) = crt::read_cstr(host, a[2], &mut fbuf) else {
                return Action::Ret(neg_one());
            };
            let mut vals = [0u64; 10];
            let vc = read_stack_args(host, rsp, &a[3..], &mut vals);
            let mut out = [0u8; 1024];
            let n = crt::format_c(host, &fbuf[..fnlen], &vals[..vc], &mut out);
            if cap > 0 && dst != 0 {
                let copy_len = n.min(cap - 1).min(out.len() - 1);
                let mut wbuf = [0u8; 1024];
                wbuf[..copy_len].copy_from_slice(&out[..copy_len]);
                wbuf[copy_len] = 0;
                let _ = host.write_mem(dst, &wbuf[..copy_len + 1]);
            }
            Action::Ret(n as u64)
        }
    }
}

#[inline(never)]
pub fn handle(host: &mut dyn Host, st: &mut State<'_>, nr: u64, a: [u64; 6], rsp: u64) -> Action {
    match nr {
        MAC_EXIT => Action::Exit(a[0] & 0xFF),
        MAC_ABORT => Action::Exit(134),
        MAC_OPEN => {
            let r = do_open(host, st, a[0], a[1] as u32);
            Action::Ret(r as i64 as u64)
        }
        MAC_READ => {
            let r = do_read(host, st, a[0] as i32, a[1], a[2] as usize);
            Action::Ret(r as u64)
        }
        MAC_WRITE => {
            let r = do_write(host, st, a[0] as i32, a[1], a[2] as usize);
            Action::Ret(r as u64)
        }
        MAC_LSEEK => {
            let r = do_lseek(host, st, a[0] as i32, a[1] as i64, a[2] as i32);
            Action::Ret(r as u64)
        }
        MAC_CLOSE => {
            if st.close_fd(a[0] as i32) {
                Action::Ret(0)
            } else {
                set_errno(host, EBADF);
                Action::Ret(neg_one())
            }
        }
        MAC_FSTAT => {
            let fd = a[0] as i32;
            let stat_va = a[1];
            let sz_and_mode = if matches!(fd, 0 | 1 | 2) {
                Some((0i64, 0o020644u16))
            } else if let Some(f) = st.fd_mut(fd) {
                match f.kind {
                    FdKind::BundleFile { data } => Some((data.len() as i64, 0o100444u16)),
                    FdKind::MemFile { .. } => {
                        let cur = f.pos;
                        let end = do_lseek(host, st, fd, 0, crt::SEEK_END);
                        let _ = do_lseek(host, st, fd, cur as i64, crt::SEEK_SET);
                        Some((end.max(0), 0o100644u16))
                    }
                }
            } else {
                None
            };
            let Some((st_size, st_mode)) = sz_and_mode else {
                set_errno(host, EBADF);
                return Action::Ret(neg_one());
            };
            // Clean-room macOS x86-64 struct stat (144 bytes): st_mode@+4, st_nlink@+6, st_size@+96.
            let mut sb = [0u8; 144];
            sb[4..6].copy_from_slice(&st_mode.to_le_bytes());
            sb[6..8].copy_from_slice(&1u16.to_le_bytes());
            sb[96..104].copy_from_slice(&st_size.to_le_bytes());
            if host.write_mem(stat_va, &sb).is_err() {
                set_errno(host, EFAULT);
                return Action::Ret(neg_one());
            }
            Action::Ret(0)
        }
        MAC_UNLINK | MAC_REMOVE => {
            let mut pbuf = [0u8; 512];
            let Ok(n) = crt::read_cstr(host, a[0], &mut pbuf) else {
                set_errno(host, EFAULT);
                return Action::Ret(neg_one());
            };
            let mut nbuf = [0u8; 512];
            let (scope, m) = fs::normalise_posix(&pbuf[..n], &mut nbuf);
            match scope {
                fs::ScopedPath::Tmp | fs::ScopedPath::Work => match fs::unlink(st.arena, &nbuf[..m], |id| {
                    st.fds.iter().flatten().any(|f| matches!(f.kind, FdKind::MemFile { id: fid } if fid == id))
                }) {
                    Ok(()) => Action::Ret(0),
                    Err(_) => {
                        set_errno(host, ENOENT);
                        Action::Ret(neg_one())
                    }
                },
                fs::ScopedPath::BundleData | fs::ScopedPath::Forbidden => {
                    set_errno(host, EACCES);
                    Action::Ret(neg_one())
                }
                fs::ScopedPath::Invalid => {
                    set_errno(host, ENOENT);
                    Action::Ret(neg_one())
                }
            }
        }
        MAC_GETCWD => {
            let cwd = b"/work\0";
            let sz = a[1] as usize;
            if a[0] == 0 || sz < cwd.len() {
                set_errno(host, if sz == 0 { EINVAL } else { ERANGE });
                return Action::Ret(0);
            }
            if host.write_mem(a[0], cwd).is_err() {
                set_errno(host, EFAULT);
                return Action::Ret(0);
            }
            Action::Ret(a[0])
        }
        MAC_GETENV => {
            let mut kbuf = [0u8; 256];
            let Ok(n) = crt::read_cstr(host, a[0], &mut kbuf) else {
                return Action::Ret(0);
            };
            Action::Ret(env::lookup_va(st.env_p0, st.env_p1, &kbuf[..n]))
        }
        MAC_PUTS => {
            let mut sbuf = [0u8; 512];
            let Ok(n) = crt::read_cstr(host, a[0], &mut sbuf) else {
                return Action::Ret(neg_one());
            };
            host.out(1, &sbuf[..n]);
            host.out(1, b"\n");
            Action::Ret(0)
        }
        MAC_PUTCHAR => {
            let b = [a[0] as u8];
            host.out(1, &b);
            Action::Ret(b[0] as u64)
        }
        MAC_PRINTF | MAC_FPRINTF | MAC_SNPRINTF => do_printf_like(host, st, nr, a, rsp),
        MAC_FOPEN => {
            let mut mbuf = [0u8; 16];
            let Ok(mn) = crt::read_cstr(host, a[1], &mut mbuf) else {
                return Action::Ret(0);
            };
            let mode = &mbuf[..mn];
            let plus = mode.contains(&b'+');
            let (oflag, can_r, can_w, append) = if mode.starts_with(b"r") {
                (if plus { O_RDWR } else { O_RDONLY }, true, plus, false)
            } else if mode.starts_with(b"w") {
                (O_CREAT | O_TRUNC | if plus { O_RDWR } else { O_WRONLY }, plus, true, false)
            } else if mode.starts_with(b"a") {
                (O_CREAT | O_APPEND | if plus { O_RDWR } else { O_WRONLY }, plus, true, true)
            } else {
                set_errno(host, EINVAL);
                return Action::Ret(0);
            };
            let fd = do_open(host, st, a[0], oflag);
            if fd < 0 {
                return Action::Ret(0);
            }
            let Some(slot) = st.crt_files.iter().enumerate().skip(3).find(|(_, c)| !c.open).map(|(i, _)| i) else {
                st.close_fd(fd);
                set_errno(host, EMFILE);
                return Action::Ret(0);
            };
            st.crt_files[slot] = crt::CrtFile {
                open: true,
                fd,
                can_read: can_r,
                can_write: can_w,
                append,
                eof: false,
                err: false,
            };
            Action::Ret(crt::file_ptr_for_slot(slot))
        }
        MAC_FCLOSE => {
            let Some(slot) = crt::file_slot_from_ptr(a[0]) else { return Action::Ret(neg_one()) };
            if slot >= 3 && st.crt_files[slot].open {
                let fd = st.crt_files[slot].fd;
                st.crt_files[slot] = crt::CrtFile::default();
                st.close_fd(fd);
                Action::Ret(0)
            } else {
                Action::Ret(neg_one())
            }
        }
        MAC_FREAD => {
            let (ptr, size, nmemb, fp) = (a[0], a[1] as usize, a[2] as usize, a[3]);
            let Some(slot) = crt::file_slot_from_ptr(fp) else { return Action::Ret(0) };
            let cf = st.crt_files[slot];
            if !cf.open || !cf.can_read || size == 0 || nmemb == 0 {
                return Action::Ret(0);
            }
            let total = size.saturating_mul(nmemb);
            let n = do_read(host, st, cf.fd, ptr, total);
            if n <= 0 {
                if n == 0 { st.crt_files[slot].eof = true; } else { st.crt_files[slot].err = true; }
                return Action::Ret(0);
            }
            if (n as usize) < total {
                st.crt_files[slot].eof = true;
            }
            Action::Ret((n as usize / size) as u64)
        }
        MAC_FWRITE => {
            let (ptr, size, nmemb, fp) = (a[0], a[1] as usize, a[2] as usize, a[3]);
            let Some(slot) = crt::file_slot_from_ptr(fp) else { return Action::Ret(0) };
            let cf = st.crt_files[slot];
            if !cf.open || !cf.can_write || size == 0 || nmemb == 0 {
                return Action::Ret(0);
            }
            let total = size.saturating_mul(nmemb);
            let n = do_write(host, st, cf.fd, ptr, total);
            if n <= 0 {
                st.crt_files[slot].err = true;
                return Action::Ret(0);
            }
            Action::Ret((n as usize / size) as u64)
        }
        MAC_FSEEK => {
            let Some(slot) = crt::file_slot_from_ptr(a[0]) else { return Action::Ret(neg_one()) };
            let cf = st.crt_files[slot];
            if !cf.open { return Action::Ret(neg_one()); }
            let r = do_lseek(host, st, cf.fd, a[1] as i64, a[2] as i32);
            if r < 0 {
                Action::Ret(neg_one())
            } else {
                st.crt_files[slot].eof = false;
                Action::Ret(0)
            }
        }
        MAC_FTELL => {
            let Some(slot) = crt::file_slot_from_ptr(a[0]) else { return Action::Ret(neg_one()) };
            let cf = st.crt_files[slot];
            if !cf.open { return Action::Ret(neg_one()); }
            Action::Ret(do_lseek(host, st, cf.fd, 0, crt::SEEK_CUR) as u64)
        }
        MAC_FFLUSH => Action::Ret(0),
        MAC_MALLOC => {
            let mut hm = HostMapper(host);
            let ptr = st.mem.malloc(&mut hm, a[0] as usize, false);
            if ptr == 0 { set_errno(host, ENOMEM); }
            Action::Ret(ptr)
        }
        MAC_CALLOC => {
            let Some(total) = (a[0] as usize).checked_mul(a[1] as usize) else {
                set_errno(host, ENOMEM);
                return Action::Ret(0);
            };
            let mut hm = HostMapper(host);
            let ptr = st.mem.malloc(&mut hm, total, true);
            if ptr == 0 { set_errno(host, ENOMEM); }
            Action::Ret(ptr)
        }
        MAC_REALLOC => {
            let mut hm = HostMapper(host);
            let ptr = st.mem.realloc(&mut hm, a[0], a[1] as usize);
            if ptr == 0 { set_errno(host, ENOMEM); }
            Action::Ret(ptr)
        }
        MAC_FREE => {
            st.mem.free(a[0]);
            Action::Ret(0)
        }
        MAC_MMAP => {
            let mut hm = HostMapper(host);
            match st.mem.mmap_anon(&mut hm, a[1], a[2]) {
                Ok(va) => Action::Ret(va),
                Err(e) => {
                    set_errno(host, e as i32);
                    Action::Ret(u64::MAX)
                }
            }
        }
        MAC_MPROTECT => {
            let mut hm = HostMapper(host);
            match st.mem.mprotect(&mut hm, a[0], a[1], a[2]) {
                Ok(()) => Action::Ret(0),
                Err(e) => {
                    set_errno(host, e as i32);
                    Action::Ret(neg_one())
                }
            }
        }
        MAC_MUNMAP => {
            let mut hm = HostMapper(host);
            match st.mem.munmap(&mut hm, a[0], a[1]) {
                Ok(()) => Action::Ret(0),
                Err(e) => {
                    set_errno(host, e as i32);
                    Action::Ret(neg_one())
                }
            }
        }
        MAC_CLOCK_GETTIME => {
            let (clk_id, ts_ptr) = (a[0] as i32, a[1]);
            let (sec, nsec) = match clk_id {
                0 => {
                    // CLOCK_REALTIME = 0
                    match host.utc_now() {
                        Ok((s, ns, _)) => (s, ns as u64),
                        Err(()) => {
                            let ns = host.clock_ns();
                            (1_760_000_000 + ns / 1_000_000_000, ns % 1_000_000_000)
                        }
                    }
                }
                6 => {
                    // CLOCK_MONOTONIC = 6
                    let ns = host.clock_ns();
                    (ns / 1_000_000_000, ns % 1_000_000_000)
                }
                _ => {
                    set_errno(host, EINVAL);
                    return Action::Ret(neg_one());
                }
            };
            let mut ts = [0u8; 16];
            ts[0..8].copy_from_slice(&(sec as i64).to_le_bytes());
            ts[8..16].copy_from_slice(&(nsec as i64).to_le_bytes());
            if host.write_mem(ts_ptr, &ts).is_err() {
                set_errno(host, EFAULT);
                return Action::Ret(neg_one());
            }
            Action::Ret(0)
        }
        MAC_MACH_TIMEBASE => {
            let mut tb = [0u8; 8];
            tb[0..4].copy_from_slice(&1u32.to_le_bytes());
            tb[4..8].copy_from_slice(&1u32.to_le_bytes());
            if host.write_mem(a[0], &tb).is_err() {
                return Action::Ret(neg_one());
            }
            Action::Ret(0)
        }
        MAC_MACH_ABS_TIME => Action::Ret(host.clock_ns()),
        MAC_ARC4RANDOM_BUF => {
            let (ptr, len) = (a[0], a[1] as usize);
            let mut done = 0usize;
            let mut buf = [0u8; 256];
            while done < len {
                let k = (len - done).min(256);
                let Some(va) = ptr.checked_add(done as u64) else {
                    return Action::Exit(139);
                };
                if !host.fill_random(&mut buf[..k]) {
                    return Action::Exit(134);
                }
                if host.write_mem(va, &buf[..k]).is_err() {
                    return Action::Exit(139);
                }
                done += k;
            }
            Action::Ret(0)
        }
        _ => Action::Exit(127),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    struct FakeArena(Option<Vec<u8>>);
    impl fs::Arena for FakeArena {
        fn get(&mut self) -> Option<&mut [u8]> { self.0.as_deref_mut() }
        fn ensure(&mut self, min: usize) -> Option<&mut [u8]> {
            if self.0.is_none() {
                self.0 = Some(std::vec![0u8; min]);
            }
            self.0.as_deref_mut()
        }
    }

    struct FakeHost {
        pages: BTreeMap<u64, [u8; 4096]>,
        out1: Vec<u8>,
        out2: Vec<u8>,
        now_ns: u64,
    }
    impl FakeHost {
        fn new() -> Self { Self { pages: BTreeMap::new(), out1: Vec::new(), out2: Vec::new(), now_ns: 5_000_000_000 } }
        fn put(&mut self, addr: u64, data: &[u8]) { let _ = self.write_mem(addr, data); }
        fn get_u32(&self, addr: u64) -> u32 {
            let p = addr & !0xFFF;
            let o = (addr & 0xFFF) as usize;
            let b = self.pages.get(&p).unwrap();
            u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
        }
        fn get_i64(&self, addr: u64) -> i64 {
            let p = addr & !0xFFF;
            let o = (addr & 0xFFF) as usize;
            let b = self.pages.get(&p).unwrap();
            i64::from_le_bytes(b[o..o + 8].try_into().unwrap())
        }
    }
    impl Host for FakeHost {
        fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
            for (i, b) in buf.iter_mut().enumerate() {
                let a = addr + i as u64;
                *b = self.pages.get(&(a & !0xFFF)).copied().unwrap_or([0; 4096])[(a & 0xFFF) as usize];
            }
            Ok(())
        }
        fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
            for (i, &v) in buf.iter().enumerate() {
                let a = addr + i as u64;
                self.pages.entry(a & !0xFFF).or_insert([0; 4096])[(a & 0xFFF) as usize] = v;
            }
            Ok(())
        }
        fn out(&mut self, fd: u8, bytes: &[u8]) {
            if fd == 1 { self.out1.extend_from_slice(bytes); } else { self.out2.extend_from_slice(bytes); }
        }
        fn map_mem(&mut self, _: u64, _: u64, _: u64) -> Result<(), i64> { Ok(()) }
        fn unmap_mem(&mut self, _: u64, _: u64) -> Result<(), i64> { Ok(()) }
        fn protect_mem(&mut self, _: u64, _: u64, _: u64) -> Result<(), i64> { Ok(()) }
        fn clock_ns(&mut self) -> u64 { self.now_ns += 1000; self.now_ns }
        fn utc_now(&mut self) -> Result<(u64, u32, u32), ()> { Ok((1_760_000_123, 456_000, 0)) }
        fn fill_random(&mut self, buf: &mut [u8]) -> bool {
            for (i, b) in buf.iter_mut().enumerate() { *b = (i as u8).wrapping_mul(37).wrapping_add(11); }
            true
        }
    }

    fn cpio_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let h = std::format!(
            "070701{:08x}{:08x}00000000000000000000000100000000{:08x}00000000000000000000000000000000{:08x}00000000",
            1, mode, data.len(), name.len() + 1
        );
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 { out.push(0); }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 { out.push(0); }
    }

    #[test]
    fn mac_posix_io_confinement_wx_and_clocks() {
        let mut ar = Vec::new();
        cpio_entry(&mut ar, "data/greeting.txt", 0o100644, b"Hello Mac\n");
        cpio_entry(&mut ar, "TRAILER!!!", 0, b"");
        let mut arena = FakeArena(None);
        let mut st = State::new(&ar, &mut arena);
        let mut host = FakeHost::new();
        let rsp = 0x100_3FFF_E000u64;

        // Open read-only bundle file & fstat
        host.put(0x1000, b"data/greeting.txt\0");
        let Action::Ret(fd) = handle(&mut host, &mut st, MAC_OPEN, [0x1000, O_RDONLY as u64, 0, 0, 0, 0], rsp) else { panic!() };
        assert!(fd >= FD_BASE as u64);
        assert_eq!(handle(&mut host, &mut st, MAC_FSTAT, [fd, 0x2000, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.get_i64(0x2000 + 96), 10);
        let _ = handle(&mut host, &mut st, MAC_CLOSE, [fd, 0, 0, 0, 0, 0], rsp);

        // Escape & bundle write denied
        host.put(0x1000, b"../secret.txt\0");
        assert_eq!(handle(&mut host, &mut st, MAC_OPEN, [0x1000, O_RDONLY as u64, 0, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), ENOENT as u32);
        host.put(0x1000, b"data/greeting.txt\0");
        assert_eq!(handle(&mut host, &mut st, MAC_OPEN, [0x1000, O_WRONLY as u64, 0, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), EACCES as u32);

        // W^X mmap / mprotect refusal
        assert_eq!(handle(&mut host, &mut st, MAC_MMAP, [0, 4096, 7, 0x1002, u64::MAX, 0], rsp), Action::Ret(u64::MAX));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), EACCES as u32);
        let Action::Ret(va) = handle(&mut host, &mut st, MAC_MMAP, [0, 4096, 3, 0x1002, u64::MAX, 0], rsp) else { panic!() };
        assert_eq!(handle(&mut host, &mut st, MAC_MPROTECT, [va, 4096, 7, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), EACCES as u32);

        // clock_gettime + mach_timebase_info + arc4random_buf
        assert_eq!(handle(&mut host, &mut st, MAC_MACH_TIMEBASE, [0x3000, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(host.get_u32(0x3004), 1);
        assert_eq!(handle(&mut host, &mut st, MAC_CLOCK_GETTIME, [6, 0x3100, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert!(host.get_i64(0x3100) >= 5);
        assert_eq!(handle(&mut host, &mut st, MAC_ARC4RANDOM_BUF, [0x3200, 32, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_ne!(host.get_i64(0x3200), 0);
    }

    #[test]
    fn mac_stub_rip_guard_rejects_outside_stub_range() {
        assert!(!stub_rip_ok(0x100_0000_0000, STUB_DYLIB_RANGE.start + 0x1000));
        assert!(stub_rip_ok(STUB_DYLIB_RANGE.start + 0x40, STUB_DYLIB_RANGE.start + 0x1000));
        assert!(!stub_rip_ok(STUB_DYLIB_RANGE.start + 0x1000, STUB_DYLIB_RANGE.start + 0x1000));
    }

    #[test]
    fn mac_audit_overflow_wx_and_unlinked_fd_invariants() {
        let mut ar = Vec::new();
        cpio_entry(&mut ar, "TRAILER!!!", 0, b"");
        let mut arena = FakeArena(None);
        let mut st = State::new(&ar, &mut arena);
        let mut host = FakeHost::new();
        let rsp = 0x100_3FFF_E000u64;

        // [B2] malloc size truncation / >4 GiB and mprotect(u64::MAX) page-rounding overflow must fail closed.
        assert_eq!(handle(&mut host, &mut st, MAC_MALLOC, [0x1_0000_0020, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(handle(&mut host, &mut st, MAC_MALLOC, [u64::MAX, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        let Action::Ret(va) = handle(&mut host, &mut st, MAC_MMAP, [0, 4096, 3, 0x1002, u64::MAX, 0], rsp) else { panic!() };
        assert_eq!(handle(&mut host, &mut st, MAC_MPROTECT, [va, u64::MAX, 1, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), EINVAL as u32);
        assert_eq!(handle(&mut host, &mut st, MAC_MUNMAP, [va, u64::MAX, 0, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(handle(&mut host, &mut st, MAC_MMAP, [0, u64::MAX, 3, 0x1002, u64::MAX, 0], rsp), Action::Ret(u64::MAX));

        // [m2] Invalid O_ACCMODE == 3 must fail with EINVAL.
        host.put(0x1000, b"tmp/acc.txt\0");
        assert_eq!(handle(&mut host, &mut st, MAC_OPEN, [0x1000, 3 | O_CREAT as u64, 0, 0, 0, 0], rsp), Action::Ret(neg_one()));
        assert_eq!(host.get_u32(STUB_DATA_ERRNO), EINVAL as u32);

        // [M3] Unlinked open FD stays readable/unaliased even after another O_CREAT reuses a slot.
        host.put(0x1000, b"tmp/alive.txt\0");
        let Action::Ret(fd1) = handle(&mut host, &mut st, MAC_OPEN, [0x1000, (O_CREAT | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        host.put(0x1400, b"ORIGINAL");
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [fd1, 0x1400, 8, 0, 0, 0], rsp), Action::Ret(8));
        assert_eq!(handle(&mut host, &mut st, MAC_LSEEK, [fd1, 0, crt::SEEK_SET as u64, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(handle(&mut host, &mut st, MAC_UNLINK, [0x1000, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        host.put(0x1100, b"tmp/reused.txt\0");
        let Action::Ret(fd2) = handle(&mut host, &mut st, MAC_OPEN, [0x1100, (O_CREAT | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        host.put(0x1400, b"OVERWRIT");
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [fd2, 0x1400, 8, 0, 0, 0], rsp), Action::Ret(8));

        let mut got = [0u8; 8];
        assert_eq!(handle(&mut host, &mut st, MAC_READ, [fd1, 0x1800, 8, 0, 0, 0], rsp), Action::Ret(8));
        host.read_mem(0x1800, &mut got).unwrap();
        assert_eq!(&got, b"ORIGINAL");
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [fd1, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [fd2, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        // O_TRUNC + arena compaction must reset data_off/data_cap cleanly with zero sibling corruption.
        host.put(0x1000, b"tmp/trunc.bin\0");
        let Action::Ret(ft) = handle(&mut host, &mut st, MAC_OPEN, [0x1000, (O_CREAT | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        host.put(0x2000, &[0x41u8; 512]);
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [ft, 0x2000, 512, 0, 0, 0], rsp), Action::Ret(512));
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [ft, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        host.put(0x1180, b"tmp/churn.bin\0");
        let Action::Ret(fc) = handle(&mut host, &mut st, MAC_OPEN, [0x1180, (O_CREAT | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        let big = std::vec![0x33u8; 3 * 1024 * 1024];
        host.write_mem(0x10_0000, &big).unwrap();
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [fc, 0x10_0000, big.len() as u64, 0, 0, 0], rsp), Action::Ret(big.len() as u64));
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [fc, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        host.put(0x1200, b"tmp/keep.bin\0");
        let Action::Ret(fk) = handle(&mut host, &mut st, MAC_OPEN, [0x1200, (O_CREAT | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        let keep_pat = std::vec![0x5Au8; 3 * 1024 * 1024];
        host.write_mem(0x10_0000, &keep_pat).unwrap();
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [fk, 0x10_0000, keep_pat.len() as u64, 0, 0, 0], rsp), Action::Ret(keep_pat.len() as u64));

        // Truncate trunc.bin and churn.bin so bump_data > 6 MiB while live bytes = 3 MiB.
        let Action::Ret(ft2) = handle(&mut host, &mut st, MAC_OPEN, [0x1000, (O_TRUNC | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [ft2, 0, 0, 0, 0, 0], rsp), Action::Ret(0));
        let Action::Ret(fc2) = handle(&mut host, &mut st, MAC_OPEN, [0x1180, (O_TRUNC | O_RDWR) as u64, 0, 0, 0, 0], rsp) else { panic!() };
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [fc2, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        // Growing keep.bin by 3 MiB exceeds DATA_CAP bump, forcing compact_all_data() -> keep.bin moves to data_off = 0.
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [fk, 0x10_0000, keep_pat.len() as u64, 0, 0, 0], rsp), Action::Ret(keep_pat.len() as u64));
        assert_eq!(handle(&mut host, &mut st, MAC_CLOSE, [fk, 0, 0, 0, 0, 0], rsp), Action::Ret(0));

        let Action::Ret(ft3) = handle(&mut host, &mut st, MAC_OPEN, [0x1000, O_RDWR as u64, 0, 0, 0, 0], rsp) else { panic!() };
        host.put(0x2200, b"FRESH!");
        assert_eq!(handle(&mut host, &mut st, MAC_WRITE, [ft3, 0x2200, 6, 0, 0, 0], rsp), Action::Ret(6));
        let Action::Ret(fk2) = handle(&mut host, &mut st, MAC_OPEN, [0x1200, O_RDONLY as u64, 0, 0, 0, 0], rsp) else { panic!() };
        let mut check_k = [0u8; 16];
        assert_eq!(handle(&mut host, &mut st, MAC_READ, [fk2, 0x3000, 16, 0, 0, 0], rsp), Action::Ret(16));
        host.read_mem(0x3000, &mut check_k).unwrap();
        assert_eq!(check_k, [0x5Au8; 16]);
        let _ = handle(&mut host, &mut st, MAC_CLOSE, [ft3, 0, 0, 0, 0, 0], rsp);
        let _ = handle(&mut host, &mut st, MAC_CLOSE, [fk2, 0, 0, 0, 0, 0], rsp);
    }

    #[test]
    fn mac_afri_macho_wx_and_fixup_bounds() {
        use crate::afri_macho::{parse, Error, SG_READ_ONLY, VM_PROT_EXECUTE, VM_PROT_READ, VM_PROT_WRITE};
        let hdr_sz = 32usize;
        let seg_sz = 72usize;
        let dylib_path = b"/usr/lib/libSystem.B.dylib\0\0";
        let dylib_sz = 24 + dylib_path.len();
        let main_sz = 24usize;
        let chain_cmd_sz = 16usize;
        let sizeofcmds = seg_sz * 3 + dylib_sz + main_sz + chain_cmd_sz;
        let data_off = 4096usize;
        let link_off = 8192usize;
        let mut chain = Vec::new();
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(&28u32.to_le_bytes());
        chain.extend_from_slice(&(28u32 + 40).to_le_bytes());
        chain.extend_from_slice(&(28u32 + 44).to_le_bytes());
        chain.extend_from_slice(&1u32.to_le_bytes());
        chain.extend_from_slice(&1u32.to_le_bytes());
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(&3u32.to_le_bytes());
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(&16u32.to_le_bytes());
        chain.extend_from_slice(&24u32.to_le_bytes());
        chain.extend_from_slice(&4096u16.to_le_bytes());
        chain.extend_from_slice(&6u16.to_le_bytes());
        chain.extend_from_slice(&0u64.to_le_bytes());
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(&1u16.to_le_bytes());
        chain.extend_from_slice(&0u16.to_le_bytes());
        chain.extend_from_slice(&0u32.to_le_bytes());
        chain.extend_from_slice(b"_puts\0\0\0");

        let mut b = std::vec![0u8; link_off + chain.len()];
        b[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
        b[4..8].copy_from_slice(&0x0100_0007u32.to_le_bytes());
        b[8..12].copy_from_slice(&3u32.to_le_bytes());
        b[12..16].copy_from_slice(&2u32.to_le_bytes());
        b[16..20].copy_from_slice(&6u32.to_le_bytes());
        b[20..24].copy_from_slice(&(sizeofcmds as u32).to_le_bytes());
        b[24..28].copy_from_slice(&0x0020_0000u32.to_le_bytes());
        let put_seg = |buf: &mut [u8], off: usize, name: &[u8], va: u64, vsz: u64, fo: u64, fsz: u64, prot: u32, fl: u32| {
            buf[off..off + 4].copy_from_slice(&0x19u32.to_le_bytes());
            buf[off + 4..off + 8].copy_from_slice(&(seg_sz as u32).to_le_bytes());
            buf[off + 8..off + 8 + name.len()].copy_from_slice(name);
            buf[off + 24..off + 32].copy_from_slice(&va.to_le_bytes());
            buf[off + 32..off + 40].copy_from_slice(&vsz.to_le_bytes());
            buf[off + 40..off + 48].copy_from_slice(&fo.to_le_bytes());
            buf[off + 48..off + 56].copy_from_slice(&fsz.to_le_bytes());
            buf[off + 56..off + 60].copy_from_slice(&prot.to_le_bytes());
            buf[off + 60..off + 64].copy_from_slice(&prot.to_le_bytes());
            buf[off + 64..off + 68].copy_from_slice(&fl.to_le_bytes());
        };
        let mut o = hdr_sz;
        put_seg(&mut b, o, b"__PAGEZERO", 0, 0x1_0000_0000, 0, 0, 0, 0); o += seg_sz;
        put_seg(&mut b, o, b"__TEXT", 0x1_0000_0000, 4096, 0, 4096, (VM_PROT_READ | VM_PROT_EXECUTE) as u32, 0); o += seg_sz;
        put_seg(&mut b, o, b"__DATA_CONST", 0x1_0000_1000, 4096, data_off as u64, 4096, (VM_PROT_READ | VM_PROT_WRITE) as u32, SG_READ_ONLY); o += seg_sz;
        b[o..o + 4].copy_from_slice(&0x0Cu32.to_le_bytes());
        b[o + 4..o + 8].copy_from_slice(&(dylib_sz as u32).to_le_bytes());
        b[o + 8..o + 12].copy_from_slice(&24u32.to_le_bytes());
        b[o + 24..o + 24 + dylib_path.len()].copy_from_slice(dylib_path);
        o += dylib_sz;
        b[o..o + 4].copy_from_slice(&0x8000_0028u32.to_le_bytes());
        b[o + 4..o + 8].copy_from_slice(&(main_sz as u32).to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&1024u64.to_le_bytes());
        o += main_sz;
        b[o..o + 4].copy_from_slice(&(0x34u32 | 0x8000_0000).to_le_bytes());
        b[o + 4..o + 8].copy_from_slice(&(chain_cmd_sz as u32).to_le_bytes());
        b[o + 8..o + 12].copy_from_slice(&(link_off as u32).to_le_bytes());
        b[o + 12..o + 16].copy_from_slice(&(chain.len() as u32).to_le_bytes());
        b[1024..1027].copy_from_slice(&[0x31, 0xC0, 0xC3]);
        b[data_off..data_off + 8].copy_from_slice(&(1u64 << 63).to_le_bytes());
        b[link_off..link_off + chain.len()].copy_from_slice(&chain);

        let img = parse(&b, crate::MACHO_AREA).expect("honest clang-like Mach-O must parse");
        assert_eq!(img.segments[1].flags & SG_READ_ONLY, SG_READ_ONLY);
        assert_eq!(img.imports[0].target_va, img.segments[1].map_va);

        // W^X refusal on __DATA_CONST
        let mut rwx = b.clone();
        rwx[hdr_sz + seg_sz * 2 + 60..hdr_sz + seg_sz * 2 + 64].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(parse(&rwx, crate::MACHO_AREA), Err(Error::WriteAndExecute));

        // [M1] Chained fixups into __TEXT refused
        let mut txt = b.clone();
        txt[link_off + 28 + 8..link_off + 28 + 12].copy_from_slice(&16u32.to_le_bytes());
        txt[link_off + 28 + 12..link_off + 28 + 16].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse(&txt, crate::MACHO_AREA), Err(Error::BadFixups));
    }
}
