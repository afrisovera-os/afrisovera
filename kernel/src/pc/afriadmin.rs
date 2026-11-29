//! SC-9 Deterministic Preview-and-Confirm Server Admin (`Settings -> Cloud -> Setup Server` & `afriadmin`).
//! Uses `#![forbid(unsafe_code)]` `userland/afri-admin-plan` with zero ambient AI file-write authority:
//! proposes and compiles manifests first, refuses `OverPrivileged` / `QuotaExceeded` / `RamCapExceeded`
//! fail-closed before preview, requires explicit confirmation (`Confirm` or `afriadmin confirm yes`),
//! refuses trial boots, and commits atomically via `/etc/afrihost.prev/` <-> `/etc/afrihost/` directory swap.

#[path = "../../../userland/afri-admin-plan/src/lib.rs"]
pub mod plan;

use core::ptr::{addr_of, addr_of_mut};
use plan::{
    compile_plan, format_preview_summary, format_site_conf, format_zone_file, parse_intent_text,
    preset_intent, AdminManifest, PlanErr,
};

struct StagedPlan {
    manifest: AdminManifest,
    site_conf: [u8; 512],
    site_len: usize,
    zone_buf: [u8; 512],
    zone_len: usize,
    summary_buf: [u8; 512],
    summary_len: usize,
}

static mut STAGED: Option<StagedPlan> = None;

fn host_limits() -> (u32, u64, u64, u32) {
    let ram = (crate::ram_mib() as u32).max(128);
    let (free_b, total_b, blk) = crate::vfs::afriadmin_fs_stats();
    (ram, free_b, total_b, blk)
}

fn err_label(e: PlanErr) -> &'static str {
    match e {
        PlanErr::Malformed => "Malformed",
        PlanErr::BadDomain => "BadDomain",
        PlanErr::OverPrivileged => "OverPrivileged",
        PlanErr::QuotaExceeded => "QuotaExceeded",
        PlanErr::RamCapExceeded => "RamCapExceeded",
        PlanErr::BufferTooSmall => "BufferTooSmall",
    }
}

fn compile_and_stage(spec: &str) -> Result<(), &'static str> {
    let (ram, free_b, total_b, blk) = host_limits();
    let trimmed = spec.trim();
    let intent = if let Some(rest) = trimmed.strip_prefix("preset ") {
        let mut it = rest.split_whitespace();
        let pid: u8 = it.next().and_then(|s| s.parse().ok()).ok_or("Malformed")?;
        let dom = it.next().ok_or("Malformed")?;
        preset_intent(pid, dom.as_bytes(), ram, free_b, total_b, blk).map_err(err_label)?
    } else if let Some(dom) = trimmed.strip_prefix("private_cloud ") {
        preset_intent(0, dom.trim().as_bytes(), ram, free_b, total_b, blk).map_err(err_label)?
    } else if let Some(dom) = trimmed.strip_prefix("static ") {
        preset_intent(1, dom.trim().as_bytes(), ram, free_b, total_b, blk).map_err(err_label)?
    } else if let Some(dom) = trimmed.strip_prefix("relay ") {
        preset_intent(2, dom.trim().as_bytes(), ram, free_b, total_b, blk).map_err(err_label)?
    } else {
        parse_intent_text(trimmed.as_bytes(), ram, free_b, total_b, blk).map_err(err_label)?
    };
    let m = compile_plan(&intent).map_err(err_label)?;
    let raw_ip = crate::virtio::dhcp_ip();
    let ip = if raw_ip == [0; 4] { [10, 0, 2, 15] } else { raw_ip };
    let mut site_conf = [0u8; 512];
    let site_len = format_site_conf(&m, &mut site_conf).ok_or("BufferTooSmall")?;
    let mut zone_buf = [0u8; 512];
    let zone_len = format_zone_file(&m, ip, &mut zone_buf).ok_or("BufferTooSmall")?;
    let mut summary_buf = [0u8; 512];
    let summary_len = format_preview_summary(&m, &mut summary_buf).ok_or("BufferTooSmall")?;

    // SAFETY: single-core kernel shell / desk context.
    unsafe {
        *addr_of_mut!(STAGED) = Some(StagedPlan {
            manifest: m,
            site_conf,
            site_len,
            zone_buf,
            zone_len,
            summary_buf,
            summary_len,
        });
    }
    Ok(())
}

