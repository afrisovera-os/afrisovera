//! The Linux calls of stage 0 (COMPAT_STAGE0_PLAN section 16a), stage L1.1 (COMPAT_L1_PLAN 4: memory, identity,
//! time, signals), stage L1.2 (DARAJA_UNIVERSAL_APPS_PLAN 6: files, directories, offsets, locks, private file
//! mmap), and stage L1.3 (POSIX byte-range locks, open-unlinked st_nlink=0, getrandom), as pure logic over a `Host`
//! and `fs::Arena`, so every call and error is tested on the host with fake ones.
//!
//! Numbers, arguments, struct layouts and errors from the Linux manual pages read(2), write(2), open(2), openat(2),
//! close(2), stat(2), fstat(2), newfstatat(2), stat(3type), lseek(2), pread(2), pwrite(2), ftruncate(2),
//! getdents64(2), unlinkat(2), mkdirat(2), renameat2(2), fsync(2), fcntl(2), dup(2), readlinkat(2), faccessat(2),
//! getcwd(3), chdir(2), umask(2), ioctl_tty(2), poll(2), readv(2), writev(2), exit(2), arch_prctl(2), set_tid_address(2),
//! exit_group(2), brk(2), mmap(2), munmap(2), mprotect(2), getpid(2), gettid(2), getuid(2), uname(2),
//! clock_gettime(2), gettimeofday(2), nanosleep(2), clock_nanosleep(2), rt_sigaction(2), sigprocmask(2),
//! sigaltstack(2), sched_getaffinity(2), sched_yield(2), getrlimit(2), clock_getres(2), getrandom(2), and errno(3).
//! No Linux kernel or C library source was read (the clean-room rule).

use crate::cpio;
use crate::fs;
use crate::mem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RandomErr {
    NoSource,
    Fault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VfsErr {
    NoHandle,
    Perm,
    Inval,
    NoEnt,
    NotFile,
    NotEmpty,
    RoFs,
    NoSpc,
    Io,
}

/// What the bridge can do to the foreign process and the world. The memory calls go through `mem::Mapper`.
pub trait Host: mem::Mapper {
    /// Copy from the program's memory (fproc_read); Err on any unmapped page.
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()>;
    /// Copy into the program's memory (fproc_write); Err on any page not writable.
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()>;
    /// Output on fd 1 or 2 (the console's out1 and out2 lines).
    fn out(&mut self, fd: u8, bytes: &[u8]);
    /// The program's FS base (fproc_set_tls); Err if the kernel refused it.
    fn set_fs(&mut self, value: u64) -> Result<(), ()>;
    /// Nanoseconds since boot, whole microseconds, never backwards (call 79, CLOCK_PLAN).
    fn mono_ns(&mut self) -> u64;
    /// Nanoseconds since 1970: the clock read once at the bridge's start plus the monotonic time since.
    fn real_ns(&mut self) -> u64;
    /// Sleep about `ms` milliseconds (the kernel's sleep call).
    fn sleep_ms(&mut self, ms: u64);
    /// One console line from the bridge (a named refusal the program itself cannot see).
    fn note(&mut self, line: &[u8]);
    /// Fill `buf` (`<= 256` bytes) with kernel DRBG secret bytes (`random_fill` call 77).
    fn random_fill(&mut self, buf: &mut [u8]) -> Result<(), RandomErr>;
    /// Wipe a secret stack buffer after use.
    fn wipe_secret(&mut self, buf: &mut [u8]);
    /// True when the bridge holds a persistent `ScopeKind::AppWork` handle for `/work/*`.
    fn has_app_work(&mut self) -> bool { false }
    fn work_stat(&mut self, _rel: &[u8]) -> Result<u64, VfsErr> { Err(VfsErr::NoHandle) }
    fn work_read(&mut self, _rel: &[u8], _off: u64, _buf: &mut [u8]) -> Result<usize, VfsErr> { Err(VfsErr::NoHandle) }
    fn work_write_at(&mut self, _rel: &[u8], _off: u64, _buf: &[u8]) -> Result<usize, VfsErr> { Err(VfsErr::NoHandle) }
    fn work_delete(&mut self, _rel: &[u8]) -> Result<(), VfsErr> { Err(VfsErr::NoHandle) }
    fn work_list(&mut self, _rel: &[u8], _buf: &mut [u8]) -> Result<usize, VfsErr> { Err(VfsErr::NoHandle) }
    fn work_mkdir(&mut self, _rel: &[u8]) -> Result<(), VfsErr> { Err(VfsErr::NoHandle) }
    fn work_rename(&mut self, _old_rel: &[u8], _new_rel: &[u8]) -> Result<(), VfsErr> { Err(VfsErr::NoHandle) }
}

/// The ids a program sees: fixed (COMPAT_L1_PLAN 4).
pub const PID: i64 = 1;
pub const UID: i64 = 1000;
/// uname(2)'s six fields of 65 bytes.
pub const UNAME: [&[u8]; 6] = [b"Linux", b"afrisovera", b"6.1.0-daraja", b"#1 Daraja L1", b"x86_64", b"(none)"];

/// What happens after a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// put this in rax and run on (a value, or -errno)
    Ret(i64),
    /// end the program with this code
    Exit(u64),
}

// errno(3)
pub const EPERM: i64 = 1;
pub const ENOENT: i64 = fs::ENOENT;
pub const EIO: i64 = 5;
pub const EBADF: i64 = fs::EBADF;
pub const EAGAIN: i64 = 11;
pub const EACCES: i64 = fs::EACCES;
pub const EFAULT: i64 = 14;
pub const EEXIST: i64 = fs::EEXIST;
pub const EXDEV: i64 = 18;
pub const ENODEV: i64 = mem::ENODEV;
pub const ENOTDIR: i64 = fs::ENOTDIR;
pub const EISDIR: i64 = fs::EISDIR;
pub const EINVAL: i64 = fs::EINVAL;
pub const EMFILE: i64 = 24;
pub const ENOTTY: i64 = 25;
pub const ENOSPC: i64 = fs::ENOSPC;
pub const ESPIPE: i64 = 29;
pub const EROFS: i64 = fs::EROFS;
pub const ERANGE: i64 = fs::ERANGE;
pub const EDEADLK: i64 = 35;
pub const ENAMETOOLONG: i64 = fs::ENAMETOOLONG;
pub const ENOLCK: i64 = 37;
pub const ENOSYS: i64 = 38;
pub const ENOTEMPTY: i64 = fs::ENOTEMPTY;
pub const ETIMEDOUT: i64 = 110;

const GRND_NONBLOCK: u64 = 0x1;
const GRND_VALID: u64 = 0x1 | 0x2 | 0x4;

const MAX_FDS: usize = 32;
const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;

const TIOCGWINSZ: u64 = 0x5413;
const ARCH_SET_FS: u64 = 0x1002;

const O_ACCMODE: u64 = 3;
const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o200_000;
const O_CLOEXEC: u64 = 0o2_000_000;

const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_GETLK: u64 = 5;
const F_SETLK: u64 = 6;
const F_SETLKW: u64 = 7;
const F_DUPFD_CLOEXEC: u64 = 1030;
const FD_CLOEXEC: u64 = 1;
const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

const POLLIN: i16 = 0x0001;
const POLLOUT: i16 = 0x0004;
const POLLNVAL: i16 = 0x0020;

/// Bytes moved per piece: reads and writes are cut into pieces of this size (the buffer lives on the stack).
/// 4096 bytes matches a single SQLite page and keeps peak bridge stack well under the 64 KiB cap.
const CHUNK: usize = 4096;
/// Maximum NUL-terminated path buffer read per syscall from guest memory (L2a).
pub const MAX_PATH: usize = 256;

#[derive(Clone, Copy)]
enum FdKind<'a> {
    Stdin { data: &'a [u8] },
    Console(u8),
    BundleFile { data: &'a [u8], stat: cpio::Stat, path_hash: u64 },
    BundleDir { path: [u8; 192], len: usize, stat: cpio::Stat },
    MemNode { id: u16, is_dir: bool },
    Work { rel: [u8; 128], rel_len: u8, ino: u64, is_dir: bool },
}

#[derive(Clone, Copy)]
struct FdSlot {
    desc: u8,
    cloexec: bool,
}

#[derive(Clone, Copy)]
struct OpenDesc<'a> {
    kind: FdKind<'a>,
    pos: usize,
    flags: u64,
    refs: u8,
}

const MAX_LOCKS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LockTarget {
    Mem(u16),
    Bundle(u64),
    Work(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LockRange {
    target: LockTarget,
    start: u64,
    end: u64,
    kind: u8,
}

fn lock_target(kind: &FdKind<'_>) -> Option<LockTarget> {
    match kind {
        FdKind::MemNode { id, .. } => Some(LockTarget::Mem(*id)),
        FdKind::BundleFile { stat, .. } | FdKind::BundleDir { stat, .. } => Some(LockTarget::Bundle(stat.ino)),
        FdKind::Work { ino, .. } => Some(LockTarget::Work(*ino)),
        FdKind::Stdin { .. } | FdKind::Console(_) => None,
    }
}

/// The program's open files (with shared open file descriptions across dup/fcntl), byte-range locks,
/// working directory, umask, and writable 8 MiB arena.
pub struct Files<'a> {
    bundle: &'a [u8],
    arena: &'a mut dyn fs::Arena,
    fds: [Option<FdSlot>; MAX_FDS],
    descs: [Option<OpenDesc<'a>>; MAX_FDS],
    locks: [Option<LockRange>; MAX_LOCKS],
    preloaded: mem::PreloadedLibs,
    cwd: [u8; 512],
    cwd_len: usize,
    umask: u32,
    tid_ptr: u64,
    sigmask: u64,
}

impl<'a> Files<'a> {
    pub fn new(bundle: &'a [u8], arena: &'a mut dyn fs::Arena) -> Self {
        let stdin_bytes = match cpio::find(bundle, b"daraja/stdin") {
            Some(cpio::Entry::File(d)) => d,
            _ => &[][..],
        };
        let mut fds = [None; MAX_FDS];
        let mut descs = [None; MAX_FDS];
        descs[0] = Some(OpenDesc { kind: FdKind::Stdin { data: stdin_bytes }, pos: 0, flags: O_RDONLY, refs: 1 });
        descs[1] = Some(OpenDesc { kind: FdKind::Console(1), pos: 0, flags: O_WRONLY, refs: 1 });
        descs[2] = Some(OpenDesc { kind: FdKind::Console(2), pos: 0, flags: O_WRONLY, refs: 1 });
        fds[0] = Some(FdSlot { desc: 0, cloexec: false });
        fds[1] = Some(FdSlot { desc: 1, cloexec: false });
        fds[2] = Some(FdSlot { desc: 2, cloexec: false });
        Files {
            bundle,
            arena,
            fds,
            descs,
            locks: [None; MAX_LOCKS],
            preloaded: mem::PreloadedLibs::new(),
            cwd: [0u8; 512],
            cwd_len: 0,
            umask: 0o022,
            tid_ptr: 0,
            sigmask: 0,
        }
    }

    pub fn set_preloaded(&mut self, libs: mem::PreloadedLibs) {
        self.preloaded = libs;
    }

    fn preloaded_for_fd(&self, fd: i64) -> Option<mem::PreloadedLib> {
        let i = usize::try_from(fd).ok().filter(|&x| x < MAX_FDS)?;
        let d = self.desc(i as u64)?;
        if d.flags & O_ACCMODE == O_WRONLY {
            return None;
        }
        match d.kind {
            FdKind::BundleFile { stat, path_hash, .. } => self.preloaded.find(path_hash, stat.ino).copied(),
            _ => None,
        }
    }

    fn clear_locks(&mut self, target: LockTarget) {
        for slot in &mut self.locks {
            if slot.is_some_and(|l| l.target == target) {
                *slot = None;
            }
        }
    }

    fn apply_lock(&mut self, target: LockTarget, lo: u64, hi: u64, kind: u8) -> Result<(), i64> {
        let mut next = [None; MAX_LOCKS + 2];
        let mut count = 0usize;
        let mut other = 0usize;
        for l in self.locks.iter().flatten() {
            if l.target != target {
                other += 1;
            } else if l.end <= lo || l.start >= hi {
                next[count] = Some(*l);
                count += 1;
            } else {
                if l.start < lo {
                    next[count] = Some(LockRange { target, start: l.start, end: lo, kind: l.kind });
                    count += 1;
                }
                if l.end > hi {
                    next[count] = Some(LockRange { target, start: hi, end: l.end, kind: l.kind });
                    count += 1;
                }
            }
        }
        if kind != F_UNLCK as u8 {
            next[count] = Some(LockRange { target, start: lo, end: hi, kind });
            count += 1;
        }
        for i in 1..count {
            let mut j = i;
            while j > 0 && next[j - 1].unwrap().start > next[j].unwrap().start {
                next.swap(j - 1, j);
                j -= 1;
            }
        }
        let mut merged = 0usize;
        for i in 0..count {
            let cur = next[i].unwrap();
            if merged > 0 {
                let prev = next[merged - 1].as_mut().unwrap();
                if prev.end == cur.start && prev.kind == cur.kind {
                    prev.end = cur.end;
                    continue;
                }
            }
            next[merged] = Some(cur);
            merged += 1;
        }
        if other + merged > MAX_LOCKS {
            return Err(-ENOLCK);
        }
        let mut out = [None; MAX_LOCKS];
        let mut idx = 0usize;
        for l in self.locks.iter().flatten() {
            if l.target != target {
                out[idx] = Some(*l);
                idx += 1;
            }
        }
        for i in 0..merged {
            out[idx] = next[i];
            idx += 1;
        }
        self.locks = out;
        Ok(())
    }

    fn slot(&self, fd: u64) -> Option<FdSlot> {
        let i = fd_slot(fd)?;
        self.fds[i]
    }

    fn desc(&self, fd: u64) -> Option<OpenDesc<'a>> {
        let s = self.slot(fd)?;
        self.descs[s.desc as usize]
    }

    fn desc_mut(&mut self, fd: u64) -> Option<&mut OpenDesc<'a>> {
        let s = self.slot(fd)?;
        self.descs[s.desc as usize].as_mut()
    }

    fn open_new(&mut self, slot: usize, kind: FdKind<'a>, flags: u64, cloexec: bool) -> i64 {
        let Some(d) = (0..MAX_FDS).find(|&k| self.descs[k].is_none()) else {
            return -EMFILE;
        };
        self.descs[d] = Some(OpenDesc { kind, pos: 0, flags, refs: 1 });
        self.fds[slot] = Some(FdSlot { desc: d as u8, cloexec });
        slot as i64
    }

    /// Return the readable file slice for `MAP_PRIVATE` file `mmap`.
    fn readable_slice(&mut self, fd: i64) -> Result<&[u8], i64> {
        let i = usize::try_from(fd).map_err(|_| -EBADF)?;
        if i >= MAX_FDS {
            return Err(-EBADF);
        }
        let d = self.desc(i as u64).ok_or(-EBADF)?;
        if matches!(d.kind, FdKind::Stdin { .. } | FdKind::Console(_)) {
            return Err(-ENODEV);
        }
        if d.flags & O_ACCMODE == O_WRONLY {
            return Err(-EACCES);
        }
        match d.kind {
            FdKind::BundleFile { data, .. } => Ok(data),
            FdKind::MemNode { id, is_dir: false } => {
                let buf = self.arena.get().ok_or(-EBADF)?;
                fs::file_slice(buf, id).ok_or(-EBADF)
            }
            _ => Err(-ENODEV),
        }
    }
}

fn fd_slot(fd: u64) -> Option<usize> {
    usize::try_from(fd).ok().filter(|&i| i < MAX_FDS)
}

