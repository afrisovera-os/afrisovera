//! Safe updates, step U1 (AFR-0010, 13 Nov 2026): `updatecheck` reads the update file `update.afu` from the
//! root of a FAT32 USB stick and checks it completely. It WRITES NOTHING: not the stick, not a disk, not a
//! firmware variable. Later steps (`updatestage`, `updatetry`) act only on a file this check accepts.
//!
//! The file (AFR-0010 §4): a 128-byte header, a 64-byte Ed25519 signature, then the new boot file.
//!   0   magic "AFRIUPD1"            8  header length (u32, 128)   12  format (u32, 1)
//!   16  target, 16 bytes ASCII, zero padded ("pc-x86_64")         32  release version (u32)
//!   36  reserved (u32, 0)           40  key id: the first 8 bytes of SHA-256(public key)
//!   48  boot file size (u64)        56  SHA-256 of the boot file  88-127 reserved (zero)
//!   128 signature over "AfriSovera update v1", one zero byte, then header bytes 0-127
//!   192 the boot file, exactly "boot file size" bytes, and nothing after it
//! Every field the device acts on is inside the signed header. A key has ONE purpose: the table below holds
//! keys for updates only, so an app publisher's key (integrity.rs) can never pass an update, and the other
//! way round.
//!
//! The stick is untrusted. Every length is bounded before it is used (header 128 bytes, boot file 64 MiB at
//! most, every cluster chain no longer than the file system's cluster count). The boot file is streamed
//! through SHA-256 a sector at a time, never held in memory, and the header is read twice: the second read
//! must give the very bytes the signature was checked over.

use crate::sha256::{self, Sha256};
use crate::update_read::{check_core, rd, Checked, Fat, Key, Purpose, Verdict, Vol, BODY};

/// This system's own release version. An update must carry a higher one (AFR-0010 §6). 1 unless the build sets
/// AFRI_RELEASE (test builds of a version-2 kernel, safe updates U4; a release build refuses it, pc/trial.rs).
pub const RELEASE: u32 = parse_u32(option_env!("AFRI_RELEASE"), 1);

const fn parse_u32(s: Option<&str>, default: u32) -> u32 {
    let Some(s) = s else { return default };
    let b = s.as_bytes();
    assert!(!b.is_empty() && b.len() <= 9, "AFRI_RELEASE must be a number");
    let (mut i, mut v) = (0, 0u32);
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "AFRI_RELEASE must be a number");
        v = v * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    v
}

/// The demo release key's public half: Ed25519 seed 21 22 .. 40 (scripts/make-update.py), NOT a secret.
#[rustfmt::skip]
const DEMO_UPDATE_KEY: [u8; 32] = [
    0xe7, 0xf1, 0x62, 0xa1, 0x0b, 0xec, 0x55, 0x9a, 0xfe, 0xa1, 0x95, 0xe4, 0xdc, 0xe8, 0x4b, 0x69,
    0x56, 0x8d, 0x5d, 0x2c, 0xb0, 0x96, 0x3e, 0xb4, 0x46, 0xc0, 0x68, 0x5e, 0x2b, 0x17, 0xf2, 0xf0,
];

/// The keys this system trusts, each for one purpose. Only a demo key today: the real release key is made
/// and kept offline by the owner (AFR-0010 §7) and replaces this entry in a release build.
static KEYS: [Key; 1] = KEY_TABLE;
const KEY_TABLE: [Key; 1] = [Key { public: DEMO_UPDATE_KEY, purpose: Purpose::Update, demo: true }];

/// The demo app publisher key in `integrity.rs` (seed 01 02 .. 20, scripts/sign-app.py), NOT a secret.
#[cfg(feature = "release")]
#[rustfmt::skip]
const DEMO_APP_KEY: [u8; 32] = [
    0x79, 0xb5, 0x56, 0x2e, 0x8f, 0xe6, 0x54, 0xf9, 0x40, 0x78, 0xb1, 0x12, 0xe8, 0xa9, 0x8b, 0xa7,
    0x90, 0x1f, 0x85, 0x3a, 0xe6, 0x95, 0xbe, 0xd7, 0xe0, 0xe3, 0x91, 0x0b, 0xad, 0x04, 0x96, 0x64,
];

/// True when `a` and `b` are the same 32 bytes (usable in a const check).
#[cfg(feature = "release")]
const fn same32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut j = 0;
    while j < 32 {
        if a[j] != b[j] {
            return false;
        }
        j += 1;
    }
    true
}