pub fn ui_stage_preset() -> Result<(), &'static str> {
    let (_, free_b, _, _) = host_limits();
    if free_b > 0 {
        compile_and_stage("preset 0 mybox.afrisovera.local")
    } else {
        compile_and_stage("preset 1 mybox.afrisovera.local")
    }
}

pub fn ui_confirm() -> Result<(), &'static str> {
    if crate::trial::on_trial() || crate::vfs::is_trial_ro() {
        return Err("refused on trial boot");
    }
    // SAFETY: single-core desk/shell context.
    let staged = unsafe { (*addr_of!(STAGED)).as_ref() }.ok_or("no staged plan")?;
    let dom = staged.manifest.domain_bytes();
    crate::vfs::afriadmin_apply_manifest(
        &staged.site_conf[..staged.site_len],
        dom,
        &staged.zone_buf[..staged.zone_len],
    )
    .map_err(|_| "vfs apply refused")?;
    // SAFETY: single-core desk/shell context.
    unsafe { *addr_of_mut!(STAGED) = None };
    Ok(())
}

pub fn ui_rollback() -> Result<(), &'static str> {
    if crate::trial::on_trial() || crate::vfs::is_trial_ro() {
        return Err("refused on trial boot");
    }
    crate::vfs::afriadmin_rollback().map_err(|_| "rollback unavailable")?;
    // SAFETY: single-core desk/shell context.
    unsafe { *addr_of_mut!(STAGED) = None };
    Ok(())
}

pub fn ui_summary() -> Option<&'static str> {
    // SAFETY: single-core desk/paint context.
    unsafe {
        (*addr_of!(STAGED))
            .as_ref()
            .and_then(|s| core::str::from_utf8(&s.summary_buf[..s.summary_len]).ok())
    }
}

fn selftest() -> bool {
    let prev = unsafe { (*addr_of_mut!(STAGED)).take() };
    let ram = 1024u32;
    let total = 8192u64;
    let free = 6000u64;
    let blk = 4096u32;

    let mut ok = true;
    // 1. Valid preset compiles deterministically without touching VFS.
    if let Ok(p) = preset_intent(0, b"App.AfriSovera.Test", ram, free, total, blk) {
        if let Ok(m) = compile_plan(&p) {
            if m.domain_bytes() != b"app.afrisovera.test" || !m.drive_enabled {
                ok = false;
            }
        } else {
            ok = false;
        }
    } else {
        ok = false;
    }

    // 2. OverPrivileged rejections fail closed.
    let bad_specs: [&[u8]; 5] = [
        b"domain=app.test;app=static;vfs_scope=/system",
        b"domain=app.test;app=static;vfs_scope=/etc/afrihost/tls",
        b"domain=*.evil.test;app=static",
        b"domain=app.test;app=static;egress=full_wan",
        b"domain=app.test;app=static;raw_sockets=true",
    ];
    for spec in bad_specs {
        let refused = match parse_intent_text(spec, ram, free, total, blk) {
            Ok(i) => compile_plan(&i) == Err(PlanErr::OverPrivileged),
            Err(PlanErr::OverPrivileged) => true,
            _ => false,
        };
        if !refused {
            ok = false;
        }
    }

    // 3. RAM > 85% and Quota > 80% fail closed.
    if let Ok(i) = parse_intent_text(b"domain=app.test;app=static;ram_cap_mib=900", ram, free, total, blk) {
        if compile_plan(&i) != Err(PlanErr::RamCapExceeded) {
            ok = false;
        }
    } else {
        ok = false;
    }
    if let Ok(i) = parse_intent_text(b"domain=app.test;app=drive;storage_mib=25", ram, free, total, blk) {
        if compile_plan(&i) != Err(PlanErr::QuotaExceeded) {
            ok = false;
        }
    } else {
        ok = false;
    }

    unsafe { *addr_of_mut!(STAGED) = prev };
    ok
}