fn close_slot(files: &mut Files, i: usize) {
    if let Some(s) = files.fds[i].take() {
        let di = s.desc as usize;
        // POSIX fcntl(2): closing any fd referring to a file drops all process locks on that file, even if dup'd or
        // separately opened descriptors remain open.
        if let Some(d) = files.descs[di].as_ref() {
            if let Some(t) = lock_target(&d.kind) {
                files.clear_locks(t);
            }
        }
        let mut last = false;
        if let Some(d) = files.descs[di].as_mut() {
            d.refs = d.refs.saturating_sub(1);
            last = d.refs == 0;
        }
        if last {
            if let Some(old) = files.descs[di].take() {
                if let FdKind::MemNode { id, .. } = old.kind {
                    fs::open_dec(files.arena, id);
                }
            }
        }
    }
}

fn default_ids(files: &Files) -> (u32, u32, u64) {
    let root = cpio::find_stat(files.bundle, b"");
    match root {
        Some(st) => (st.uid, st.gid, st.mtime),
        None => (UID as u32, UID as u32, 0),
    }
}

fn now_sec(h: &mut dyn Host) -> u64 {
    h.real_ns() / 1_000_000_000
}

/// Read a NUL-terminated path from the program in up to `MAX_PATH` bytes, clipped at `4 KiB` page boundaries so
/// a short path near the end of a mapped page before an unmapped guard page never faults.
fn read_path(h: &mut dyn Host, addr: u64, out: &mut [u8; MAX_PATH]) -> Result<usize, i64> {
    let mut n = 0usize;
    let mut chunk = [0u8; MAX_PATH];
    while n < out.len() {
        let cur = addr.checked_add(n as u64).ok_or(-EFAULT)?;
        let page_rem = 4096 - (cur as usize & 0xFFF);
        let take = (out.len() - n).min(page_rem);
        h.read_mem(cur, &mut chunk[..take]).map_err(|_| -EFAULT)?;
        if let Some(pos) = chunk[..take].iter().position(|&b| b == 0) {
            out[n..n + pos].copy_from_slice(&chunk[..pos]);
            return Ok(n + pos);
        }
        out[n..n + take].copy_from_slice(&chunk[..take]);
        n += take;
    }
    Err(-ENAMETOOLONG)
}

fn is_allowed_norm_path(norm: &[u8]) -> bool {
    norm.is_empty()
        || norm == b"tmp"
        || norm.starts_with(b"tmp/")
        || norm == b"work"
        || norm.starts_with(b"work/")
        || norm == b"data"
        || norm.starts_with(b"data/")
        || norm == b"lib"
        || norm.starts_with(b"lib/")
}

fn work_rel(norm: &[u8]) -> Option<&[u8]> {
    if norm == b"work" {
        Some(b"")
    } else if norm.starts_with(b"work/") {
        Some(&norm[5..])
    } else {
        None
    }
}

fn work_ino(rel: &[u8]) -> u64 {
    if rel.is_empty() { 0x20001 } else { 0x20002 + (mem::hash_path(rel) & 0xFFFF_FFFF) }
}

fn pack_work_rel(rel: &[u8]) -> Result<([u8; 128], u8), i64> {
    if rel.len() > 128 {
        return Err(-ENAMETOOLONG);
    }
    let mut b = [0u8; 128];
    b[..rel.len()].copy_from_slice(rel);
    Ok((b, rel.len() as u8))
}

#[inline(never)]
fn map_vfs_err(e: VfsErr) -> i64 {
    match e {
        VfsErr::NoHandle | VfsErr::Perm => -EACCES,
        VfsErr::Inval => -EINVAL,
        VfsErr::NoEnt => -ENOENT,
        VfsErr::NotFile => -ENOTDIR,
        VfsErr::NotEmpty => -ENOTEMPTY,
        VfsErr::RoFs => -EROFS,
        VfsErr::NoSpc => -ENOSPC,
        VfsErr::Io => -EIO,
    }
}

#[inline(never)]
fn work_probe_kind(h: &mut dyn Host, rel: &[u8]) -> Result<(bool, u64), i64> {
    if rel.is_empty() {
        return Ok((true, 0));
    }
    if rel.len() > 128 {
        return Err(-ENAMETOOLONG);
    }
    match h.work_stat(rel) {
        Ok(sz) => Ok((false, sz)),
        Err(VfsErr::NotFile) => {
            let mut probe = [0u8; 64];
            match h.work_list(rel, &mut probe) {
                Ok(_) => Ok((true, 0)),
                Err(e) => Err(map_vfs_err(e)),
            }
        }
        Err(e) => Err(map_vfs_err(e)),
    }
}

fn work_check_parent(h: &mut dyn Host, rel: &[u8]) -> Result<(), i64> {
    if let Some(pos) = rel.iter().rposition(|&b| b == b'/') {
        let (is_dir, _) = work_probe_kind(h, &rel[..pos])?;
        if !is_dir {
            return Err(-ENOTDIR);
        }
    }
    Ok(())
}

fn parse_vfs_list_nth(data: &[u8], nth: usize, name_out: &mut [u8; 256]) -> Option<(usize, bool, u64)> {
    let mut idx = 0usize;
    for line in data.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        if idx == nth {
            let mut parts = line.split(|&b| b == b'\t');
            let kind = parts.next()?;
            let name = parts.next()?;
            let nl = name.len().min(255);
            name_out[..nl].copy_from_slice(&name[..nl]);
            return Some((nl, kind == b"D", work_ino(&name_out[..nl])));
        }
        idx += 1;
    }
    None
}

fn write_work_norm(rel: &[u8; 128], rel_len: u8, out: &mut [u8]) -> Result<usize, i64> {
    let rlen = rel_len as usize;
    let need = if rlen > 0 { 5 + rlen } else { 4 };
    if need > out.len() {
        return Err(-ENAMETOOLONG);
    }
    out[..4].copy_from_slice(b"work");
    if rlen > 0 {
        out[4] = b'/';
        out[5..5 + rlen].copy_from_slice(&rel[..rlen]);
    }
    Ok(need)
}

/// Resolve `raw_path` relative to `dirfd` (`AT_FDCWD` uses `cwd`), routing through `cpio::normalise`
/// (rejecting NUL and `..` escapes). Returns `(norm_len, trailing_slash)`.
#[inline(never)]
fn resolve_path(
    files: &mut Files,
    dirfd: u64,
    raw: &[u8],
    norm_out: &mut [u8; 4096],
) -> Result<(usize, bool), i64> {
    if raw.contains(&0) {
        return Err(-ENOENT);
    }
    let trailing_slash = raw.len() > 1 && raw[raw.len() - 1] == b'/';
    if !raw.is_empty() && raw[0] == b'/' {
        let n = cpio::normalise(raw, norm_out).ok_or(-ENOENT)?.len();
        return Ok((n, trailing_slash));
    }
    let mut combined = [0u8; 4096];
    let base_len = if (dirfd as i32) == AT_FDCWD {
        combined[..files.cwd_len].copy_from_slice(&files.cwd[..files.cwd_len]);
        files.cwd_len
    } else {
        let Some(f) = files.desc(dirfd) else { return Err(-EBADF) };
        match f.kind {
            FdKind::BundleDir { path, len, .. } => {
                combined[..len].copy_from_slice(&path[..len]);
                len
            }
            FdKind::MemNode { id, is_dir: true } => {
                fs::path_of(files.arena, id, &mut combined).ok_or(-ENOENT)?
            }
            FdKind::Work { rel, rel_len, is_dir: true, .. } => write_work_norm(&rel, rel_len, &mut combined)?,
            _ => return Err(-ENOTDIR),
        }
    };
    if raw.is_empty() {
        return Err(-ENOENT);
    }
    let need = if base_len > 0 { base_len + 1 + raw.len() } else { raw.len() };
    if need > combined.len() {
        return Err(-ENAMETOOLONG);
    }
    let mut at = base_len;
    if base_len > 0 {
        combined[at] = b'/';
        at += 1;
    }
    combined[at..at + raw.len()].copy_from_slice(raw);
    let n = cpio::normalise(&combined[..at + raw.len()], norm_out).ok_or(-ENOENT)?.len();
    Ok((n, trailing_slash))
}

#[inline(never)]
fn resolve_user_path(
    h: &mut dyn Host,
    files: &mut Files,
    dirfd: u64,
    path_ptr: u64,
    norm_out: &mut [u8; 4096],
) -> Result<(usize, bool), i64> {
    let mut raw = [0u8; MAX_PATH];
    let n = read_path(h, path_ptr, &mut raw)?;
    let (norm_len, trailing_slash) = resolve_path(files, dirfd, &raw[..n], norm_out)?;
    if !is_allowed_norm_path(&norm_out[..norm_len]) {
        return Err(-EACCES);
    }
    Ok((norm_len, trailing_slash))
}

fn open_existing_checks(is_dir: bool, acc: u64, flags: u64, trailing_slash: bool) -> Result<(), i64> {
    if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
        return Err(-EEXIST);
    }
    if is_dir {
        if acc != O_RDONLY || flags & (O_CREAT | O_TRUNC) != 0 {
            return Err(-EISDIR);
        }
    } else if trailing_slash || flags & O_DIRECTORY != 0 {
        return Err(-ENOTDIR);
    }
    Ok(())
}

fn open_create_checks(flags: u64, trailing_slash: bool) -> Result<(), i64> {
    if flags & O_CREAT == 0 {
        return Err(-ENOENT);
    }
    if trailing_slash {
        return Err(-EISDIR);
    }
    if flags & O_DIRECTORY != 0 {
        return Err(-ENOTDIR);
    }
    Ok(())
}

#[inline(never)]
fn openat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, flags: u64, mode: u64) -> i64 {
    if flags & O_ACCMODE == 3 {
        return -EINVAL;
    }
    let mut norm_buf = [0u8; 4096];
    let (norm_len, trailing_slash) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    let Some(slot) = (0..MAX_FDS).find(|&i| files.fds[i].is_none()) else {
        return -EMFILE;
    };
    let cloexec = flags & O_CLOEXEC != 0;
    let acc = flags & O_ACCMODE;
    let (uid, gid, _) = default_ids(files);
    let now = now_sec(h);

    if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        let Ok((rb, rlen)) = pack_work_rel(rel) else {
            return -ENAMETOOLONG;
        };
        let ino = work_ino(rel);
        match work_probe_kind(h, rel) {
            Ok((is_dir, _)) => {
                if let Err(e) = open_existing_checks(is_dir, acc, flags, trailing_slash) {
                    return e;
                }
                if !is_dir && flags & O_TRUNC != 0 && (acc == O_WRONLY || acc == O_RDWR) {
                    if let Err(e) = h.work_write_at(rel, 0, &[]) {
                        return map_vfs_err(e);
                    }
                }
                let fl = if is_dir { acc } else { acc | (flags & O_APPEND) };
                files.open_new(slot, FdKind::Work { rel: rb, rel_len: rlen, ino, is_dir }, fl, cloexec)
            }
            Err(e) if e == -ENOENT => {
                if let Err(ce) = open_create_checks(flags, trailing_slash) {
                    return ce;
                }
                if let Err(pe) = work_check_parent(h, rel) {
                    return pe;
                }
                if let Err(we) = h.work_write_at(rel, 0, &[]) {
                    return map_vfs_err(we);
                }
                files.open_new(slot, FdKind::Work { rel: rb, rel_len: rlen, ino, is_dir: false }, acc | (flags & O_APPEND), cloexec)
            }
            Err(e) => e,
        }
    } else if fs::is_mem_path(norm) {
        match fs::stat_path(files.arena, norm, uid, gid, now) {
            Ok(st) => {
                if let Err(e) = open_existing_checks(st.is_dir, acc, flags, trailing_slash) {
                    return e;
                }
                if !st.is_dir && flags & O_TRUNC != 0 && (acc == O_WRONLY || acc == O_RDWR) {
                    if let Err(e) = fs::truncate(files.arena, st.id, 0, now) {
                        return e;
                    }
                }
                fs::open_inc(files.arena, st.id, uid, gid, now);
                let fl = if st.is_dir { acc } else { acc | (flags & O_APPEND) };
                files.open_new(slot, FdKind::MemNode { id: st.id, is_dir: st.is_dir }, fl, cloexec)
            }
            Err(e) if e == -ENOENT => {
                if let Err(ce) = open_create_checks(flags, trailing_slash) {
                    return ce;
                }
                let st = match fs::create(files.arena, norm, false, (mode as u32) & !files.umask, uid, gid, now) {
                    Ok(st) => st,
                    Err(e) => return e,
                };
                fs::open_inc(files.arena, st.id, uid, gid, now);
                files.open_new(slot, FdKind::MemNode { id: st.id, is_dir: false }, acc | (flags & O_APPEND), cloexec)
            }
            Err(e) => e,
        }
    } else {
        if acc != O_RDONLY || flags & (O_CREAT | O_TRUNC) != 0 {
            return -EROFS;
        }
        let Some(st) = cpio::find_stat(files.bundle, norm) else {
            return -ENOENT;
        };
        if st.is_dir {
            if norm.len() > 192 {
                return -ENAMETOOLONG;
            }
            let mut p = [0u8; 192];
            p[..norm.len()].copy_from_slice(norm);
            files.open_new(slot, FdKind::BundleDir { path: p, len: norm.len(), stat: st }, O_RDONLY, cloexec)
        } else {
            if trailing_slash || flags & O_DIRECTORY != 0 {
                return -ENOTDIR;
            }
            let data = match cpio::find(files.bundle, norm) {
                Some(cpio::Entry::File(d)) => d,
                _ => return -ENOENT,
            };
            files.open_new(slot, FdKind::BundleFile { data, stat: st, path_hash: mem::hash_path(norm) }, O_RDONLY, cloexec)
        }
    }
}

fn copy_slice_to_user(h: &mut dyn Host, buf: u64, data: &[u8], pos: usize, total_want: usize) -> (usize, Option<i64>) {
    let left = data.len().saturating_sub(pos);
    let n = total_want.min(left);
    let mut done = 0usize;
    while done < n {
        let k = (n - done).min(CHUNK);
        let Some(dst) = buf.checked_add(done as u64) else {
            return (done, Some(-EFAULT));
        };
        if h.write_mem(dst, &data[pos + done..pos + done + k]).is_err() {
            return (done, Some(-EFAULT));
        }
        done += k;
    }
    (done, None)
}

#[inline(never)]
fn read_at_pos(h: &mut dyn Host, files: &mut Files, fd: u64, buf: u64, count: u64, explicit_pos: Option<usize>) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    if f.flags & O_ACCMODE == O_WRONLY {
        return -EBADF;
    }
    let pos = explicit_pos.unwrap_or(f.pos);
    let mut piece = [0u8; CHUNK];
    let total_want = count as usize;
    let mut done = 0usize;
    let mut err: Option<i64> = None;

    match f.kind {
        FdKind::Console(_) => return -EBADF,
        FdKind::BundleDir { .. } | FdKind::MemNode { is_dir: true, .. } | FdKind::Work { is_dir: true, .. } => return -EISDIR,
        FdKind::Stdin { data } => {
            if explicit_pos.is_some() {
                return -ESPIPE;
            }
            let (d, e) = copy_slice_to_user(h, buf, data, pos, total_want);
            done = d;
            err = e;
        }
        FdKind::BundleFile { data, .. } => {
            let (d, e) = copy_slice_to_user(h, buf, data, pos, total_want);
            done = d;
            err = e;
        }
        FdKind::Work { .. } | FdKind::MemNode { is_dir: false, .. } => {
            while done < total_want {
                let want = (total_want - done).min(CHUNK);
                let got = match f.kind {
                    FdKind::Work { rel, rel_len, .. } => match h.work_read(&rel[..rel_len as usize], (pos + done) as u64, &mut piece[..want]) {
                        Ok(g) => g,
                        Err(e) => { err = Some(map_vfs_err(e)); break; }
                    },
                    FdKind::MemNode { id, .. } => match fs::read_at(files.arena, id, pos + done, &mut piece[..want]) {
                        Ok(g) => g,
                        Err(e) => { err = Some(e); break; }
                    },
                    _ => break,
                };
                if got == 0 {
                    break;
                }
                let Some(dst) = buf.checked_add(done as u64) else {
                    err = Some(-EFAULT);
                    break;
                };
                if h.write_mem(dst, &piece[..got]).is_err() {
                    err = Some(-EFAULT);
                    break;
                }
                done += got;
                if got < want {
                    break;
                }
            }
        }
    }
    if done > 0 && explicit_pos.is_none() {
        if let Some(slot_f) = files.desc_mut(fd) {
            slot_f.pos = pos + done;
        }
    }
    if done > 0 { done as i64 } else { err.unwrap_or(0) }
}