/// True when some row of `t` holds the demo update key's bytes, whatever its `demo` flag says.
#[cfg(feature = "release")]
const fn holds_demo_update_key(t: &[Key]) -> bool {
    let mut i = 0;
    while i < t.len() {
        if same32(&t[i].public, &DEMO_UPDATE_KEY) {
            return true;
        }
        i += 1;
    }
    false
}

/// True when some row of `t` holds the demo driver catalog key's bytes, whatever its `demo` flag says.
#[cfg(feature = "release")]
const fn holds_demo_catalog_key(t: &[crate::drvidx::CatalogKey]) -> bool {
    let mut i = 0;
    while i < t.len() {
        if same32(&t[i].public, &crate::drvidx::DEMO_CATALOG_KEY) {
            return true;
        }
        i += 1;
    }
    false
}

// AFR-0010 §7 (OS_REQUESTS item 9): a release build may not be a test image. `test-apps` bundles the test apps and
// niavm's sandbox-test build, which exist only to be refused or to misbehave on purpose.
#[cfg(all(feature = "release", feature = "test-apps"))]
const _: () = panic!("release build refused: the test images' feature test-apps is set (AFR-0010 section 7)");
// The same for the bench apps (the architect, 22 Nov): a release build may not be a bench image either.
#[cfg(all(feature = "release", feature = "bench-apps"))]
const _: () = panic!("release build refused: the bench images' feature bench-apps is set (AFR-0010 section 7)");
// Holistic Chief Architect hardening: test-only Daraja bundles and Wi-Fi simulator can never compile into a release kernel.
#[cfg(all(feature = "release", feature = "compat0"))]
const _: () = panic!("release build refused: the compat test feature compat0 is set (AFR-0010 section 7)");
#[cfg(all(feature = "release", feature = "win0"))]
const _: () = panic!("release build refused: the Windows compat test feature win0 is set (AFR-0010 section 7)");
#[cfg(all(feature = "release", feature = "mac0"))]
const _: () = panic!("release build refused: the macOS compat test feature mac0 is set (AFR-0010 section 7)");
#[cfg(all(feature = "release", feature = "wifi-sim"))]
const _: () = panic!("release build refused: the Wi-Fi test feature wifi-sim is set (AFR-0010 section 7)");

// AFR-0010 §7: a build marked for release (`--features pc,release`) must trust no demo key, update, app, or driver
// catalog. Checked as the kernel compiles, so such a build cannot be made at all, in CI or anywhere else; the suite
// pc-releaseguard proves the check is armed. Today it always stops: the owner's keys do not exist yet.
// Both the update table and DRIVER_CATALOG_KEY_TABLE are checked twice: by the `demo` flag, and by raw key bytes,
// so a demo key copied into a row marked `demo: false` is caught too (architect, 14 Nov 2026 & DRV-AI-2 Slice 3).
#[cfg(feature = "release")]
const _: () = {
    let mut i = 0;
    while i < KEY_TABLE.len() {
        assert!(!KEY_TABLE[i].demo, "release build refused: it trusts the DEMO update key (AFR-0010 section 7)");
        i += 1;
    }
};
#[cfg(feature = "release")]
const _: () = assert!(
    !holds_demo_update_key(&KEY_TABLE),
    "release build refused: a key table row holds the DEMO update key's bytes (AFR-0010 section 7)"
);
#[cfg(feature = "release")]
const _: () = assert!(
    !same32(&crate::integrity::PUBLISHER_PUBKEY, &DEMO_APP_KEY),
    "release build refused: it trusts the DEMO app publisher key (AFR-0010 section 7)"
);
#[cfg(feature = "release")]
const _: () = {
    let t = &crate::drvidx::DRIVER_CATALOG_KEY_TABLE;
    let mut i = 0;
    while i < t.len() {
        assert!(!t[i].demo, "release build refused: it trusts the DEMO driver catalog key (DRV-AI-2)");
        assert!(
            !same32(&t[i].public, &DEMO_UPDATE_KEY) && !same32(&t[i].public, &DEMO_APP_KEY),
            "release build refused: driver catalog key reuses update or app demo key (DRV-AI-2)"
        );
        i += 1;
    }
};
#[cfg(feature = "release")]
const _: () = assert!(
    !holds_demo_catalog_key(&crate::drvidx::DRIVER_CATALOG_KEY_TABLE),
    "release build refused: a driver catalog key table row holds the DEMO catalog key's bytes (DRV-AI-2)"
);
// pc-releaseguard's planted rows: the demo update key's and demo catalog key's bytes marked `demo: false`.
// Built only with test feature `releaseguard-plant`; these messages prove the byte checks catch what flag checks cannot.
#[cfg(feature = "releaseguard-plant")]
const _: () = assert!(
    !holds_demo_update_key(&[Key { public: DEMO_UPDATE_KEY, purpose: Purpose::Update, demo: false }]),
    "release build refused: the planted row (demo: false) holds the DEMO update key's bytes (AFR-0010 section 7)"
);
#[cfg(feature = "releaseguard-plant")]
const _: () = assert!(
    !holds_demo_catalog_key(&[crate::drvidx::CatalogKey { public: crate::drvidx::DEMO_CATALOG_KEY, demo: false }]),
    "release build refused: the planted catalog row (demo: false) holds the DEMO catalog key's bytes (DRV-AI-2)"
);