pub fn cmd(args: &str) {
    let args = args.trim();
    if args == "selftest" {
        if selftest() {
            crate::kprintln!("[afriadmin] selftest: PASS (0 AI writes, OverPrivileged/Ram/Quota fail-closed)");
        } else {
            crate::kprintln!("[afriadmin] selftest: FAIL");
        }
        return;
    }
    if args == "status" || args.is_empty() {
        let staged = unsafe { (*addr_of!(STAGED)).is_some() };
        let has_prev = crate::vfs::afriadmin_has_prev();
        let (tls_ok, drive_ok) = crate::vfs::afriadmin_preserved_ok();
        let mut sc = [0u8; 512];
        let applied_len = crate::vfs::afriadmin_read_site_conf(&mut sc).unwrap_or(0);
        let applied = core::str::from_utf8(&sc[..applied_len]).unwrap_or("");
        crate::kprintln!(
            "[afriadmin] status: staged={} prev={} trial={} tls_cert={} drive_docs={} applied_bytes={}",
            staged,
            has_prev,
            crate::trial::on_trial(),
            tls_ok,
            drive_ok,
            applied_len
        );
        if applied_len > 0 {
            crate::kprintln!("{}", applied);
        }
        return;
    }
    if args == "preview" {
        match ui_summary() {
            Some(s) => crate::kprintln!("[afriadmin] preview (0 files written):\n{}", s),
            None => crate::kprintln!("[afriadmin] preview: no staged plan"),
        }
        return;
    }
    if let Some(spec) = args.strip_prefix("propose ") {
        match compile_and_stage(spec) {
            Ok(()) => {
                let s = ui_summary().unwrap_or("");
                crate::kprintln!("[afriadmin] staged deterministic preview (0 files written):\n{}", s);
            }
            Err(e) => {
                unsafe { *addr_of_mut!(STAGED) = None };
                crate::kprintln!("[afriadmin] refused: {}", e);
            }
        }
        return;
    }
    if let Some(rest) = args.strip_prefix("confirm") {
        let r = rest.trim();
        if r != "yes" {
            crate::kprintln!("[afriadmin] confirm refused: pass explicit 'afriadmin confirm yes'");
            return;
        }
        match ui_confirm() {
            Ok(()) => crate::kprintln!("[afriadmin] applied atomic swap (/etc/afrihost.prev preserved)"),
            Err(e) => crate::kprintln!("[afriadmin] confirm refused: {}", e),
        }
        return;
    }
    if args == "rollback" {
        match ui_rollback() {
            Ok(()) => crate::kprintln!("[afriadmin] rolled back to /etc/afrihost.prev"),
            Err(e) => crate::kprintln!("[afriadmin] rollback refused: {}", e),
        }
        return;
    }
    if args == "seedbase" {
        if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
            crate::kprintln!("[afriadmin] seedbase refused: requires fw_cfg opt/afrisovera/test-grants");
            return;
        }
        match crate::vfs::afriadmin_seed_baseline(b"domain=baseline.afrisovera.local\napp=static\ndrive=0\n") {
            Ok(()) => crate::kprintln!("[afriadmin] seedbase ok"),
            Err(_) => crate::kprintln!("[afriadmin] seedbase failed"),
        }
        return;
    }
    crate::kprintln!("afriadmin: usage: afriadmin status|propose <spec>|preview|confirm yes|rollback|seedbase|selftest");
}