#[inline(never)]
fn write_at_pos(h: &mut dyn Host, files: &mut Files, fd: u64, buf: u64, count: u64, explicit_pos: Option<usize>) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    match f.kind {
        FdKind::Console(c) => {
            if explicit_pos.is_some() {
                return -ESPIPE;
            }
            let mut done = 0u64;
            let mut piece = [0u8; CHUNK];
            while done < count {
                let k = (count - done).min(CHUNK as u64) as usize;
                let Some(src) = buf.checked_add(done) else {
                    return if done == 0 { -EFAULT } else { done as i64 };
                };
                if h.read_mem(src, &mut piece[..k]).is_err() {
                    return if done == 0 { -EFAULT } else { done as i64 };
                }
                h.out(c, &piece[..k]);
                done += k as u64;
            }
            done as i64
        }
        FdKind::Stdin { .. } => if explicit_pos.is_some() { -ESPIPE } else { -EBADF },
        FdKind::BundleFile { .. } | FdKind::BundleDir { .. } | FdKind::MemNode { is_dir: true, .. } | FdKind::Work { is_dir: true, .. } => -EBADF,
        FdKind::Work { .. } | FdKind::MemNode { is_dir: false, .. } => {
            if f.flags & O_ACCMODE == O_RDONLY {
                return -EBADF;
            }
            let Ok(count_usize) = usize::try_from(count) else { return -ENOSPC };
            let (uid, gid, _) = default_ids(files);
            let now = now_sec(h);
            let mut piece = [0u8; CHUNK];
            let write_pos = match f.kind {
                FdKind::Work { rel, rel_len, .. } => {
                    let r = &rel[..rel_len as usize];
                    let cur_sz = match h.work_stat(r) {
                        Ok(sz) => sz as usize,
                        Err(e) => return map_vfs_err(e),
                    };
                    let wp = explicit_pos.unwrap_or(if f.flags & O_APPEND != 0 { cur_sz } else { f.pos });
                    if count_usize == 0 {
                        return 0;
                    }
                    let mut pad = cur_sz;
                    while pad < wp {
                        let step = (wp - pad).min(CHUNK);
                        if let Err(e) = h.work_write_at(r, pad as u64, &piece[..step]) {
                            return map_vfs_err(e);
                        }
                        pad += step;
                    }
                    wp
                }
                FdKind::MemNode { id, .. } => {
                    let wp = match explicit_pos {
                        Some(p) => p,
                        None if f.flags & O_APPEND != 0 => match fs::stat_id(files.arena, id, uid, gid, now) {
                            Some(st) => st.size,
                            None => return -EBADF,
                        },
                        None => f.pos,
                    };
                    if let Err(e) = fs::check_write_room(files.arena, id, wp, count_usize) {
                        return e;
                    }
                    wp
                }
                _ => return -EBADF,
            };
            let mut done = 0usize;
            let mut err: Option<i64> = None;
            while done < count_usize {
                let k = (count_usize - done).min(CHUNK);
                let Some(src) = buf.checked_add(done as u64) else {
                    err = Some(-EFAULT);
                    break;
                };
                if h.read_mem(src, &mut piece[..k]).is_err() {
                    err = Some(-EFAULT);
                    break;
                }
                match f.kind {
                    FdKind::Work { rel, rel_len, .. } => {
                        if let Err(e) = h.work_write_at(&rel[..rel_len as usize], (write_pos + done) as u64, &piece[..k]) {
                            err = Some(map_vfs_err(e));
                            break;
                        }
                    }
                    FdKind::MemNode { id, .. } => {
                        if let Err(e) = fs::write_at(files.arena, id, write_pos + done, &piece[..k], now) {
                            err = Some(e);
                            break;
                        }
                    }
                    _ => break,
                }
                done += k;
            }
            if done > 0 && explicit_pos.is_none() {
                if let Some(slot_f) = files.desc_mut(fd) {
                    slot_f.pos = write_pos + done;
                }
            }
            if done > 0 { done as i64 } else { err.unwrap_or(0) }
        }
    }
}

fn writev(h: &mut dyn Host, files: &mut Files, fd: u64, iov: u64, cnt: u64) -> i64 {
    if cnt > 1024 {
        return -EINVAL;
    }
    let mut total = 0i64;
    for i in 0..cnt {
        let mut e = [0u8; 16];
        if h.read_mem(iov + i * 16, &mut e).is_err() {
            return if total == 0 { -EFAULT } else { total };
        }
        let base = u64::from_le_bytes(e[0..8].try_into().unwrap_or([0; 8]));
        let len = u64::from_le_bytes(e[8..16].try_into().unwrap_or([0; 8]));
        let r = write_at_pos(h, files, fd, base, len, None);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
    }
    total
}

fn readv(h: &mut dyn Host, files: &mut Files, fd: u64, iov: u64, cnt: u64) -> i64 {
    if cnt > 1024 {
        return -EINVAL;
    }
    let mut total = 0i64;
    for i in 0..cnt {
        let mut e = [0u8; 16];
        if h.read_mem(iov + i * 16, &mut e).is_err() {
            return if total == 0 { -EFAULT } else { total };
        }
        let base = u64::from_le_bytes(e[0..8].try_into().unwrap_or([0; 8]));
        let len = u64::from_le_bytes(e[8..16].try_into().unwrap_or([0; 8]));
        let r = read_at_pos(h, files, fd, base, len, None);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
        if (r as u64) < len {
            break;
        }
    }
    total
}

fn file_end_len(h: &mut dyn Host, files: &mut Files, kind: &FdKind<'_>) -> Result<i64, i64> {
    let (uid, gid, _) = default_ids(files);
    let now = now_sec(h);
    match kind {
        FdKind::Stdin { .. } | FdKind::Console(_) => Err(-ESPIPE),
        FdKind::BundleFile { data, .. } => Ok(data.len() as i64),
        FdKind::BundleDir { .. } | FdKind::MemNode { is_dir: true, .. } | FdKind::Work { is_dir: true, .. } => Ok(0),
        FdKind::MemNode { id, is_dir: false } => fs::stat_id(files.arena, *id, uid, gid, now)
            .map(|st| st.size as i64)
            .ok_or(-EBADF),
        FdKind::Work { rel, rel_len, is_dir: false, .. } => h.work_stat(&rel[..*rel_len as usize])
            .map(|sz| sz as i64)
            .map_err(map_vfs_err),
    }
}

fn lseek(h: &mut dyn Host, files: &mut Files, fd: u64, off: i64, whence: u64) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    let end_len = match file_end_len(h, files, &f.kind) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let base = match whence {
        0 => 0i64,
        1 => f.pos as i64,
        2 => end_len,
        _ => return -EINVAL,
    };
    match base.checked_add(off).filter(|&v| v >= 0) {
        Some(v) => {
            if let Some(slot_f) = files.desc_mut(fd) {
                slot_f.pos = v as usize;
            }
            v
        }
        None => -EINVAL,
    }
}

fn dup_into(files: &mut Files, old_fd: u64, min_slot: usize, exact: bool, cloexec: bool) -> i64 {
    let Some(old_i) = fd_slot(old_fd) else { return -EBADF };
    let Some(orig_slot) = files.fds[old_i] else { return -EBADF };
    let new_i = if exact {
        if min_slot >= MAX_FDS {
            return -EBADF;
        }
        if old_i == min_slot {
            return min_slot as i64;
        }
        close_slot(files, min_slot);
        min_slot
    } else {
        if min_slot >= MAX_FDS {
            return -EINVAL;
        }
        match (min_slot..MAX_FDS).find(|&i| files.fds[i].is_none()) {
            Some(i) => i,
            None => return -EMFILE,
        }
    };
    if let Some(d) = files.descs[orig_slot.desc as usize].as_mut() {
        d.refs += 1;
    }
    files.fds[new_i] = Some(FdSlot { desc: orig_slot.desc, cloexec });
    new_i as i64
}

fn fill_stat(dev: u64, ino: u64, nlink: u64, mode: u32, uid: u32, gid: u32, size: u64, mtime: u64) -> [u8; 144] {
    let mut st = [0u8; 144];
    st[0..8].copy_from_slice(&dev.to_le_bytes());
    st[8..16].copy_from_slice(&ino.to_le_bytes());
    st[16..24].copy_from_slice(&nlink.to_le_bytes());
    st[24..28].copy_from_slice(&mode.to_le_bytes());
    st[28..32].copy_from_slice(&uid.to_le_bytes());
    st[32..36].copy_from_slice(&gid.to_le_bytes());
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..64].copy_from_slice(&4096u64.to_le_bytes());
    let blocks = if size == 0 { 0 } else { ((size + 4095) & !4095) / 512 };
    st[64..72].copy_from_slice(&blocks.to_le_bytes());
    for at in [72usize, 88, 104] {
        st[at..at + 8].copy_from_slice(&mtime.to_le_bytes());
    }
    st
}

fn mem_nlink(ms: &fs::MemStat) -> u64 {
    if ms.is_dir { 2 } else if ms.unlinked { 0 } else { 1 }
}

fn fstat(h: &mut dyn Host, files: &mut Files, fd: u64, out: u64) -> i64 {
    let Some(i) = fd_slot(fd) else { return -EBADF };
    let Some(f) = files.desc(fd) else { return -EBADF };
    let (uid, gid, root_mtime) = default_ids(files);
    let now = now_sec(h);
    let st = match f.kind {
        FdKind::Stdin { .. } | FdKind::Console(_) => fill_stat(0, 1 + i as u64, 1, 0o020620, uid, gid, 0, root_mtime),
        FdKind::BundleFile { stat, .. } => {
            fill_stat(1, stat.ino, 1, stat.mode, stat.uid, stat.gid, stat.size as u64, stat.mtime)
        }
        FdKind::BundleDir { stat, .. } => {
            fill_stat(1, stat.ino, 2, stat.mode, stat.uid, stat.gid, 0, stat.mtime)
        }
        FdKind::MemNode { id, .. } => {
            let Some(ms) = fs::stat_id(files.arena, id, uid, gid, now) else { return -EBADF };
            fill_stat(2, ms.ino, mem_nlink(&ms), ms.mode, ms.uid, ms.gid, ms.size as u64, ms.mtime)
        }
        FdKind::Work { ino, is_dir: true, .. } => {
            fill_stat(3, ino, 2, fs::S_IFDIR | 0o755, uid, gid, 0, root_mtime)
        }
        FdKind::Work { rel, rel_len, ino, is_dir: false } => {
            let sz = match h.work_stat(&rel[..rel_len as usize]) {
                Ok(s) => s,
                Err(e) => return map_vfs_err(e),
            };
            fill_stat(3, ino, 1, fs::S_IFREG | 0o644, uid, gid, sz, root_mtime)
        }
    };
    if h.write_mem(out, &st).is_err() { -EFAULT } else { 0 }
}

#[inline(never)]
fn newfstatat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, out: u64, flags: u64) -> i64 {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return -EINVAL;
    }
    let mut b0 = [0u8; 1];
    if h.read_mem(path_ptr, &mut b0).is_err() {
        return -EFAULT;
    }
    if b0[0] == 0 {
        return if flags & AT_EMPTY_PATH != 0 {
            fstat(h, files, dirfd, out)
        } else {
            -ENOENT
        };
    }
    let mut norm_buf = [0u8; 4096];
    let (norm_len, trailing_slash) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    let (uid, gid, root_mtime) = default_ids(files);
    let now = now_sec(h);
    let st = if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        let (is_dir, sz) = match work_probe_kind(h, rel) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if trailing_slash && !is_dir {
            return -ENOTDIR;
        }
        let ino = work_ino(rel);
        let (nlink, mode) = if is_dir { (2, fs::S_IFDIR | 0o755) } else { (1, fs::S_IFREG | 0o644) };
        fill_stat(3, ino, nlink, mode, uid, gid, sz, root_mtime)
    } else if fs::is_mem_path(norm) {
        match fs::stat_path(files.arena, norm, uid, gid, now) {
            Ok(ms) => {
                if trailing_slash && !ms.is_dir {
                    return -ENOTDIR;
                }
                fill_stat(2, ms.ino, mem_nlink(&ms), ms.mode, ms.uid, ms.gid, ms.size as u64, ms.mtime)
            }
            Err(e) => return e,
        }
    } else {
        let Some(bs) = cpio::find_stat(files.bundle, norm) else {
            return -ENOENT;
        };
        if trailing_slash && !bs.is_dir {
            return -ENOTDIR;
        }
        let nlink = if bs.is_dir { 2 } else { 1 };
        fill_stat(1, bs.ino, nlink, bs.mode, bs.uid, bs.gid, bs.size as u64, bs.mtime)
    };
    if h.write_mem(out, &st).is_err() { -EFAULT } else { 0 }
}