/// One boot line, so a test build can never pass for a release one.
pub fn boot_line() {
    if KEYS.iter().any(|k| k.demo) {
        crate::kprintln!("[pc] updates: release {}; trusts the DEMO release key: a test build, not for release", RELEASE);
    } else {
        crate::kprintln!("[pc] updates: release {}", RELEASE);
    }
}


/// The whole check. Err(reason) for a file that is refused; the outer Err for a stick that has none. The reading and
/// checking are pc/update_read.rs's `check_core`; the words are this file's, byte for byte as before the split.
fn check(cmd: &str) -> Result<Result<(Checked, Vol, u32), &'static str>, &'static str> {
    match check_core(RELEASE, &KEYS) {
        Verdict::NoStick => Err("no USB stick; put update.afu on a FAT32 stick and plug it in"),
        Verdict::NoFs(why) => {
            crate::kprintln!("{}: the USB stick has no FAT32 file system AfriSovera can read ({})", cmd, why);
            Err("no update file read")
        }
        Verdict::NoFile => Err("no update.afu in the USB stick's top folder"),
        Verdict::Refused(why) => Ok(Err(why)),
        Verdict::NotNewer(version) => {
            crate::kprintln!("{}: it is version {}; this system is version {}", cmd, version, RELEASE);
            Ok(Err("it is not newer than this system"))
        }
        Verdict::Accepted(c, v, clus) => Ok(Ok((c, v, clus))),
    }
}

/// `updatecheck`: read and check update.afu on the USB stick. Reads only.
pub fn command() {
    match check("updatecheck") {
        Err(why) => crate::kprintln!("updatecheck: {}; nothing written", why),
        Ok(Err(why)) => crate::kprintln!("updatecheck: REFUSED: {}; nothing written", why),
        Ok(Ok((c, _, _))) => {
            let mut hex = [0u8; 64];
            sha256::to_hex(&c.boot_sha, &mut hex);
            crate::kprintln!(
                "updatecheck: update.afu: version {} for pc-x86_64, boot file {} KiB, SHA-256 {}",
                c.version,
                c.boot_size.div_ceil(1024),
                core::str::from_utf8(&hex[..16]).unwrap_or("?")
            );
            if c.demo {
                crate::kprintln!("updatecheck: signed by the DEMO release key: a test build, never a real update");
            }
            crate::kprintln!("updatecheck: OK: version {} is newer than this system (version {}); nothing written", c.version, RELEASE);
        }
    }
}

// --- `updatestage [yes <code>]` / `updatestage remove [yes <code>]` (safe updates U3, AFR-0010 section 8) ---
//
// The checked boot file copied from the stick into the SPARE slot of \EFI\afrisovera (the file the main entry does
// NOT name), read back from the EFI partition and its SHA-256 compared with the signed header, then a Boot####
// "AfriSovera trial" added at the END of BootOrder. The running system and the main entry are never touched; nothing
// boots the spare until `updatetry` (U4). The architect's rules (ARCHITECT_REVIEWS 14 Nov 2026) are in esp/stage.rs.

/// The boot file inside update.afu (from byte BODY), read from the stick in order for the EFI writer, hashed as it
/// goes. It never gives more than the signed size, and asks the stick for each sector once.
struct StickFile<'a> {
    v: &'a Vol,
    fat: Fat,
    c: u32,      // the cluster holding the next sector to load
    k: u64,      // that sector's place in its cluster
    loaded: u64, // file sectors loaded so far (`cur` holds sector loaded - 1)
    cur: [u8; 512],
    size: u64,
    next: u64, // the byte `fill` must be asked for next
    sha: Sha256,
}