#[inline(never)]
fn getdents64(h: &mut dyn Host, files: &mut Files, fd: u64, dirp: u64, count: u64) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    match f.kind {
        FdKind::BundleDir { .. } | FdKind::MemNode { is_dir: true, .. } | FdKind::Work { is_dir: true, .. } => {}
        _ => return -ENOTDIR,
    }
    let mut work_buf = [0u8; 4096];
    let mut work_len = 0usize;
    if let FdKind::Work { rel, rel_len, is_dir: true, .. } = f.kind {
        match h.work_list(&rel[..rel_len as usize], &mut work_buf) {
            Ok(n) => work_len = n,
            Err(e) => return map_vfs_err(e),
        }
    }
    let cap = (count as usize).min(64 * 1024);
    let mut idx = f.pos;
    let mut written = 0usize;
    let mut name_buf = [0u8; 256];

    loop {
        let mut entry_len = 0usize;
        let mut is_dir = true;
        let mut ino = 1u64;
        let has_entry = if idx == 0 {
            name_buf[0] = b'.';
            entry_len = 1;
            ino = match f.kind {
                FdKind::BundleDir { stat, .. } => stat.ino,
                FdKind::MemNode { id, .. } => 0x10000 + id as u64,
                FdKind::Work { ino, .. } => ino,
                _ => 1,
            };
            true
        } else if idx == 1 {
            name_buf[0] = b'.';
            name_buf[1] = b'.';
            entry_len = 2;
            ino = 1;
            true
        } else {
            let child_nth = idx - 2;
            match f.kind {
                FdKind::MemNode { id, .. } => {
                    if let Some((nl, d, c_ino)) = fs::dir_nth(files.arena, id, child_nth, &mut name_buf) {
                        entry_len = nl;
                        is_dir = d;
                        ino = c_ino;
                        true
                    } else {
                        false
                    }
                }
                FdKind::Work { is_dir: true, .. } => {
                    if let Some((nl, d, c_ino)) = parse_vfs_list_nth(&work_buf[..work_len], child_nth, &mut name_buf) {
                        entry_len = nl;
                        is_dir = d;
                        ino = c_ino;
                        true
                    } else {
                        false
                    }
                }
                FdKind::BundleDir { path, len, .. } => {
                    let dir = &path[..len];
                    if dir.is_empty() && child_nth < 2 {
                        if child_nth == 0 {
                            name_buf[..3].copy_from_slice(b"tmp");
                            entry_len = 3;
                            ino = 0x10000;
                        } else {
                            name_buf[..4].copy_from_slice(b"work");
                            entry_len = 4;
                            ino = 0x10001;
                        }
                        true
                    } else {
                        let b_nth = if dir.is_empty() { child_nth - 2 } else { child_nth };
                        if let Some((nm, d, c_ino)) = cpio::dir_nth(files.bundle, dir, b_nth) {
                            let nl = nm.len().min(255);
                            name_buf[..nl].copy_from_slice(&nm[..nl]);
                            entry_len = nl;
                            is_dir = d;
                            ino = c_ino;
                            true
                        } else {
                            false
                        }
                    }
                }
                _ => false,
            }
        };
        if !has_entry {
            break;
        }
        let reclen = (19 + entry_len + 1 + 7) & !7;
        if written + reclen > cap {
            if written == 0 {
                return -EINVAL;
            }
            break;
        }
        let mut rec = [0u8; 280];
        rec[0..8].copy_from_slice(&ino.to_le_bytes());
        rec[8..16].copy_from_slice(&((idx + 1) as i64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = if is_dir { DT_DIR } else { DT_REG };
        rec[19..19 + entry_len].copy_from_slice(&name_buf[..entry_len]);
        rec[19 + entry_len] = 0;
        if h.write_mem(dirp + written as u64, &rec[..reclen]).is_err() {
            return if written == 0 { -EFAULT } else { written as i64 };
        }
        written += reclen;
        idx += 1;
    }
    if let Some(slot_f) = files.desc_mut(fd) {
        slot_f.pos = idx;
    }
    written as i64
}

#[inline(never)]
fn mkdirat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, mode: u64) -> i64 {
    let mut norm_buf = [0u8; 4096];
    let (norm_len, _) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        if rel.is_empty() {
            return -EEXIST;
        }
        match work_probe_kind(h, rel) {
            Ok(_) => return -EEXIST,
            Err(e) if e == -ENOENT => {}
            Err(e) => return e,
        }
        if let Err(e) = work_check_parent(h, rel) {
            return e;
        }
        return match h.work_mkdir(rel) {
            Ok(()) => 0,
            Err(e) => map_vfs_err(e),
        };
    }
    if !fs::is_mem_path(norm) {
        return if cpio::find_stat(files.bundle, norm).is_some() { -EEXIST } else { -EROFS };
    }
    let (uid, gid, _) = default_ids(files);
    let now = now_sec(h);
    match fs::create(files.arena, norm, true, (mode as u32) & !files.umask, uid, gid, now) {
        Ok(_) => 0,
        Err(e) => e,
    }
}

#[inline(never)]
fn unlinkat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, flags: u64) -> i64 {
    if flags & !AT_REMOVEDIR != 0 {
        return -EINVAL;
    }
    let mut norm_buf = [0u8; 4096];
    let (norm_len, trailing_slash) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        if rel.is_empty() {
            return -EACCES;
        }
        let (is_dir, _) = match work_probe_kind(h, rel) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if flags & AT_REMOVEDIR != 0 {
            if !is_dir {
                return -ENOTDIR;
            }
        } else if is_dir {
            return -EISDIR;
        }
        return match h.work_delete(rel) {
            Ok(()) => 0,
            Err(e) => map_vfs_err(e),
        };
    }
    if trailing_slash && flags & AT_REMOVEDIR == 0 {
        if fs::is_mem_path(norm) {
            let (uid, gid, _) = default_ids(files);
            if let Ok(st) = fs::stat_path(files.arena, norm, uid, gid, now_sec(h)) {
                return if st.is_dir { -EISDIR } else { -ENOTDIR };
            }
        }
    }
    match fs::unlink(files.arena, norm, flags & AT_REMOVEDIR != 0) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

#[inline(never)]
fn renameat2(
    h: &mut dyn Host,
    files: &mut Files,
    old_dirfd: u64,
    old_ptr: u64,
    new_dirfd: u64,
    new_ptr: u64,
    flags: u64,
) -> i64 {
    if flags != 0 {
        return -EINVAL;
    }
    let mut norm_old = [0u8; 4096];
    let (old_len, _) = match resolve_user_path(h, files, old_dirfd, old_ptr, &mut norm_old) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut norm_new = [0u8; 4096];
    let (new_len, _) = match resolve_user_path(h, files, new_dirfd, new_ptr, &mut norm_new) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let old_norm = &norm_old[..old_len];
    let new_norm = &norm_new[..new_len];
    if h.has_app_work() {
        match (work_rel(old_norm), work_rel(new_norm)) {
            (Some(old_rel), Some(new_rel)) => {
                if old_rel.is_empty() || new_rel.is_empty() {
                    return -EACCES;
                }
                if let Err(e) = work_probe_kind(h, old_rel) {
                    return e;
                }
                if old_rel == new_rel {
                    return 0;
                }
                if let Err(e) = work_check_parent(h, new_rel) {
                    return e;
                }
                return match h.work_rename(old_rel, new_rel) {
                    Ok(()) => 0,
                    Err(e) => map_vfs_err(e),
                };
            }
            (Some(_), None) | (None, Some(_)) => return -EXDEV,
            (None, None) => {}
        }
    }
    let now = now_sec(h);
    match fs::rename(files.arena, old_norm, new_norm, now) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

#[inline(never)]
fn fcntl(h: &mut dyn Host, files: &mut Files, fd: u64, cmd: u64, arg: u64) -> i64 {
    let Some(i) = fd_slot(fd) else { return -EBADF };
    let Some(slot) = files.fds[i] else { return -EBADF };
    let Some(f) = files.desc(fd) else { return -EBADF };
    match cmd {
        F_DUPFD => {
            let Ok(min) = usize::try_from(arg) else { return -EINVAL };
            dup_into(files, fd, min, false, false)
        }
        F_DUPFD_CLOEXEC => {
            let Ok(min) = usize::try_from(arg) else { return -EINVAL };
            dup_into(files, fd, min, false, true)
        }
        F_GETFD => if slot.cloexec { FD_CLOEXEC as i64 } else { 0 },
        F_SETFD => {
            if let Some(slot_f) = files.fds[i].as_mut() {
                slot_f.cloexec = arg & FD_CLOEXEC != 0;
            }
            0
        }
        F_GETFL => f.flags as i64,
        F_SETFL => {
            if let Some(d) = files.desc_mut(fd) {
                let keep = d.flags & O_ACCMODE;
                d.flags = keep | (arg & O_APPEND);
            }
            0
        }
        F_GETLK | F_SETLK | F_SETLKW => {
            let Some(target) = lock_target(&f.kind) else { return -EBADF };
            let mut flock = [0u8; 32];
            if h.read_mem(arg, &mut flock).is_err() {
                return -EFAULT;
            }
            let l_type = i16::from_le_bytes([flock[0], flock[1]]);
            let l_whence = i16::from_le_bytes([flock[2], flock[3]]);
            let l_start = i64::from_le_bytes(flock[8..16].try_into().unwrap_or([0; 8]));
            let l_len = i64::from_le_bytes(flock[16..24].try_into().unwrap_or([0; 8]));
            if !matches!(l_type, F_RDLCK | F_WRLCK | F_UNLCK) || !(0..=2).contains(&l_whence) {
                return -EINVAL;
            }
            let end_len = match file_end_len(h, files, &f.kind) {
                Ok(v) => v,
                Err(_) => return -EBADF,
            };
            let base = match l_whence {
                0 => 0i64,
                1 => f.pos as i64,
                _ => end_len,
            };
            let Some(start) = base.checked_add(l_start).filter(|&v| v >= 0) else {
                return -EINVAL;
            };
            let (lo, hi) = if l_len == 0 {
                (start as u64, u64::MAX)
            } else if l_len > 0 {
                let Some(end) = (start as u64).checked_add(l_len as u64) else {
                    return -EINVAL;
                };
                (start as u64, end)
            } else {
                let Some(lo) = start.checked_add(l_len).filter(|&v| v >= 0) else {
                    return -EINVAL;
                };
                (lo as u64, start as u64)
            };
            if cmd == F_GETLK {
                // Single-owner L1.3 scope: a process never conflicts with its own advisory lock.
                flock[0..2].copy_from_slice(&F_UNLCK.to_le_bytes());
                return if h.write_mem(arg, &flock).is_err() { -EFAULT } else { 0 };
            }
            if l_type == F_RDLCK && f.flags & O_ACCMODE == O_WRONLY {
                return -EBADF;
            }
            if l_type == F_WRLCK && f.flags & O_ACCMODE == O_RDONLY {
                return -EBADF;
            }
            match files.apply_lock(target, lo, hi, l_type as u8) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        _ => -EINVAL,
    }
}

#[inline(never)]
fn faccessat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, mode: u64) -> i64 {
    if mode & !7 != 0 {
        return -EINVAL;
    }
    let mut norm_buf = [0u8; 4096];
    let (norm_len, trailing_slash) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    let (uid, gid, _) = default_ids(files);
    if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        let (is_dir, _) = match work_probe_kind(h, rel) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if trailing_slash && !is_dir {
            return -ENOTDIR;
        }
        if mode & 1 != 0 && !is_dir {
            return -EACCES;
        }
        0
    } else if fs::is_mem_path(norm) {
        match fs::stat_path(files.arena, norm, uid, gid, now_sec(h)) {
            Ok(st) => {
                if trailing_slash && !st.is_dir {
                    return -ENOTDIR;
                }
                if mode & 1 != 0 && !st.is_dir && st.mode & 0o111 == 0 {
                    return -EACCES;
                }
                0
            }
            Err(e) => e,
        }
    } else {
        let Some(st) = cpio::find_stat(files.bundle, norm) else {
            return -ENOENT;
        };
        if trailing_slash && !st.is_dir {
            return -ENOTDIR;
        }
        if mode & 2 != 0 {
            return -EROFS;
        }
        if mode & 1 != 0 && !st.is_dir && st.mode & 0o111 == 0 {
            return -EACCES;
        }
        0
    }
}

#[inline(never)]
fn readlinkat(h: &mut dyn Host, files: &mut Files, dirfd: u64, path_ptr: u64, bufsiz: i64) -> i64 {
    if bufsiz <= 0 {
        return -EINVAL;
    }
    let mut norm_buf = [0u8; 4096];
    let (norm_len, _) = match resolve_user_path(h, files, dirfd, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    let (uid, gid, _) = default_ids(files);
    let exists = if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        work_probe_kind(h, rel).is_ok()
    } else if fs::is_mem_path(norm) {
        fs::stat_path(files.arena, norm, uid, gid, now_sec(h)).is_ok()
    } else {
        cpio::find_stat(files.bundle, norm).is_some()
    };
    if exists { -EINVAL } else { -ENOENT }
}

fn getcwd(h: &mut dyn Host, files: &Files, buf: u64, size: u64) -> i64 {
    if size == 0 {
        return -EINVAL;
    }
    let need = if files.cwd_len == 0 { 2 } else { 1 + files.cwd_len + 1 };
    if (size as usize) < need {
        return -ERANGE;
    }
    let mut out = [0u8; 514];
    out[0] = b'/';
    if files.cwd_len > 0 {
        out[1..1 + files.cwd_len].copy_from_slice(&files.cwd[..files.cwd_len]);
        out[1 + files.cwd_len] = 0;
    } else {
        out[1] = 0;
    }
    if h.write_mem(buf, &out[..need]).is_err() { -EFAULT } else { need as i64 }
}

#[inline(never)]
fn chdir(h: &mut dyn Host, files: &mut Files, path_ptr: u64) -> i64 {
    let mut norm_buf = [0u8; 4096];
    let (norm_len, _) = match resolve_user_path(h, files, AT_FDCWD as i64 as u64, path_ptr, &mut norm_buf) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let norm = &norm_buf[..norm_len];
    if norm.len() > files.cwd.len() {
        return -ENAMETOOLONG;
    }
    let (uid, gid, _) = default_ids(files);
    let is_dir = if let Some(rel) = work_rel(norm).filter(|_| h.has_app_work()) {
        match work_probe_kind(h, rel) {
            Ok((d, _)) => d,
            Err(e) => return e,
        }
    } else if fs::is_mem_path(norm) {
        match fs::stat_path(files.arena, norm, uid, gid, now_sec(h)) {
            Ok(st) => st.is_dir,
            Err(e) => return e,
        }
    } else {
        match cpio::find_stat(files.bundle, norm) {
            Some(st) => st.is_dir,
            None => return -ENOENT,
        }
    };
    if !is_dir {
        return -ENOTDIR;
    }
    files.cwd[..norm_len].copy_from_slice(norm);
    files.cwd_len = norm_len;
    0
}

fn fchdir(files: &mut Files, fd: u64) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    match f.kind {
        FdKind::BundleDir { path, len, .. } => {
            if len > files.cwd.len() {
                return -ENAMETOOLONG;
            }
            files.cwd[..len].copy_from_slice(&path[..len]);
            files.cwd_len = len;
            0
        }
        FdKind::MemNode { id, is_dir: true } => {
            let mut tmp = [0u8; 512];
            let Some(len) = fs::path_of(files.arena, id, &mut tmp) else {
                return -ENOENT;
            };
            files.cwd[..len].copy_from_slice(&tmp[..len]);
            files.cwd_len = len;
            0
        }
        FdKind::Work { rel, rel_len, is_dir: true, .. } => {
            let need = match write_work_norm(&rel, rel_len, &mut files.cwd) {
                Ok(n) => n,
                Err(e) => return e,
            };
            files.cwd_len = need;
            0
        }
        _ => -ENOTDIR,
    }
}

fn work_truncate_inner(h: &mut dyn Host, r: &[u8], u_len: usize) -> Result<(), VfsErr> {
    if u_len == 0 {
        return h.work_write_at(r, 0, &[]).map(|_| ());
    }
    let cur_sz = h.work_stat(r)? as usize;
    if u_len == cur_sz {
        return Ok(());
    }
    let mut buf = [0u8; CHUNK];
    if u_len > cur_sz {
        let mut at = cur_sz;
        while at < u_len {
            let k = (u_len - at).min(CHUNK);
            h.work_write_at(r, at as u64, &buf[..k])?;
            at += k;
        }
        return Ok(());
    }
    if u_len > CHUNK {
        return Err(VfsErr::Inval);
    }
    let mut off = 0usize;
    while off < u_len {
        let g = h.work_read(r, off as u64, &mut buf[off..u_len])?;
        if g == 0 {
            break;
        }
        off += g;
    }
    h.work_write_at(r, 0, &[])?;
    h.work_write_at(r, 0, &buf[..off]).map(|_| ())
}