impl StickFile<'_> {
    /// File sector `want` (of update.afu) into `cur`; only forward.
    fn load(&mut self, want: u64) -> bool {
        while self.loaded <= want {
            if self.k == self.v.spc {
                match self.v.next_in(self.c, &mut self.fat) {
                    Some(n) => self.c = n,
                    None => return false,
                }
                self.k = 0;
            }
            if !rd(self.v.sector(self.c) + self.k, &mut self.cur) {
                return false;
            }
            self.k += 1;
            self.loaded += 1;
        }
        self.loaded == want + 1
    }
}

impl crate::esp::Source for StickFile<'_> {
    fn fill(&mut self, from: usize, out: &mut [u8]) -> bool {
        if from as u64 != self.next {
            return false; // asked out of order: the writer never does this
        }
        self.next += out.len() as u64;
        let end = (from as u64 + out.len() as u64).min(self.size);
        let mut b = from as u64;
        while b < end {
            let at = BODY + b;
            if !self.load(at / 512) {
                return false;
            }
            let o = (at % 512) as usize;
            let n = ((512 - o) as u64).min(end - b) as usize;
            let d = (b - from as u64) as usize;
            out[d..d + n].copy_from_slice(&self.cur[o..o + n]);
            b += n as u64;
        }
        if end > from as u64 {
            self.sha.update(&out[..(end - from as u64) as usize]);
        }
        true
    }
}

/// The spare slot for the file the main entry names: Some((spare's long name, its full path)).
fn spare_for(main: &[u8]) -> Option<(&'static str, &'static str)> {
    if main == b"\\efi\\afrisovera\\afrisovera.efi" {
        Some((crate::esp::stage::SLOT_B, "\\EFI\\afrisovera\\afrisovera-b.efi"))
    } else if main == b"\\efi\\afrisovera\\afrisovera-b.efi" {
        Some((crate::esp::stage::SLOT_A, "\\EFI\\afrisovera\\afrisovera.efi"))
    } else {
        None
    }
}

/// The main entry, checked as the architect set (exactly one "AfriSovera", BootCurrent equal to it, naming one of
/// our two files): (it, the spare's long name, the spare's path), or the line to print.
pub(crate) fn main_and_spare(cmd: &str) -> Option<(crate::bootent::Main, &'static str, &'static str)> {
    use crate::bootent::NoMain;
    let m = match crate::bootent::main_exact() {
        Ok(m) => m,
        Err(NoMain::NotRead) => {
            crate::kprintln!("{}: the firmware's boot entries could not be read at power-on; nothing written", cmd);
            return None;
        }
        Err(NoMain::Count(0)) => {
            crate::kprintln!("{}: no boot entry is named exactly \"AfriSovera\" (bootentry adds it); nothing written", cmd);
            return None;
        }
        Err(NoMain::Count(n)) => {
            crate::kprintln!("{}: {} boot entries are named exactly \"AfriSovera\", so which one is this system's is not known; nothing written", cmd, n);
            return None;
        }
        Err(NoMain::NoPartition) => {
            crate::kprintln!("{}: the \"AfriSovera\" boot entry names no GPT partition; nothing written", cmd);
            return None;
        }
    };
    if crate::bootent::current() != Some(m.num) {
        crate::kprintln!("{}: this system was not started by AfriSovera's own boot entry (a USB stick, a trial, or another entry); nothing written", cmd);
        return None;
    }
    let Some((long, path)) = spare_for(&m.file[..m.file_n]) else {
        crate::kprintln!("{}: AfriSovera's boot entry names a file that is not one of its two boot files; nothing written", cmd);
        return None;
    };
    Some((m, long, path))
}

fn kib(b: u64) -> u64 {
    b.div_ceil(1024)
}