#[inline(never)]
fn ftruncate(h: &mut dyn Host, files: &mut Files, fd: u64, len: i64) -> i64 {
    if len < 0 {
        return -EINVAL;
    }
    let Some(f) = files.desc(fd) else { return -EBADF };
    match f.kind {
        FdKind::MemNode { id, is_dir: false } => {
            if f.flags & O_ACCMODE == O_RDONLY {
                return -EINVAL;
            }
            let Ok(u_len) = usize::try_from(len) else { return -ENOSPC };
            match fs::truncate(files.arena, id, u_len, now_sec(h)) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        FdKind::Work { rel, rel_len, is_dir: false, .. } => {
            if f.flags & O_ACCMODE == O_RDONLY {
                return -EINVAL;
            }
            let Ok(u_len) = usize::try_from(len) else { return -ENOSPC };
            work_truncate_inner(h, &rel[..rel_len as usize], u_len).map(|_| 0).unwrap_or_else(map_vfs_err)
        }
        FdKind::MemNode { is_dir: true, .. } | FdKind::BundleDir { .. } | FdKind::Work { is_dir: true, .. } => -EISDIR,
        FdKind::BundleFile { .. } => -EINVAL,
        FdKind::Stdin { .. } | FdKind::Console(_) => -EINVAL,
    }
}

fn fsync(files: &Files, fd: u64) -> i64 {
    let Some(f) = files.desc(fd) else { return -EBADF };
    match f.kind {
        FdKind::Stdin { .. } | FdKind::Console(_) => -EINVAL,
        _ => 0,
    }
}

fn poll(h: &mut dyn Host, files: &Files, fds_ptr: u64, nfds: u64) -> i64 {
    if nfds > MAX_FDS as u64 {
        return -EINVAL;
    }
    let mut ready_cnt = 0i64;
    for idx in 0..nfds {
        let mut pfd = [0u8; 8];
        if h.read_mem(fds_ptr + idx * 8, &mut pfd).is_err() {
            return -EFAULT;
        }
        let fd = i32::from_le_bytes([pfd[0], pfd[1], pfd[2], pfd[3]]);
        let events = i16::from_le_bytes([pfd[4], pfd[5]]);
        let revents = if fd < 0 {
            0
        } else {
            match files.desc(fd as u64) {
                None => POLLNVAL,
                Some(d) => {
                    let avail = match d.kind {
                        FdKind::Console(_) => POLLOUT,
                        FdKind::Stdin { .. }
                        | FdKind::BundleFile { .. }
                        | FdKind::BundleDir { .. }
                        | FdKind::Work { is_dir: true, .. } => POLLIN,
                        FdKind::MemNode { .. } | FdKind::Work { is_dir: false, .. } => {
                            let acc = d.flags & O_ACCMODE;
                            (if acc != O_WRONLY { POLLIN } else { 0 })
                                | (if acc != O_RDONLY { POLLOUT } else { 0 })
                        }
                    };
                    events & avail
                }
            }
        };
        if h.write_mem(fds_ptr + idx * 8 + 6, &revents.to_le_bytes()).is_err() {
            return -EFAULT;
        }
        if revents != 0 {
            ready_cnt += 1;
        }
    }
    ready_cnt
}

/// Answer one call. `a` holds the six arguments in Linux's order (rdi, rsi, rdx, r10, r8, r9).
pub fn handle(h: &mut dyn Host, files: &mut Files, m: &mut mem::Memory, nr: u64, a: [u64; 6]) -> Action {
    let r = match nr {
        // memory (L1.1 + L1.2 private file mmap)
        9 => {
            let preloaded = if a[3] & mem::MAP_ANONYMOUS == 0 {
                files.preloaded_for_fd(a[4] as i64)
            } else {
                None
            };
            let file_res = if a[3] & mem::MAP_ANONYMOUS != 0 {
                Ok(None)
            } else {
                files.readable_slice(a[4] as i64).map(Some)
            };
            m.mmap_with_preloaded(h, a[0], a[1], a[2], a[3], a[4] as i64, a[5], file_res, preloaded.as_ref())
        }
        10 => {
            let r = m.mprotect(h, a[0], a[1], a[2]);
            if m.back_from_none {
                m.back_from_none = false;
                h.note(b"[daraja] mprotect back from PROT_NONE is not supported: the pages were freed");
            }
            r
        }
        11 => m.munmap(h, a[0], a[1]),
        12 => m.brk(h, a[0]) as i64,
        // signals (L1.1 + L2c): rt_sigprocmask tracks u64 sigmask; signals never delivered
        13 => zero_out(h, a[2], 32),
        14 => rt_sigprocmask(h, files, a[0], a[1], a[2], a[3]),
        131 => {
            let mut ss = [0u8; 24];
            ss[8..12].copy_from_slice(&2u32.to_le_bytes());
            if a[1] != 0 && h.write_mem(a[1], &ss).is_err() { -EFAULT } else { 0 }
        }
        // identity (L1.1): fixed values
        39 | 186 => PID,
        110 => 0,
        102 | 104 | 107 | 108 => UID,
        63 => uname(h, a[0]),
        204 => {
            if a[1] < 8 {
                -EINVAL
            } else {
                let mut mask = [0u8; 8];
                mask[0] = 1;
                if h.write_mem(a[2], &mask).is_err() { -EFAULT } else { 8 }
            }
        }
        302 => prlimit(h, a[1], a[3]),
        24 => 0,
        // time (call 79, CLOCK_PLAN 3)
        228 => match clock_ns(h, a[0]) {
            Some(ns) => if h.write_mem(a[1], &timespec(ns)).is_err() { -EFAULT } else { 0 },
            None => -EINVAL,
        },
        229 => match clock_ns(h, a[0]) {
            Some(_) => if a[1] != 0 && h.write_mem(a[1], &timespec(1_000)).is_err() { -EFAULT } else { 0 },
            None => -EINVAL,
        },
        96 => {
            let ns = h.real_ns();
            let mut tv = [0u8; 16];
            tv[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
            tv[8..16].copy_from_slice(&(ns % 1_000_000_000 / 1_000).to_le_bytes());
            if a[0] != 0 && h.write_mem(a[0], &tv).is_err() {
                -EFAULT
            } else if a[1] != 0 && h.write_mem(a[1], &[0u8; 8]).is_err() {
                -EFAULT
            } else {
                0
            }
        }
        35 => sleep(h, a[0], None),
        230 => match clock_ns(h, a[0]) {
            None => -EINVAL,
            Some(_) => sleep(h, a[2], if a[1] & 1 != 0 { Some(a[0]) } else { None }),
        },
        // files & directories (stage 0 + L1.2)
        0 => read_at_pos(h, files, a[0], a[1], a[2], None),
        1 => write_at_pos(h, files, a[0], a[1], a[2], None),
        2 => openat(h, files, AT_FDCWD as i64 as u64, a[0], a[1], a[2]),
        3 => match fd_slot(a[0]) {
            Some(i) if files.fds[i].is_some() => {
                close_slot(files, i);
                0
            }
            _ => -EBADF,
        },
        4 => newfstatat(h, files, AT_FDCWD as i64 as u64, a[0], a[1], 0),
        5 => fstat(h, files, a[0], a[1]),
        6 => newfstatat(h, files, AT_FDCWD as i64 as u64, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        7 => poll(h, files, a[0], a[1]),
        8 => lseek(h, files, a[0], a[1] as i64, a[2]),
        16 => {
            let _ = TIOCGWINSZ;
            -ENOTTY
        }
        17 => {
            if (a[3] as i64) < 0 { -EINVAL } else { read_at_pos(h, files, a[0], a[1], a[2], Some(a[3] as usize)) }
        }
        18 => {
            if (a[3] as i64) < 0 { -EINVAL } else { write_at_pos(h, files, a[0], a[1], a[2], Some(a[3] as usize)) }
        }
        19 => readv(h, files, a[0], a[1], a[2]),
        20 => writev(h, files, a[0], a[1], a[2]),
        21 => faccessat(h, files, AT_FDCWD as i64 as u64, a[0], a[1]),
        32 => dup_into(files, a[0], 0, false, false),
        33 => dup_into(files, a[0], a[1] as usize, true, false),
        60 | 231 => return Action::Exit(a[0] & 0xFF),
        72 => fcntl(h, files, a[0], a[1], a[2]),
        74 | 75 => fsync(files, a[0]),
        77 => ftruncate(h, files, a[0], a[1] as i64),
        79 => getcwd(h, files, a[0], a[1]),
        80 => chdir(h, files, a[0]),
        81 => fchdir(files, a[0]),
        82 => renameat2(h, files, AT_FDCWD as i64 as u64, a[0], AT_FDCWD as i64 as u64, a[1], 0),
        83 => mkdirat(h, files, AT_FDCWD as i64 as u64, a[0], a[1]),
        84 => unlinkat(h, files, AT_FDCWD as i64 as u64, a[0], AT_REMOVEDIR),
        86 | 88 | 265 | 266 => -EPERM,
        87 => unlinkat(h, files, AT_FDCWD as i64 as u64, a[0], 0),
        89 => readlinkat(h, files, AT_FDCWD as i64 as u64, a[0], a[2] as i64),
        95 => {
            let prev = files.umask;
            files.umask = (a[0] as u32) & 0o777;
            prev as i64
        }
        158 => {
            if a[0] == ARCH_SET_FS {
                if h.set_fs(a[1]).is_ok() { 0 } else { -EINVAL }
            } else {
                -EINVAL
            }
        }
        202 => futex(h, a[0], a[1], a[2], a[3]),
        217 => getdents64(h, files, a[0], a[1], a[2]),
        218 => {
            files.tid_ptr = a[0];
            PID
        }
        257 => openat(h, files, a[0], a[1], a[2], a[3]),
        258 => mkdirat(h, files, a[0], a[1], a[2]),
        262 => newfstatat(h, files, a[0], a[1], a[2], a[3]),
        263 => unlinkat(h, files, a[0], a[1], a[2]),
        267 => readlinkat(h, files, a[0], a[1], a[3] as i64),
        269 => faccessat(h, files, a[0], a[1], a[2]),
        292 => {
            if a[0] == a[1] || (a[2] & !O_CLOEXEC != 0) {
                -EINVAL
            } else {
                dup_into(files, a[0], a[1] as usize, true, a[2] & O_CLOEXEC != 0)
            }
        }
        316 => renameat2(h, files, a[0], a[1], a[2], a[3], a[4]),
        318 => getrandom(h, a[0], a[1], a[2]),
        _ => -ENOSYS,
    };
    Action::Ret(r)
}

fn getrandom(h: &mut dyn Host, buf: u64, buflen: u64, flags: u64) -> i64 {
    // Check flags before buflen == 0 per Linux getrandom(2) and L1.3 Condition 1.1.
    if flags & !GRND_VALID != 0 {
        return -EINVAL;
    }
    if buflen == 0 {
        return 0;
    }
    let mut chunk = [0u8; 256];
    let mut done = 0u64;
    while done < buflen {
        let k = (buflen - done).min(256) as usize;
        let Some(dst) = buf.checked_add(done) else {
            h.wipe_secret(&mut chunk);
            return if done == 0 { -EFAULT } else { done as i64 };
        };
        if let Err(e) = h.random_fill(&mut chunk[..k]) {
            h.wipe_secret(&mut chunk);
            return if done == 0 {
                match e {
                    RandomErr::NoSource => if flags & GRND_NONBLOCK != 0 { -EAGAIN } else { -EIO },
                    RandomErr::Fault => -EIO,
                }
            } else {
                done as i64
            };
        }
        let ok = h.write_mem(dst, &chunk[..k]).is_ok();
        h.wipe_secret(&mut chunk);
        if !ok {
            return if done == 0 { -EFAULT } else { done as i64 };
        }
        done += k as u64;
    }
    done as i64
}

/// Write `len` zero bytes at `addr` if `addr` is not 0: 0, or -EFAULT.
fn zero_out(h: &mut dyn Host, addr: u64, len: usize) -> i64 {
    let z = [0u8; 32];
    if addr != 0 && h.write_mem(addr, &z[..len.min(32)]).is_err() { -EFAULT } else { 0 }
}

#[inline(never)]
fn rt_sigprocmask(h: &mut dyn Host, files: &mut Files, how: u64, set: u64, oldset: u64, sigsetsize: u64) -> i64 {
    if sigsetsize != 8 {
        return -EINVAL;
    }
    let old = files.sigmask;
    let mut next = old;
    if set != 0 {
        let mut b = [0u8; 8];
        if h.read_mem(set, &mut b).is_err() {
            return -EFAULT;
        }
        let mask = u64::from_le_bytes(b);
        match how {
            0 => next |= mask,
            1 => next &= !mask,
            2 => next = mask,
            _ => return -EINVAL,
        }
        next &= !((1u64 << 8) | (1u64 << 18));
    }
    if oldset != 0 && h.write_mem(oldset, &old.to_le_bytes()).is_err() {
        return -EFAULT;
    }
    files.sigmask = next;
    0
}

#[inline(never)]
fn futex(h: &mut dyn Host, uaddr: u64, op: u64, val: u64, timeout: u64) -> i64 {
    const FUTEX_WAIT: u64 = 0;
    const FUTEX_WAKE: u64 = 1;
    const FUTEX_PRIVATE_FLAG: u64 = 128;
    const FUTEX_CLOCK_REALTIME: u64 = 256;
    if uaddr == 0 || uaddr & 3 != 0 {
        return -EINVAL;
    }
    let cmd = (op as u32 as u64) & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
    match cmd {
        FUTEX_WAIT => {
            let mut has_timeout = false;
            if timeout != 0 {
                let mut ts = [0u8; 16];
                if h.read_mem(timeout, &mut ts).is_err() {
                    return -EFAULT;
                }
                let sec = i64::from_le_bytes(ts[0..8].try_into().unwrap_or([0; 8]));
                let nsec = i64::from_le_bytes(ts[8..16].try_into().unwrap_or([0; 8]));
                if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
                    return -EINVAL;
                }
                has_timeout = true;
            }
            let mut cur = [0u8; 4];
            if h.read_mem(uaddr, &mut cur).is_err() {
                return -EFAULT;
            }
            if u32::from_le_bytes(cur) != val as u32 {
                return -EAGAIN;
            }
            if has_timeout { -ETIMEDOUT } else { -EDEADLK }
        }
        FUTEX_WAKE => {
            let mut cur = [0u8; 4];
            if h.read_mem(uaddr, &mut cur).is_err() {
                return -EFAULT;
            }
            0
        }
        _ => -ENOSYS,
    }
}

/// uname(2): six NUL-padded fields of 65 bytes.
fn uname(h: &mut dyn Host, out: u64) -> i64 {
    let mut u = [0u8; 390];
    for (i, f) in UNAME.iter().enumerate() {
        u[i * 65..i * 65 + f.len()].copy_from_slice(f);
    }
    if h.write_mem(out, &u).is_err() { -EFAULT } else { 0 }
}

/// prlimit64(pid, resource, new, old): fixed limits.
fn prlimit(h: &mut dyn Host, res: u64, old: u64) -> i64 {
    const INF: u64 = u64::MAX;
    let (cur, max) = match res {
        3 => (8 << 20, INF),
        7 => (MAX_FDS as u64, MAX_FDS as u64),
        _ if res < 16 => (INF, INF),
        _ => return -EINVAL,
    };
    let mut l = [0u8; 16];
    l[0..8].copy_from_slice(&cur.to_le_bytes());
    l[8..16].copy_from_slice(&max.to_le_bytes());
    if old != 0 && h.write_mem(old, &l).is_err() { -EFAULT } else { 0 }
}

fn clock_ns(h: &mut dyn Host, clk: u64) -> Option<u64> {
    match clk as u32 as i32 {
        0 | 5 | 8 | 11 => Some(h.real_ns()),
        1 | 2 | 3 | 4 | 6 | 7 | 9 => Some(h.mono_ns()),
        _ => None,
    }
}

fn timespec(ns: u64) -> [u8; 16] {
    let mut ts = [0u8; 16];
    ts[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    ts[8..16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    ts
}

fn sleep(h: &mut dyn Host, req: u64, absolute: Option<u64>) -> i64 {
    let mut ts = [0u8; 16];
    if h.read_mem(req, &mut ts).is_err() {
        return -EFAULT;
    }
    let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap_or([0; 8]));
    let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap_or([0; 8]));
    if nsec >= 1_000_000_000 || sec > i64::MAX as u64 {
        return -EINVAL;
    }
    let want = sec.saturating_mul(1_000_000_000).saturating_add(nsec);
    let ns = match absolute {
        Some(clk) => want.saturating_sub(clock_ns(h, clk).unwrap_or(want)),
        None => want,
    };
    let ms = ns.div_ceil(1_000_000);
    if ms > 0 {
        h.sleep_ms(ms);
    }
    0
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    struct VecArena(Option<Vec<u8>>);
    impl VecArena {
        fn new() -> Self {
            VecArena(None)
        }
    }
    impl fs::Arena for VecArena {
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

    struct Fake {
        base: u64,
        mem: Vec<u8>,
        out1: Vec<u8>,
        out2: Vec<u8>,
        fs: u64,
        slept: u64,
        now: u64,
        notes: Vec<Vec<u8>>,
        pages: std::collections::BTreeMap<u64, u64>,
        page_bytes: std::collections::BTreeMap<u64, Vec<u8>>,
        random_fail: Option<RandomErr>,
        random_seq: u8,
        wipes: usize,
        last_wipe_nonzero: bool,
    }
    impl Host for Fake {
        fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
            let i = addr.checked_sub(self.base).ok_or(())? as usize;
            let s = self.mem.get(i..i + buf.len()).ok_or(())?;
            buf.copy_from_slice(s);
            Ok(())
        }
        fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
            let i = addr.checked_sub(self.base).ok_or(())? as usize;
            let s = self.mem.get_mut(i..i + buf.len()).ok_or(())?;
            s.copy_from_slice(buf);
            Ok(())
        }
        fn out(&mut self, fd: u8, bytes: &[u8]) {
            if fd == 1 { self.out1.extend_from_slice(bytes) } else { self.out2.extend_from_slice(bytes) }
        }
        fn set_fs(&mut self, value: u64) -> Result<(), ()> {
            self.fs = value;
            Ok(())
        }
        fn mono_ns(&mut self) -> u64 {
            self.now += 1_000;
            self.now
        }
        fn real_ns(&mut self) -> u64 {
            1_700_000_000_000_000_000 + self.mono_ns()
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.slept += ms;
            self.now += ms * 1_000_000;
        }
        fn note(&mut self, line: &[u8]) {
            self.notes.push(line.to_vec());
        }
        fn random_fill(&mut self, buf: &mut [u8]) -> Result<(), RandomErr> {
            if let Some(e) = self.random_fail {
                return Err(e);
            }
            for b in buf.iter_mut() {
                self.random_seq = self.random_seq.wrapping_add(1);
                *b = self.random_seq.max(1);
            }
            Ok(())
        }
        fn wipe_secret(&mut self, buf: &mut [u8]) {
            self.wipes += 1;
            buf.fill(0);
            self.last_wipe_nonzero = buf.iter().any(|&b| b != 0);
        }
    }
    impl mem::Mapper for Fake {
        fn map(&mut self, a: u64, len: u64) -> Result<(), ()> {
            for p in (a..a + len).step_by(4096) {
                self.pages.insert(p, mem::PROT_READ | mem::PROT_WRITE);
                self.page_bytes.insert(p, std::vec![0u8; 4096]);
            }
            Ok(())
        }
        fn unmap(&mut self, a: u64, len: u64) -> Result<(), ()> {
            for p in (a..a + len).step_by(4096) {
                self.pages.remove(&p);
                self.page_bytes.remove(&p);
            }
            Ok(())
        }
        fn protect(&mut self, a: u64, len: u64, prot: u64) -> Result<(), ()> {
            for p in (a..a + len).step_by(4096) {
                self.pages.insert(p, prot);
            }
            Ok(())
        }
        fn write(&mut self, a: u64, data: &[u8]) -> Result<(), ()> {
            for (i, &b) in data.iter().enumerate() {
                let va = a + i as u64;
                let pg = va & !4095;
                let off = (va & 4095) as usize;
                self.page_bytes.get_mut(&pg).ok_or(())?[off] = b;
            }
            Ok(())
        }
    }
    fn memory() -> mem::Memory {
        mem::Memory::new(0x100_0000_0000, 0x100_0040_5000, 0x100_3FE0_0000)
    }
    const B: u64 = 0x100_0050_0000;
    fn fake() -> Fake {
        Fake {
            base: B,
            mem: std::vec![0; 16384],
            out1: Vec::new(),
            out2: Vec::new(),
            fs: 0,
            slept: 0,
            now: 5_000_000_000,
            notes: Vec::new(),
            pages: Default::default(),
            page_bytes: Default::default(),
            random_fail: None,
            random_seq: 0,
            wipes: 0,
            last_wipe_nonzero: false,
        }
    }
    fn put(f: &mut Fake, at: u64, s: &[u8]) {
        f.write_mem(B + at, s).unwrap();
    }

    fn bundle() -> Vec<u8> {
        let mut a = Vec::new();
        let mut entry = |name: &str, mode: u32, data: &[u8]| {
            let h = std::format!(
                "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
                1, mode, 0, 0, 1, 1768478400u32, data.len(), 0, 0, 0, 0, name.len() + 1, 0
            );
            a.extend_from_slice(h.as_bytes());
            a.extend_from_slice(name.as_bytes());
            a.push(0);
            while a.len() % 4 != 0 { a.push(0); }
            a.extend_from_slice(data);
            while a.len() % 4 != 0 { a.push(0); }
        };
        entry("data", 0o040755, b"");
        entry("data/greeting.txt", 0o100644, b"Habari\n");
        entry("TRAILER!!!", 0, b"");
        a
    }

    #[test]
    fn write_and_writev_reach_the_console() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();
        put(&mut h, 0, b"hi\n");
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [1, B, 3, 0, 0, 0]), Action::Ret(3));
        put(&mut h, 100, b"ab");
        put(&mut h, 200, b"cd");
        let mut iov = Vec::new();
        for (base, len) in [(B + 100, 2u64), (B + 200, 2u64)] {
            iov.extend_from_slice(&base.to_le_bytes());
            iov.extend_from_slice(&len.to_le_bytes());
        }
        put(&mut h, 64, &iov);
        assert_eq!(handle(&mut h, &mut files, &mut m, 20, [2, B + 64, 2, 0, 0, 0]), Action::Ret(4));
        assert_eq!((h.out1.as_slice(), h.out2.as_slice()), (&b"hi\n"[..], &b"abcd"[..]));
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [5, B, 3, 0, 0, 0]), Action::Ret(-EBADF));
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [1, 0x10, 3, 0, 0, 0]), Action::Ret(-EFAULT));
    }

    #[test]
    fn open_read_lseek_close_from_the_bundle() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();
        put(&mut h, 0, b"/data/../data/greeting.txt\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B, 0, 0, 0, 0, 0]), Action::Ret(-ENOENT));
        put(&mut h, 0, b"data/greeting.txt\0");
        let fd = match handle(&mut h, &mut files, &mut m, 257, [(-100i64) as u64, B, 0, 0, 0, 0]) {
            Action::Ret(fd) => fd,
            other => panic!("{:?}", other),
        };
        assert_eq!(fd, 3);
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [3, B + 1000, 100, 0, 0, 0]), Action::Ret(7));
        assert_eq!(&h.mem[1000..1007], b"Habari\n");
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [3, B + 1000, 100, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [3, 2, 0, 0, 0, 0]), Action::Ret(2));
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [3, B + 1000, 3, 0, 0, 0]), Action::Ret(3));
        assert_eq!(&h.mem[1000..1003], b"bar");
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [3, 0, 0, 0, 0, 0]), Action::Ret(0));
        put(&mut h, 3000, &(B + 1100).to_le_bytes());
        put(&mut h, 3008, &3u64.to_le_bytes());
        put(&mut h, 3016, &(B + 1200).to_le_bytes());
        put(&mut h, 3024, &100u64.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 19, [3, B + 3000, 2, 0, 0, 0]), Action::Ret(7));
        assert_eq!((&h.mem[1100..1103], &h.mem[1200..1204]), (&b"Hab"[..], &b"ari\n"[..]));
        assert_eq!(handle(&mut h, &mut files, &mut m, 19, [3, B + 3000, 2000, 0, 0, 0]), Action::Ret(-EINVAL));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [1, 0, 0, 0, 0, 0]), Action::Ret(-ESPIPE));
        assert_eq!(handle(&mut h, &mut files, &mut m, 3, [3, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [3, B + 1000, 3, 0, 0, 0]), Action::Ret(-EBADF));
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B, 1, 0, 0, 0, 0]), Action::Ret(-EROFS));
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B, 0o100, 0, 0, 0, 0]), Action::Ret(-EROFS));
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [0, B, 10, 0, 0, 0]), Action::Ret(0));
    }

    #[test]
    fn the_table_fills_and_fstat_reports() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();
        put(&mut h, 0, b"data/greeting.txt\0");
        for _ in 3..MAX_FDS {
            assert!(matches!(handle(&mut h, &mut files, &mut m, 2, [B, 0, 0, 0, 0, 0]), Action::Ret(fd) if fd >= 3));
        }
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B, 0, 0, 0, 0, 0]), Action::Ret(-EMFILE));
        assert_eq!(handle(&mut h, &mut files, &mut m, 5, [3, B + 2000, 0, 0, 0, 0]), Action::Ret(0));
        let size = u64::from_le_bytes(h.mem[2048..2056].try_into().unwrap());
        let mode = u32::from_le_bytes(h.mem[2024..2028].try_into().unwrap());
        assert_eq!((size, mode & 0o170000), (7, 0o100000));
    }

    #[test]
    fn the_rest_of_the_table() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();
        assert_eq!(handle(&mut h, &mut files, &mut m, 16, [1, 0x5413, B, 0, 0, 0]), Action::Ret(-ENOTTY));
        assert_eq!(handle(&mut h, &mut files, &mut m, 158, [0x1002, B + 64, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(h.fs, B + 64);
        assert_eq!(handle(&mut h, &mut files, &mut m, 158, [0x1003, 0, 0, 0, 0, 0]), Action::Ret(-EINVAL));
        assert_eq!(handle(&mut h, &mut files, &mut m, 218, [B, 0, 0, 0, 0, 0]), Action::Ret(1));
        assert_eq!(handle(&mut h, &mut files, &mut m, 231, [0x107, 0, 0, 0, 0, 0]), Action::Exit(7));
        assert_eq!(handle(&mut h, &mut files, &mut m, 60, [3, 0, 0, 0, 0, 0]), Action::Exit(3));
        assert_eq!(handle(&mut h, &mut files, &mut m, 999, [0; 6]), Action::Ret(-ENOSYS));
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [5, B, 0, 0, 0, 0]), Action::Ret(-EBADF));
    }

    fn call(h: &mut Fake, m: &mut mem::Memory, nr: u64, a: [u64; 6]) -> i64 {
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        match handle(h, &mut files, m, nr, a) {
            Action::Ret(v) => v,
            Action::Exit(c) => panic!("exit {}", c),
        }
    }

    #[test]
    fn l11_memory_calls_reach_the_pages() {
        let (mut h, mut m) = (fake(), memory());
        let b0 = call(&mut h, &mut m, 12, [0; 6]) as u64;
        assert_eq!(b0, 0x100_0040_5000);
        assert_eq!(call(&mut h, &mut m, 12, [b0 + 10_000, 0, 0, 0, 0, 0]) as u64, b0 + 10_000);
        assert_eq!(h.pages.len(), 3);
        let a = call(&mut h, &mut m, 9, [0, 8192, 3, 0x22, u64::MAX, 0]);
        assert!(a > 0, "mmap {}", a);
        assert_eq!(call(&mut h, &mut m, 10, [a as u64, 4096, 1, 0, 0, 0]), 0);
        assert_eq!(h.pages[&(a as u64)], 1);
        assert_eq!(call(&mut h, &mut m, 10, [a as u64, 4096, 3, 0, 0, 0]), -13);
        assert_eq!(call(&mut h, &mut m, 10, [a as u64 + 4096, 4096, 7, 0, 0, 0]), -13);
        assert_eq!(call(&mut h, &mut m, 10, [a as u64 + 4096, 4096, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut h, &mut m, 10, [a as u64 + 4096, 4096, 1, 0, 0, 0]), -12);
        assert_eq!(h.notes.len(), 1);
        assert!(h.notes[0].ends_with(b"the pages were freed"));
        assert_eq!(call(&mut h, &mut m, 11, [a as u64, 8192, 0, 0, 0, 0]), 0);
        assert_eq!(h.pages.len(), 3);
        assert_eq!(call(&mut h, &mut m, 9, [0, 4096, 5, 0x22, u64::MAX, 0]), -13);
    }

    #[test]
    fn l11_identity_time_and_signals() {
        let (mut h, mut m) = (fake(), memory());
        assert_eq!(call(&mut h, &mut m, 39, [0; 6]), 1);
        assert_eq!(call(&mut h, &mut m, 186, [0; 6]), 1);
        assert_eq!(call(&mut h, &mut m, 110, [0; 6]), 0);
        for nr in [102, 104, 107, 108] {
            assert_eq!(call(&mut h, &mut m, nr, [0; 6]), 1000);
        }
        assert_eq!(call(&mut h, &mut m, 63, [B, 0, 0, 0, 0, 0]), 0);
        assert_eq!(&h.mem[0..6], b"Linux\0");
        assert_eq!(&h.mem[65 * 4..65 * 4 + 7], b"x86_64\0");
        assert_eq!(call(&mut h, &mut m, 63, [0x10, 0, 0, 0, 0, 0]), -EFAULT);
        let ts = |h: &Fake, at: usize| {
            let s = u64::from_le_bytes(h.mem[at..at + 8].try_into().unwrap());
            let n = u64::from_le_bytes(h.mem[at + 8..at + 16].try_into().unwrap());
            s * 1_000_000_000 + n
        };
        assert_eq!(call(&mut h, &mut m, 228, [0, B + 512, 0, 0, 0, 0]), 0);
        assert_eq!(u64::from_le_bytes(h.mem[512..520].try_into().unwrap()), 1_700_000_005);
        assert_eq!(u64::from_le_bytes(h.mem[520..528].try_into().unwrap()), 1_000);
        assert_eq!(call(&mut h, &mut m, 228, [1, B + 512, 0, 0, 0, 0]), 0);
        let m1 = ts(&h, 512);
        assert_eq!(m1, 5_000_002_000);
        for clk in [2u64, 3, 4, 6, 7, 9] {
            assert_eq!(call(&mut h, &mut m, 228, [clk, B + 512, 0, 0, 0, 0]), 0);
            assert!(ts(&h, 512) > m1);
        }
        for clk in [5u64, 8, 11] {
            assert_eq!(call(&mut h, &mut m, 228, [clk, B + 512, 0, 0, 0, 0]), 0);
            assert!(ts(&h, 512) > 1_700_000_000_000_000_000);
        }
        h.mem[512..528].copy_from_slice(&[0xAA; 16]);
        for clk in [10u64, 12, 0xFFFF_FFFE] {
            assert_eq!(call(&mut h, &mut m, 228, [clk, B + 512, 0, 0, 0, 0]), -EINVAL);
        }
        assert_eq!(&h.mem[512..528], &[0xAA; 16]);
        assert_eq!(call(&mut h, &mut m, 228, [1, 0x10, 0, 0, 0, 0]), -EFAULT);
        assert_eq!(call(&mut h, &mut m, 228, [0xDEAD_0000_0000_0001, B + 512, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut h, &mut m, 229, [1, B + 512, 0, 0, 0, 0]), 0);
        assert_eq!(ts(&h, 512), 1_000);
        assert_eq!(call(&mut h, &mut m, 229, [0, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut h, &mut m, 229, [10, B + 512, 0, 0, 0, 0]), -EINVAL);
        assert_eq!(call(&mut h, &mut m, 96, [B + 600, 0, 0, 0, 0, 0]), 0);
        assert_eq!(u64::from_le_bytes(h.mem[600..608].try_into().unwrap()), 1_700_000_005);
        assert_eq!(call(&mut h, &mut m, 35, [B + 700, 0, 0, 0, 0, 0]), 0);
        h.mem[708..716].copy_from_slice(&500_000_000u64.to_le_bytes());
        assert_eq!(call(&mut h, &mut m, 35, [B + 700, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut h, &mut m, 302, [0, 3, 0, B + 1200, 0, 0]), 0);
        assert_eq!(call(&mut h, &mut m, 302, [0, 99, 0, B + 1200, 0, 0]), -EINVAL);
        for nr in [57, 59, 293, 41] {
            assert_eq!(call(&mut h, &mut m, nr, [0; 6]), -ENOSYS);
        }
    }

    #[test]
    fn l12_getdents64_alignment_and_root_dirs() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();
        put(&mut h, 0, b"/\0");
        let Action::Ret(dirfd) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY | O_DIRECTORY, 0, 0, 0]) else { panic!() };
        assert!(dirfd >= 3);
        let Action::Ret(n) = handle(&mut h, &mut files, &mut m, 217, [dirfd as u64, B + 512, 4096, 0, 0, 0]) else { panic!() };
        assert!(n > 0);
        let mut names = Vec::new();
        let mut off = 512usize;
        let end = 512 + n as usize;
        while off < end {
            assert_eq!(off % 8, 0, "record unaligned at {}", off);
            let reclen = u16::from_le_bytes([h.mem[off + 16], h.mem[off + 17]]) as usize;
            assert_eq!(reclen % 8, 0);
            let s = &h.mem[off + 19..off + reclen];
            let nul = s.iter().position(|&c| c == 0).unwrap();
            names.push((std::string::String::from_utf8(s[..nul].to_vec()).unwrap(), h.mem[off + 18]));
            off += reclen;
        }
        assert_eq!(names, std::vec![
            (".".into(), DT_DIR),
            ("..".into(), DT_DIR),
            ("tmp".into(), DT_DIR),
            ("work".into(), DT_DIR),
            ("data".into(), DT_DIR),
        ]);
        // EOF on second getdents64, then lseek(0) rewinds.
        assert_eq!(handle(&mut h, &mut files, &mut m, 217, [dirfd as u64, B + 512, 4096, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [dirfd as u64, 0, 0, 0, 0, 0]), Action::Ret(0));
        // Buffer too small for first record -> -EINVAL.
        assert_eq!(handle(&mut h, &mut files, &mut m, 217, [dirfd as u64, B + 512, 8, 0, 0, 0]), Action::Ret(-EINVAL));
    }

    #[test]
    fn l12_openat_dup_fcntl_pread_pwrite_cwd_and_file_mmap() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        // mkdirat + chdir + getcwd + umask
        put(&mut h, 0, b"/tmp/sub\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 258, [AT_FDCWD as i64 as u64, B, 0o755, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 80, [B, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 79, [B + 100, 64, 0, 0, 0, 0]), Action::Ret(9));
        assert_eq!(&h.mem[100..109], b"/tmp/sub\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 95, [0o027, 0, 0, 0, 0, 0]), Action::Ret(0o022));

        // openat O_CREAT|O_EXCL, then second O_EXCL fails -EEXIST
        put(&mut h, 0, b"log.txt\0");
        let Action::Ret(fd) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0o666, 0, 0]) else { panic!() };
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT | O_EXCL, 0o666, 0, 0]), Action::Ret(-EEXIST));

        // fcntl F_GETFD / F_SETFD / F_GETFL / F_SETFL / F_GETLK / F_SETLK
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd as u64, F_GETFD, 0, 0, 0, 0]), Action::Ret(1));
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd as u64, F_SETFD, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd as u64, F_GETFD, 0, 0, 0, 0]), Action::Ret(0));
        put(&mut h, 200, &F_WRLCK.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd as u64, F_GETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        assert_eq!(i16::from_le_bytes([h.mem[200], h.mem[201]]), F_UNLCK);

        // pwrite64 & pread64 do not disturb pos
        put(&mut h, 300, b"ABCDEF");
        assert_eq!(handle(&mut h, &mut files, &mut m, 18, [fd as u64, B + 300, 6, 4, 0, 0]), Action::Ret(6));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 0, 1, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 17, [fd as u64, B + 400, 10, 0, 0, 0]), Action::Ret(10));
        assert_eq!(&h.mem[400..410], b"\0\0\0\0ABCDEF");
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 0, 1, 0, 0, 0]), Action::Ret(0));

        // dup2 / dup3 + shared offset + poll
        let Action::Ret(d2) = handle(&mut h, &mut files, &mut m, 33, [fd as u64, 15, 0, 0, 0, 0]) else { panic!() };
        assert_eq!(d2, 15);
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 3, 0, 0, 0, 0]), Action::Ret(3));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [15, 0, 1, 0, 0, 0]), Action::Ret(3));
        assert_eq!(handle(&mut h, &mut files, &mut m, 292, [fd as u64, fd as u64, O_CLOEXEC, 0, 0, 0]), Action::Ret(-EINVAL));
        h.mem[700..704].copy_from_slice(&15i32.to_le_bytes());
        h.mem[704..706].copy_from_slice(&POLLIN.to_le_bytes());
        h.mem[706..708].copy_from_slice(&0i16.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 7, [B + 700, 1, 0, 0, 0, 0]), Action::Ret(1));
        assert_eq!(i16::from_le_bytes([h.mem[706], h.mem[707]]), POLLIN);

        // file-backed MAP_PRIVATE mmap via syscall 9
        let Action::Ret(addr) = handle(&mut h, &mut files, &mut m, 9, [0, 4096, mem::PROT_READ as u64, mem::MAP_PRIVATE, fd as u64, 0]) else { panic!() };
        assert!(addr > 0);
        assert_eq!(&h.page_bytes[&(addr as u64)][..10], b"\0\0\0\0ABCDEF");
        assert_eq!(&h.page_bytes[&(addr as u64)][10..20], &[0u8; 10]);

        // readlinkat -> EINVAL on existing file, faccessat W_OK -> -EROFS on bundle
        assert_eq!(handle(&mut h, &mut files, &mut m, 267, [AT_FDCWD as i64 as u64, B, B + 500, 64, 0, 0]), Action::Ret(-EINVAL));
        put(&mut h, 600, b"/data/greeting.txt\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 269, [AT_FDCWD as i64 as u64, B + 600, 2, 0, 0, 0]), Action::Ret(-EROFS));
        assert_eq!(handle(&mut h, &mut files, &mut m, 269, [AT_FDCWD as i64 as u64, B + 600, 4, 0, 0, 0]), Action::Ret(0));
    }

    #[test]
    fn l13_getrandom_flags_chunks_wipe_and_fail_closed() {
        let (mut h, mut m) = (fake(), memory());
        // Unknown flags checked BEFORE buflen == 0.
        assert_eq!(call(&mut h, &mut m, 318, [B, 0, 0x8, 0, 0, 0]), -EINVAL);
        assert_eq!(call(&mut h, &mut m, 318, [B, 0, 0, 0, 0, 0]), 0);
        assert_eq!(h.wipes, 0);

        // Multi-chunk (> 256 B) fills and wipes each 256-byte chunk.
        assert_eq!(call(&mut h, &mut m, 318, [B + 128, 300, 0x7, 0, 0, 0]), 300);
        assert_eq!(h.wipes, 2);
        assert!(!h.last_wipe_nonzero);
        assert!(h.mem[128..428].iter().any(|&b| b != 0));

        // Fail closed on E_NOSOURCE: -EIO without GRND_NONBLOCK, -EAGAIN with GRND_NONBLOCK.
        h.mem[500..532].copy_from_slice(&[0xAA; 32]);
        h.random_fail = Some(RandomErr::NoSource);
        assert_eq!(call(&mut h, &mut m, 318, [B + 500, 32, 0, 0, 0, 0]), -EIO);
        assert_eq!(call(&mut h, &mut m, 318, [B + 500, 32, GRND_NONBLOCK, 0, 0, 0]), -EAGAIN);
        assert_eq!(&h.mem[500..532], &[0xAA; 32]);

        // Unmapped user buffer / pointer overflow -> -EFAULT and wipe still runs.
        h.random_fail = None;
        assert_eq!(call(&mut h, &mut m, 318, [0x10, 16, 0, 0, 0, 0]), -EFAULT);
        assert_eq!(call(&mut h, &mut m, 318, [u64::MAX - 4, 16, 0, 0, 0, 0]), -EFAULT);
    }

    #[test]
    fn l13_fcntl_byte_range_locks_bundle_and_close_clears() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        let pack_flock = |h: &mut Fake, at: u64, ty: i16, whence: i16, start: i64, len: i64| {
            let mut fl = [0u8; 32];
            fl[0..2].copy_from_slice(&ty.to_le_bytes());
            fl[2..4].copy_from_slice(&whence.to_le_bytes());
            fl[8..16].copy_from_slice(&start.to_le_bytes());
            fl[16..24].copy_from_slice(&len.to_le_bytes());
            put(h, at, &fl);
        };

        // 1. MemNode byte-range locks (SQLite PENDING/RESERVED/SHARED + split/coalesce + close_slot clear).
        put(&mut h, 0, b"/tmp/db.sqlite\0");
        let Action::Ret(fd1) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT, 0o644, 0, 0]) else { panic!() };
        let Action::Ret(fd2) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR, 0, 0, 0]) else { panic!() };

        pack_flock(&mut h, 200, F_WRLCK, 0, 0x4000_0000, 1);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        pack_flock(&mut h, 200, F_RDLCK, 0, 0x4000_0002, 510);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLKW, B + 200, 0, 0, 0]), Action::Ret(0));
        // Unlock middle of SHARED range -> splits into two ranges; re-locking coalesces back to one.
        pack_flock(&mut h, 200, F_UNLCK, 0, 0x4000_0010, 10);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        assert_eq!(files.locks.iter().flatten().filter(|l| l.target == LockTarget::Mem(2)).count(), 3);
        pack_flock(&mut h, 200, F_RDLCK, 0, 0x4000_0010, 10);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        assert_eq!(files.locks.iter().flatten().filter(|l| l.target == LockTarget::Mem(2)).count(), 2);

        // Closing separate fd2 clears ALL locks on that file even while fd1 stays open!
        assert_eq!(handle(&mut h, &mut files, &mut m, 3, [fd2 as u64, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(files.locks.iter().flatten().filter(|l| l.target == LockTarget::Mem(2)).count(), 0);

        // dup2 overwriting a slot holding locks clears all locks for that slot's file before d.refs == 0.
        pack_flock(&mut h, 200, F_WRLCK, 0, 0, 100);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        let Action::Ret(dup_fd) = handle(&mut h, &mut files, &mut m, 32, [fd1 as u64, 0, 0, 0, 0, 0]) else { panic!() };
        assert_eq!(files.locks.iter().flatten().filter(|l| l.target == LockTarget::Mem(2)).count(), 1);
        put(&mut h, 0, b"data/greeting.txt\0");
        let Action::Ret(ro_fd) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY, 0, 0, 0]) else { panic!() };
        assert_eq!(handle(&mut h, &mut files, &mut m, 33, [ro_fd as u64, dup_fd as u64, 0, 0, 0, 0]), Action::Ret(dup_fd));
        assert_eq!(files.locks.iter().flatten().filter(|l| l.target == LockTarget::Mem(2)).count(), 0);

        // 2. BundleFile locking (F_RDLCK allowed, F_WRLCK -> -EBADF, dup3 close clears bundle locks).
        pack_flock(&mut h, 200, F_WRLCK, 0, 0, 4);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [ro_fd as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(-EBADF));
        pack_flock(&mut h, 200, F_RDLCK, 0, 0, 4);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [ro_fd as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        assert_eq!(files.locks.iter().flatten().filter(|l| matches!(l.target, LockTarget::Bundle(_))).count(), 1);
        assert_eq!(handle(&mut h, &mut files, &mut m, 292, [fd1 as u64, ro_fd as u64, O_CLOEXEC, 0, 0, 0]), Action::Ret(ro_fd));
        assert_eq!(files.locks.iter().flatten().filter(|l| matches!(l.target, LockTarget::Bundle(_))).count(), 0);

        // 3. Negative range -> -EINVAL, 65th lock range -> -ENOLCK atomically.
        pack_flock(&mut h, 200, F_WRLCK, 0, -5, 4);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(-EINVAL));
        for k in 0..MAX_LOCKS {
            pack_flock(&mut h, 200, F_WRLCK, 0, (k as i64) * 4, 2);
            assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(0));
        }
        pack_flock(&mut h, 200, F_WRLCK, 0, (MAX_LOCKS as i64) * 4, 2);
        assert_eq!(handle(&mut h, &mut files, &mut m, 72, [fd1 as u64, F_SETLK, B + 200, 0, 0, 0]), Action::Ret(-ENOLCK));
        assert_eq!(files.locks.iter().flatten().count(), MAX_LOCKS);
    }

    #[test]
    fn l13_unlinked_fstat_nlink_zero_and_multichunk_cursor() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        put(&mut h, 0, b"/tmp/journal\0");
        let Action::Ret(fd) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT, 0o644, 0, 0]) else { panic!() };
        assert_eq!(handle(&mut h, &mut files, &mut m, 5, [fd as u64, B + 2000, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(u64::from_le_bytes(h.mem[2016..2024].try_into().unwrap()), 1);

        // Unlink while open -> fstat and newfstatat(AT_EMPTY_PATH) both report st_nlink == 0.
        assert_eq!(handle(&mut h, &mut files, &mut m, 87, [B, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 5, [fd as u64, B + 2000, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(u64::from_le_bytes(h.mem[2016..2024].try_into().unwrap()), 0);
        put(&mut h, 100, b"\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 262, [fd as u64, B + 100, B + 2200, AT_EMPTY_PATH, 0, 0]), Action::Ret(0));
        assert_eq!(u64::from_le_bytes(h.mem[2216..2224].try_into().unwrap()), 0);

        // Multi-chunk write fault on chunk 2 (buf at end of fake mem): returns partial count AND advances pos.
        h.mem[4096..4096 + CHUNK].fill(0x55);
        let near_end = B + (h.mem.len() - CHUNK) as u64;
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [fd as u64, near_end, (CHUNK * 2) as u64, 0, 0, 0]), Action::Ret(CHUNK as i64));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 0, 1, 0, 0, 0]), Action::Ret(CHUNK as i64));

        // Multi-chunk read fault on chunk 2: returns partial count AND advances pos.
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [fd as u64, B + 4096, CHUNK as u64, 0, 0, 0]), Action::Ret(CHUNK as i64));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [fd as u64, near_end, (CHUNK * 2) as u64, 0, 0, 0]), Action::Ret(CHUNK as i64));
        assert_eq!(handle(&mut h, &mut files, &mut m, 8, [fd as u64, 0, 1, 0, 0, 0]), Action::Ret(CHUNK as i64));

        // Pointer overflow near u64::MAX -> -EFAULT cleanly without panic.
        assert_eq!(handle(&mut h, &mut files, &mut m, 0, [fd as u64, u64::MAX - 4, 16, 0, 0, 0]), Action::Ret(-EFAULT));
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [fd as u64, u64::MAX - 4, 16, 0, 0, 0]), Action::Ret(-EFAULT));
    }

    #[test]
    fn l2a_read_path_page_clipped_and_limits() {
        let mut h = fake();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        // 1. Path placed at the very end of the last mapped 4 KiB page (right before unmapped memory).
        let p = b"data/greeting.txt\0";
        let end_off = (h.mem.len() - p.len()) as u64;
        put(&mut h, end_off, p);
        let Action::Ret(fd) = handle(&mut h, &mut files, &mut m, 2, [B + end_off, O_RDONLY, 0, 0, 0, 0]) else { panic!() };
        assert!(fd >= 3);
        assert_eq!(handle(&mut h, &mut files, &mut m, 3, [fd as u64, 0, 0, 0, 0, 0]), Action::Ret(0));

        // 2. Path crossing a 4 KiB page boundary (4096).
        let cross_off = 4090u64;
        put(&mut h, cross_off, p);
        let mut raw = [0u8; MAX_PATH];
        assert_eq!(read_path(&mut h, B + cross_off, &mut raw), Ok(p.len() - 1));
        assert_eq!(&raw[..p.len() - 1], b"data/greeting.txt");

        // 3. Unterminated string running off the mapped page -> -EFAULT.
        put(&mut h, end_off, b"data/greeting.txtX");
        assert_eq!(read_path(&mut h, B + end_off, &mut raw), Err(-EFAULT));
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B + end_off, O_RDONLY, 0, 0, 0, 0]), Action::Ret(-EFAULT));
        let oob = B + h.mem.len() as u64;
        assert_eq!(read_path(&mut h, oob, &mut raw), Err(-EFAULT));
        assert_eq!(read_path(&mut h, u64::MAX - 4, &mut raw), Err(-EFAULT));

        // 4. 255-char path + NUL (256 bytes total) succeeds; 256-char + NUL (257 bytes) returns -ENAMETOOLONG.
        let mut long255 = [b'a'; 256];
        long255[255] = 0;
        put(&mut h, 100, &long255);
        assert_eq!(read_path(&mut h, B + 100, &mut raw), Ok(255));

        let mut long260 = [b'b'; 261];
        long260[260] = 0;
        put(&mut h, 100, &long260);
        assert_eq!(read_path(&mut h, B + 100, &mut raw), Err(-ENAMETOOLONG));
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B + 100, O_RDONLY, 0, 0, 0, 0]), Action::Ret(-ENAMETOOLONG));
    }

    struct WorkHost {
        inner: Fake,
        dirs: std::collections::BTreeSet<std::string::String>,
        files: std::collections::BTreeMap<std::string::String, Vec<u8>>,
        stat_calls: usize,
    }
    impl WorkHost {
        fn new() -> Self {
            let mut dirs = std::collections::BTreeSet::new();
            dirs.insert(std::string::String::new());
            Self { inner: fake(), dirs, files: Default::default(), stat_calls: 0 }
        }
    }
    impl mem::Mapper for WorkHost {
        fn map(&mut self, a: u64, len: u64) -> Result<(), ()> { self.inner.map(a, len) }
        fn unmap(&mut self, a: u64, len: u64) -> Result<(), ()> { self.inner.unmap(a, len) }
        fn protect(&mut self, a: u64, len: u64, prot: u64) -> Result<(), ()> { self.inner.protect(a, len, prot) }
        fn write(&mut self, a: u64, data: &[u8]) -> Result<(), ()> { self.inner.write(a, data) }
    }
    impl Host for WorkHost {
        fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> { self.inner.read_mem(addr, buf) }
        fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> { self.inner.write_mem(addr, buf) }
        fn out(&mut self, fd: u8, bytes: &[u8]) { self.inner.out(fd, bytes) }
        fn set_fs(&mut self, value: u64) -> Result<(), ()> { self.inner.set_fs(value) }
        fn mono_ns(&mut self) -> u64 { self.inner.mono_ns() }
        fn real_ns(&mut self) -> u64 { self.inner.real_ns() }
        fn sleep_ms(&mut self, ms: u64) { self.inner.sleep_ms(ms) }
        fn note(&mut self, line: &[u8]) { self.inner.note(line) }
        fn random_fill(&mut self, buf: &mut [u8]) -> Result<(), RandomErr> { self.inner.random_fill(buf) }
        fn wipe_secret(&mut self, buf: &mut [u8]) { self.inner.wipe_secret(buf) }
        fn has_app_work(&mut self) -> bool { true }
        fn work_stat(&mut self, rel: &[u8]) -> Result<u64, VfsErr> {
            self.stat_calls += 1;
            let k = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?;
            if let Some(d) = self.files.get(k) {
                Ok(d.len() as u64)
            } else if self.dirs.contains(k) {
                Err(VfsErr::NotFile)
            } else {
                Err(VfsErr::NoEnt)
            }
        }
        fn work_read(&mut self, rel: &[u8], off: u64, buf: &mut [u8]) -> Result<usize, VfsErr> {
            let k = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?;
            let d = self.files.get(k).ok_or(VfsErr::NoEnt)?;
            let off = off as usize;
            if off >= d.len() {
                return Ok(0);
            }
            let n = (d.len() - off).min(buf.len());
            buf[..n].copy_from_slice(&d[off..off + n]);
            Ok(n)
        }
        fn work_write_at(&mut self, rel: &[u8], off: u64, buf: &[u8]) -> Result<usize, VfsErr> {
            let k = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?.into();
            if self.dirs.contains(&k) {
                return Err(VfsErr::NotFile);
            }
            let entry = self.files.entry(k).or_default();
            let off = off as usize;
            if off == 0 && buf.is_empty() {
                entry.clear();
                return Ok(0);
            }
            if off > entry.len() {
                return Err(VfsErr::Inval);
            }
            let end = off + buf.len();
            if end > entry.len() {
                entry.resize(end, 0);
            }
            entry[off..end].copy_from_slice(buf);
            Ok(buf.len())
        }
        fn work_delete(&mut self, rel: &[u8]) -> Result<(), VfsErr> {
            let k: std::string::String = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?.into();
            if self.files.remove(&k).is_some() {
                return Ok(());
            }
            if !self.dirs.contains(&k) {
                return Err(VfsErr::NoEnt);
            }
            let pfx = std::format!("{k}/");
            if self.files.keys().any(|x| x.starts_with(&pfx)) || self.dirs.iter().any(|x| x.starts_with(&pfx)) {
                return Err(VfsErr::NotEmpty);
            }
            self.dirs.remove(&k);
            Ok(())
        }
        fn work_list(&mut self, rel: &[u8], buf: &mut [u8]) -> Result<usize, VfsErr> {
            let k = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?;
            if !self.dirs.contains(k) {
                return Err(VfsErr::NoEnt);
            }
            let mut out = Vec::new();
            for d in &self.dirs {
                if let Some(name) = if k.is_empty() { (!d.is_empty()).then_some(d.as_str()) } else { d.strip_prefix(&std::format!("{k}/")) } {
                    if !name.contains('/') {
                        out.extend_from_slice(std::format!("D\t{name}\t0\n").as_bytes());
                    }
                }
            }
            for (f, data) in &self.files {
                if let Some(name) = if k.is_empty() { Some(f.as_str()) } else { f.strip_prefix(&std::format!("{k}/")) } {
                    if !name.contains('/') {
                        out.extend_from_slice(std::format!("F\t{name}\t{}\n", data.len()).as_bytes());
                    }
                }
            }
            let n = out.len().min(buf.len());
            buf[..n].copy_from_slice(&out[..n]);
            Ok(n)
        }
        fn work_mkdir(&mut self, rel: &[u8]) -> Result<(), VfsErr> {
            let k: std::string::String = std::str::from_utf8(rel).map_err(|_| VfsErr::Inval)?.into();
            if self.files.contains_key(&k) {
                return Err(VfsErr::NotFile);
            }
            self.dirs.insert(k);
            Ok(())
        }
        fn work_rename(&mut self, old_rel: &[u8], new_rel: &[u8]) -> Result<(), VfsErr> {
            let o: std::string::String = std::str::from_utf8(old_rel).map_err(|_| VfsErr::Inval)?.into();
            let n: std::string::String = std::str::from_utf8(new_rel).map_err(|_| VfsErr::Inval)?.into();
            let data = self.files.remove(&o).ok_or(VfsErr::NoEnt)?;
            self.files.insert(n, data);
            Ok(())
        }
    }

    #[test]
    fn l2c_appwork_routing_confinement_and_posix_ops() {
        let mut h = WorkHost::new();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        // Blocked roots fail immediately with -EACCES without touching VFS stat (0 existence leak).
        for blocked in [
            b"/etc/afrihost/tls/key.der\0".as_slice(),
            b"/system/secret\0".as_slice(),
            b"/srv/apps/other/work/x\0".as_slice(),
            b"/daraja/argv\0".as_slice(),
        ] {
            put(&mut h.inner, 0, blocked);
            assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY, 0, 0, 0]), Action::Ret(-EACCES));
            assert_eq!(handle(&mut h, &mut files, &mut m, 4, [B, B + 2000, 0, 0, 0, 0]), Action::Ret(-EACCES));
        }
        put(&mut h.inner, 0, b"/work/../etc/passwd\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY, 0, 0, 0]), Action::Ret(-ENOENT));
        assert_eq!(h.stat_calls, 0);

        // mkdirat + O_CREAT|O_WRONLY|O_APPEND + O_EXCL + readback + O_TRUNC + renameat2 + getdents64 + unlinkat
        put(&mut h.inner, 0, b"/work/sub\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 258, [AT_FDCWD as i64 as u64, B, 0o755, 0, 0, 0]), Action::Ret(0));
        put(&mut h.inner, 0, b"/work/sub/c.txt\0");
        let Action::Ret(fd) = handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT | O_EXCL | O_APPEND, 0o644, 0, 0]) else { panic!() };
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDWR | O_CREAT | O_EXCL, 0o644, 0, 0]), Action::Ret(-EEXIST));
        put(&mut h.inner, 100, b"1\n");
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [fd as u64, B + 100, 2, 0, 0, 0]), Action::Ret(2));
        put(&mut h.inner, 100, b"2\n");
        assert_eq!(handle(&mut h, &mut files, &mut m, 1, [fd as u64, B + 100, 2, 0, 0, 0]), Action::Ret(2));
        assert_eq!(handle(&mut h, &mut files, &mut m, 74, [fd as u64, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 3, [fd as u64, 0, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(h.files["sub/c.txt"], b"1\n2\n");

        // rename inside /work succeeds; cross-fs /work -> /tmp returns -EXDEV.
        put(&mut h.inner, 200, b"/work/sub/d.txt\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 316, [AT_FDCWD as i64 as u64, B, AT_FDCWD as i64 as u64, B + 200, 0, 0]), Action::Ret(0));
        put(&mut h.inner, 300, b"/tmp/d.txt\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 316, [AT_FDCWD as i64 as u64, B + 200, AT_FDCWD as i64 as u64, B + 300, 0, 0]), Action::Ret(-EXDEV));

        // Non-empty rmdir returns -ENOTEMPTY; unlink file then rmdir succeeds.
        put(&mut h.inner, 0, b"/work/sub\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 263, [AT_FDCWD as i64 as u64, B, AT_REMOVEDIR, 0, 0, 0]), Action::Ret(-ENOTEMPTY));
        assert_eq!(handle(&mut h, &mut files, &mut m, 263, [AT_FDCWD as i64 as u64, B + 200, 0, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 263, [AT_FDCWD as i64 as u64, B, AT_REMOVEDIR, 0, 0, 0]), Action::Ret(0));

        // Hardlink / symlink always refused (-EPERM).
        assert_eq!(handle(&mut h, &mut files, &mut m, 265, [0; 6]), Action::Ret(-EPERM));
        assert_eq!(handle(&mut h, &mut files, &mut m, 266, [0; 6]), Action::Ret(-EPERM));
    }

    #[test]
    fn l2c_futex_rt_sigprocmask_and_set_tid_address() {
        let (mut h, mut m) = (fake(), memory());
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);

        assert_eq!(handle(&mut h, &mut files, &mut m, 218, [B + 64, 0, 0, 0, 0, 0]), Action::Ret(1));
        assert_eq!(files.tid_ptr, B + 64);

        // rt_sigprocmask
        assert_eq!(handle(&mut h, &mut files, &mut m, 14, [0, B + 100, B + 108, 4, 0, 0]), Action::Ret(-EINVAL));
        put(&mut h, 100, &0x0000_0000_0004_0104u64.to_le_bytes()); // bits 2, 8 (SIGKILL), 18 (SIGSTOP)
        assert_eq!(handle(&mut h, &mut files, &mut m, 14, [0, B + 100, B + 108, 8, 0, 0]), Action::Ret(0));
        assert_eq!(u64::from_le_bytes(h.mem[108..116].try_into().unwrap()), 0);
        assert_eq!(handle(&mut h, &mut files, &mut m, 14, [0, 0, B + 108, 8, 0, 0]), Action::Ret(0));
        assert_eq!(u64::from_le_bytes(h.mem[108..116].try_into().unwrap()), 4);

        // futex
        put(&mut h, 256, &42u32.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 258, 128, 42, 0, 0, 0]), Action::Ret(-EINVAL));
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 128, 99, 0, 0, 0]), Action::Ret(-EAGAIN));
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 128, 42, 0, 0, 0]), Action::Ret(-EDEADLK));
        put(&mut h, 300, &0u64.to_le_bytes());
        put(&mut h, 308, &1000u64.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 128 | 256, 42, B + 300, 0, 0]), Action::Ret(-ETIMEDOUT));
        put(&mut h, 308, &2_000_000_000u64.to_le_bytes());
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 128, 42, B + 300, 0, 0]), Action::Ret(-EINVAL));
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 129, 1, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 202, [B + 256, 7, 0, 0, 0, 0]), Action::Ret(-ENOSYS));
    }

    #[test]
    fn l2c_normalize_escape_paths_refused_cleanly() {
        let mut h = WorkHost::new();
        let b = bundle();
        let mut arena = VecArena::new();
        let mut files = Files::new(&b, &mut arena);
        let mut m = memory();

        // /data/../../etc/passwd and relative .. both fail cpio::normalise before any VFS probe.
        put(&mut h.inner, 0, b"/data/../../etc/passwd\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 2, [B, O_RDONLY, 0, 0, 0, 0]), Action::Ret(-ENOENT));
        // Chdir into /work/sub then refuse .. (-ENOENT) and non-allowed roots (/etc/shadow -> -EACCES).
        put(&mut h.inner, 0, b"/work/sub\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 258, [AT_FDCWD as i64 as u64, B, 0o755, 0, 0, 0]), Action::Ret(0));
        assert_eq!(handle(&mut h, &mut files, &mut m, 80, [B, 0, 0, 0, 0, 0]), Action::Ret(0));
        let before = h.stat_calls;
        put(&mut h.inner, 0, b"../../etc/shadow\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY, 0, 0, 0]), Action::Ret(-ENOENT));
        put(&mut h.inner, 0, b"/etc/shadow\0");
        assert_eq!(handle(&mut h, &mut files, &mut m, 257, [AT_FDCWD as i64 as u64, B, O_RDONLY, 0, 0, 0]), Action::Ret(-EACCES));
        assert_eq!(h.stat_calls, before);
    }
}