/// `updatestage [yes <code>]`
pub fn stage(given: Option<&str>) {
    const CMD: &str = "updatestage";
    // 1: U1's whole check
    let (c, v, clus) = match check(CMD) {
        Err(why) => {
            crate::kprintln!("{}: {}; nothing written", CMD, why);
            return;
        }
        Ok(Err(why)) => {
            crate::kprintln!("{}: REFUSED: {}; nothing written", CMD, why);
            return;
        }
        Ok(Ok(x)) => x,
    };
    if c.boot_size > crate::esp::stage::STAGE_MAX {
        crate::kprintln!("{}: REFUSED: its boot file is {} KiB; staging takes at most {} KiB; nothing written", CMD, kib(c.boot_size), kib(crate::esp::stage::STAGE_MAX));
        return;
    }
    // 2: the main entry and the spare, read, not assumed
    let Some((m, spare, path)) = main_and_spare(CMD) else { return };
    // 3: the EFI partition the main entry names
    let esp = match crate::esp::stage::open(&m.guid) {
        Ok(e) => e,
        Err(why) => {
            crate::kprintln!("{}: {}; nothing written", CMD, why);
            return;
        }
    };
    let cb = esp.cluster_bytes();
    let free = match esp.free() {
        Ok(f) => f,
        Err(why) => {
            crate::kprintln!("{}: the EFI partition: {}; nothing written", CMD, why);
            return;
        }
    };
    let old = match esp.live(spare) {
        Ok(o) => o,
        Err(why) => {
            crate::kprintln!("{}: \\EFI\\afrisovera: {}; nothing written", CMD, why);
            return;
        }
    };
    let old_clusters = old.map_or(0, |o| (o.size as u64).div_ceil(cb));
    let need = c.boot_size.div_ceil(cb).max(1);
    let keep = crate::esp::stage::KEEP_FREE.div_ceil(cb);
    if free + old_clusters < need + keep {
        crate::kprintln!(
            "{}: the EFI partition has {} KiB free; the update needs {} KiB and 2 MiB must stay free; nothing written",
            CMD,
            kib((free + old_clusters) * cb),
            kib(need * cb)
        );
        return;
    }
    let mut hex = [0u8; 64];
    sha256::to_hex(&c.boot_sha, &mut hex);
    crate::kprintln!(
        "{}: version {} ({} KiB, SHA-256 {}) -> {} in the EFI partition AfriSovera's boot entry names; the running system ({}) is not touched",
        CMD,
        c.version,
        kib(c.boot_size),
        core::str::from_utf8(&hex[..16]).unwrap_or("?"),
        path,
        core::str::from_utf8(&m.file[..m.file_n]).unwrap_or("?")
    );
    if c.demo {
        crate::kprintln!("{}: signed by the DEMO release key: a test build, never a real update", CMD);
    }
    match old {
        Some(o) => crate::kprintln!(
            "  this replaces the older system kept in the spare slot ({} KiB); after this, updateback returns to version {} once the new one is kept",
            kib(o.size as u64),
            RELEASE
        ),
        None => crate::kprintln!("  the spare slot is empty; after this, updateback returns to version {} once the new one is kept", RELEASE),
    }
    crate::kprintln!("  then a boot entry \"AfriSovera trial\" is added at the END of BootOrder; nothing starts it until updatetry");
    let Some(want) = esp.code(CMD.as_bytes(), c.version, &c.boot_sha) else {
        crate::kprintln!("{}: a read FAILED; nothing written", CMD);
        return;
    };
    if !crate::esp::agreed(CMD, given, want) {
        return;
    }
    // 4: no entry may point at the spare while it changes
    if let Err(why) = crate::bootent::trial_remove() {
        crate::kprintln!("{}: the old trial entry: {}; nothing else written", CMD, why);
        return;
    }
    // a chain a power cut left behind, freed under the three rules
    match esp.reclaim() {
        Ok((n, k, left)) => {
            if k > 0 {
                crate::kprintln!("{}: freed {} KiB a cut-off earlier stage left behind ({} chain(s))", CMD, kib(n * cb), k);
            }
            if left > 0 {
                crate::kprintln!("{}: {} old deleted entry(ies) of ours left alone (their clusters are not certainly ours)", CMD, left);
            }
        }
        Err(why) => {
            crate::kprintln!("{}: {}; the spare slot was not changed", CMD, why);
            return;
        }
    }
    // the old spare out
    if let Err(why) = esp.free_file(spare) {
        crate::kprintln!("{}: {}. The main system is untouched; the way back (updateback) is gone until a stage succeeds", CMD, why);
        return;
    }
    // 5: the new spare, streamed from the stick
    let mut src = StickFile { v: &v, fat: Fat { at: u64::MAX, s: [0; 512] }, c: clus, k: 0, loaded: 0, cur: [0; 512], size: c.boot_size, next: 0, sha: Sha256::new() };
    crate::kprintln!("{}: writing", CMD);
    let wrote = esp.write(spare, c.boot_size, &mut src);
    let stick_sha = src.sha.finish();
    if let Err(why) = wrote {
        crate::kprintln!("{}: {}. Nothing points at the spare file; the main system is untouched; the way back (updateback) is gone until a stage succeeds", CMD, why);
        return;
    }
    // 6: what is written is what was checked
    let back = esp.read_back(spare, c.boot_size);
    let bad = match back {
        Err(why) => Some(why),
        Ok((sha, _)) if sha != c.boot_sha => Some("the copy in the EFI partition does not match the SHA-256 in the signed header"),
        Ok(_) if stick_sha != c.boot_sha => Some("the USB stick gave different bytes this time"),
        Ok(_) => None,
    };
    if let Some(why) = bad {
        let freed = esp.free_file(spare).is_ok();
        crate::kprintln!(
            "{}: REFUSED: {}; the spare file was {}; no boot entry points at it; the main system is untouched",
            CMD,
            why,
            if freed { "taken out again" } else { "NOT taken out (updatestage remove takes it out)" }
        );
        return;
    }
    // the record (advice only): the spare's version and SHA, and the running file's own
    let run_long = if spare == crate::esp::stage::SLOT_B { crate::esp::stage::SLOT_A } else { crate::esp::stage::SLOT_B };
    let running = esp.live(run_long).ok().flatten().and_then(|l| esp.read_back(run_long, l.size as u64).ok()).map(|b| b.0);
    crate::trial::note_staged(if spare == crate::esp::stage::SLOT_B { 1 } else { 0 }, c.version, &c.boot_sha, running);
    // 7: the trial entry, last in BootOrder
    match crate::bootent::trial_add(&m, path) {
        Ok(num) => {
            let nm = crate::bootent::name(num);
            let free_now = back.map_or(0, |b| b.1);
            crate::kprintln!(
                "{}: version {} staged in {}, read back the same ({} KiB free now); {} \"AfriSovera trial\" added at the END of BootOrder; updatetry starts it once; nothing else changed",
                CMD,
                c.version,
                path,
                kib(free_now * cb),
                core::str::from_utf8(&nm).unwrap_or("?")
            );
        }
        Err(why) => crate::kprintln!("{}: the spare file is written and read back, but the trial entry: {}; updatestage again adds it", CMD, why),
    }
}

/// `updatestage remove [yes <code>]`: the trial entry out (BootOrder first), then the spare file, only if the main
/// entry does not name it.
pub fn unstage(given: Option<&str>) {
    const CMD: &str = "updatestage remove";
    let Some((m, spare, _)) = main_and_spare(CMD) else { return };
    let esp = match crate::esp::stage::open(&m.guid) {
        Ok(e) => e,
        Err(why) => {
            crate::kprintln!("{}: {}; nothing written", CMD, why);
            return;
        }
    };
    let old = match esp.live(spare) {
        Ok(o) => o,
        Err(why) => {
            crate::kprintln!("{}: \\EFI\\afrisovera: {}; nothing written", CMD, why);
            return;
        }
    };
    let trial = crate::bootent::trial_number();
    if old.is_none() && trial.is_none() {
        crate::kprintln!("{}: nothing is staged (no spare file, no trial entry); nothing to do", CMD);
        return;
    }
    crate::kprintln!(
        "{}: {}{}; the running system ({}) and its entry stay",
        CMD,
        if trial.is_some() { "the \"AfriSovera trial\" entry is taken out" } else { "no trial entry" },
        if old.is_some() { ", then the spare file is taken out" } else { "" },
        core::str::from_utf8(&m.file[..m.file_n]).unwrap_or("?")
    );
    let Some(want) = esp.code(CMD.as_bytes(), 0, &[0; 32]) else {
        crate::kprintln!("{}: a read FAILED; nothing written", CMD);
        return;
    };
    if !crate::esp::agreed(CMD, given, want) {
        return;
    }
    if let Err(why) = crate::bootent::trial_remove() {
        crate::kprintln!("{}: {}; the spare file was not touched", CMD, why);
        return;
    }
    match esp.free_file(spare) {
        Ok(n) => crate::kprintln!("{}: done; {} KiB freed; the firmware's boot entries and \\EFI\\afrisovera are as before updatestage", CMD, kib(n * esp.cluster_bytes())),
        Err(why) => crate::kprintln!("{}: the trial entry is out, but the spare file: {}", CMD, why),
    }
}
