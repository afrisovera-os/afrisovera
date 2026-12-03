//! The PC side of `shell.rs`'s architecture seam (see `kernel/src/shell_arch.rs`).
//!
//! `shell.rs` is the ARM kernel's shell, compiled unchanged into the PC kernel. A few of
//! its commands read ARM-only hardware directly: an MMIO base the PC does not have (the
//! PL031 RTC, PL011 ID registers, GIC, fw_cfg's MMIO window) or an AArch64 system register.
//! `intercept` runs first in `exec` and answers those on the PC: with the PC's REAL
//! equivalent where one is cheap (CMOS clock, CPUID, the 16550's registers, the local
//! APIC, fw_cfg over I/O ports, CR3/IDTR/CR0/CR4/EFER), and otherwise with an honest
//! "not on this PC" line. Every other command runs the shared code as is.

use crate::cpu::{inb, rdmsr};

/// The value an ARM system-register read yields on the PC: there are no ARM system
/// registers, so 0. (`unsafe` only so the `unsafe {}` block around each call site in
/// `shell.rs` stays meaningful on the PC.)
pub unsafe fn sysreg(_name: &str) -> u64 {
    0
}

fn cpuid(leaf: u32, sub: u32) -> (u32, u32, u32, u32) {
    #[allow(unused_unsafe)]
    // SAFETY: CPUID is available on every x86-64 CPU; leaves past the maximum return zeros.
    let r = unsafe { core::arch::x86_64::__cpuid_count(leaf, sub) };
    (r.eax, r.ebx, r.ecx, r.edx)
}

fn cr(n: u8) -> u64 {
    let v: u64;
    // SAFETY: reading a control register in ring 0 has no side effects.
    unsafe {
        match n {
            0 => core::arch::asm!("mov {}, cr0", out(reg) v, options(nomem, nostack)),
            3 => core::arch::asm!("mov {}, cr3", out(reg) v, options(nomem, nostack)),
            _ => core::arch::asm!("mov {}, cr4", out(reg) v, options(nomem, nostack)),
        }
    }
    v
}

fn idtr() -> (u64, u16) {
    let mut d = [0u8; 10];
    // SAFETY: SIDT stores 10 bytes into the buffer.
    unsafe { core::arch::asm!("sidt [{}]", in(reg) d.as_mut_ptr(), options(nostack)) };
    let limit = u16::from_le_bytes([d[0], d[1]]);
    let mut b = [0u8; 8];
    b.copy_from_slice(&d[2..10]);
    (u64::from_le_bytes(b), limit)
}

fn vendor() -> [u8; 12] {
    let (_, b, c, d) = cpuid(0, 0);
    let mut v = [0u8; 12];
    v[..4].copy_from_slice(&b.to_le_bytes());
    v[4..8].copy_from_slice(&d.to_le_bytes());
    v[8..].copy_from_slice(&c.to_le_bytes());
    v
}

fn ascii(b: &[u8]) -> &str {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    core::str::from_utf8(&b[..end]).unwrap_or("?").trim()
}

fn cpuinfo() {
    let v = vendor();
    let (eax, ebx, ecx, edx) = cpuid(1, 0);
    let stepping = eax & 0xF;
    let mut model = (eax >> 4) & 0xF;
    let mut family = (eax >> 8) & 0xF;
    if family == 0xF {
        family += (eax >> 20) & 0xFF;
    }
    if family >= 6 {
        model |= ((eax >> 16) & 0xF) << 4;
    }
    crate::kprintln!("cpuinfo: vendor {} (x86-64 PC)", ascii(&v));
    let (max_ext, _, _, _) = cpuid(0x8000_0000, 0);
    if max_ext >= 0x8000_0004 {
        let mut brand = [0u8; 48];
        for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let (a, b, c, d) = cpuid(leaf, 0);
            for (j, r) in [a, b, c, d].iter().enumerate() {
                brand[i * 16 + j * 4..i * 16 + j * 4 + 4].copy_from_slice(&r.to_le_bytes());
            }
        }
        crate::kprintln!("cpuinfo: model name '{}'", ascii(&brand));
    }
    crate::kprintln!("cpuinfo: family 0x{:x} model 0x{:x} stepping 0x{:x}", family, model, stepping);
    crate::kprintln!("cpuinfo: core (APIC id) {}  ring 0", ebx >> 24);
    crate::cpu::side_channel_line("cpuinfo: ");
    crate::kprint!("cpuinfo: features");
    for (on, name) in [
        (edx & (1 << 4) != 0, "tsc"),
        (edx & (1 << 9) != 0, "apic"),
        (edx & (1 << 26) != 0, "sse2"),
        (ecx & (1 << 21) != 0, "x2apic"),
        (ecx & (1 << 30) != 0, "rdrand"),
        (ecx & (1 << 25) != 0, "aes"),
    ] {
        if on {
            crate::kprint!(" {}", name);
        }
    }
    crate::kprintln!();
}

/// `rtcinfo`, continued: how the CMOS clock is decoded, and the firmware's own clock
/// (UEFI GetTime) beside it, so a clock that looks wrong on a real PC can be traced to the
/// chip's mode, the time zone the firmware keeps, or this kernel's read.
fn rtc_compare() {
    let sb = crate::cmos::status_b();
    let Some(c) = crate::cmos::civil() else { return };
    crate::kprintln!(
        "rtcinfo: mode {}, {}-hour; raw hour 0x{:02x} minute 0x{:02x} second 0x{:02x}, century 0x{:02x}",
        if sb & 0x04 == 0 { "BCD" } else { "binary" },
        if sb & 0x02 == 0 { 12 } else { 24 },
        c.raw[0], c.raw[1], c.raw[2], c.raw[3]
    );
    crate::kprintln!(
        "rtcinfo: CMOS {:04}-{:02}-{:02} {:02}:{:02}:{:02} (this kernel takes it as UTC)",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    );
    let cmos = crate::cmos::civil_epoch(c.year, c.month, c.day, c.hour, c.minute, c.second) as i64;
    match crate::uefi::get_time() {
        Ok(t) => {
            crate::kprint!(
                "rtcinfo: firmware {:04}-{:02}-{:02} {:02}:{:02}:{:02}, zone ",
                t.year, t.month, t.day, t.hour, t.minute, t.second
            );
            if t.time_zone == 2047 {
                crate::kprint!("unspecified (local time)");
            } else {
                crate::kprint!("{} min", t.time_zone);
            }
            crate::kprintln!(
                ", daylight 0x{:02x} (saving {})",
                t.daylight,
                if t.daylight & 2 != 0 { "in effect" } else { "not in effect" }
            );
            let fw = crate::cmos::civil_epoch(
                t.year as i64, t.month as i64, t.day as i64,
                t.hour as u64, t.minute as u64, t.second as u64,
            ) as i64;
            crate::kprintln!("rtcinfo: CMOS minus firmware: {} s", cmos - fw);
        }
        Err(st) => crate::kprintln!("rtcinfo: firmware clock not readable (status 0x{:x})", st),
    }
}

fn date() {
    let secs = crate::cmos::epoch();
    // Civil UTC from epoch seconds: the same days->civil algorithm as shell.rs's
    // `epoch_to_utc` (private there), so both kernels print identical dates.
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (hh, mm, ss) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    crate::kprintln!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC  (epoch {})",
        y, mo, d, hh, mm, ss, secs
    );
}

fn not_here(cmd: &str, what: &str) {
    crate::kprintln!("{}: {} is not present on this PC (x86-64); see 'cpuinfo'", cmd, what);
}

/// Answer `line` on the PC if its ARM form needs ARM-only hardware. Returns true when it
/// was answered here (exec then returns), false to let the shared shell run it.
pub fn intercept(line: &str) -> bool {
    let line = line.trim();
    let (cmd, _rest) = match line.find(' ') {
        Some(i) => (&line[..i], line[i + 1..].trim()),
        None => (line, ""),
    };
    match cmd {
        "date" => date(),
        "lsahci" => crate::ahci::list(),
        "lside" => crate::ide::list(),
        "lsnvme" => crate::nvme::list(),
        // reset the NVMe controller by hand (the path a command with no answer takes), then read block 0
        "nvmereset" => crate::nvme::reset_cmd(),
        // NVMe queue test switches: an odd-block read into a buffer at a page offset (PRP list), or a lost completion
        "nvmetest" => crate::nvme::test_cmd(_rest),
        // reset a USB controller by hand and find its devices again; `xhcireset fault` tests the automatic path
        "xhcireset" => crate::xhci::reset_cmd(_rest),
        "lsparts" => crate::gpt::list(0),
        // the firmware's boot entries as read at power-on (nothing is changed)
        "bootentries" => crate::bootent::list(),
        // the firmware that started AfriSovera: vendor, UEFI version, Secure Boot (nothing is changed)
        "fwinfo" => crate::fwinfo::show(),
        // F8: where the PC's stack is (the firmware's, so far) and how deep it has been used (paint high-water)
        "stack" => match _rest {
            "guards" => {
                crate::stackinfo::check_guards();
            }
            "overflow-test" => crate::stackinfo::overflow_test(),
            _ => crate::stackinfo::report(),
        },
        // the PC's network chips, Wi-Fi named with the driver it needs; or one chip by its id (nothing is changed)
        "wifi" => {
            if _rest.is_empty() {
                crate::wifi::show()
            } else if _rest == "selftest" {
                // the Wi-Fi crypto known-answer tests (W1): published vectors only, nothing sent or changed
                crate::wifi::selftest()
            } else if _rest == "scan" {
                // W4b: the networks in range, strongest first
                crate::wifinet::scan()
            } else if let Some(name) = _rest.strip_prefix("connect") {
                // W4b: join; a passphrase is asked for at the local keyboard or serial line only, never shown
                crate::wifinet::connect(name.trim())
            } else if _rest == "status" {
                crate::wifinet::status()
            } else if _rest == "disconnect" {
                crate::wifinet::disconnect()
            } else if _rest == "up" {
                // W5: the Intel 7265 / 3165 powered up, its firmware loaded to ALIVE, its NVM read (polled)
                crate::iwm::up()
            } else if _rest == "down" {
                crate::iwm::down()
            } else if _rest == "diag" {
                crate::iwm::diag()
            } else {
                crate::wifi::lookup(_rest)
            }
        }
        // the laptop screen's backlight as the Intel graphics chip's PWM has it; `backlight selftest` or `backlight set <10..100>`
        "backlight" => {
            if _rest == "selftest" {
                crate::backlight::selftest()
            } else if let Some(arg) = _rest.strip_prefix("set") {
                if arg.is_empty() || arg.starts_with(' ') {
                    crate::backlight::set(arg.trim())
                } else {
                    crate::backlight::show()
                }
            } else {
                crate::backlight::show()
            }
        }
        // Skylake Gen9 Intel graphics Stage G1 read-only telemetry and self-test
        "gfx" => crate::intel_gfx::command(_rest),
        // sensors S1: the GPS on a USB serial cable, if one has spoken (reads only; the position on the screen only)
        "sensors" => crate::gps::command(_rest),
        // every PCI, USB and ACPI device, each marked driven, class, missing or none needed; or one by its id (reads only)
        "hwscan" => crate::hwscan::command(_rest),
        // process memory for ring 3 (AFR-0001 7.6, Dira M3 S1): the vmo program's checks, frames back, pc-perf's times
        "vmotest" => crate::proc::vmo_test(),
        // Wave 14A W14-2 Zero-Lag ZL-1 / ZL-3 / ZL-4 audit (test rig only)
        "zerolagtest" => crate::proc::zerolag_test(_rest),
        // a ring-3 sleep of 1000 ms and the longest gap between timer ticks meanwhile (suite pc-sleep-masked)
        "sleepgap" => crate::process::run_sleep_gap(),
        // gap G2 on the PC: a ring-3 program hands every pointer-taking call kernel and bad addresses (suite pc-userptr)
        "uptrtest" => crate::proc::uptr_test(),
        // call 79 clock_monotonic for ring 3 (CLOCK_PLAN; suite pc-rt79): never backwards, whole microseconds
        "rt79test" => crate::proc::rt79_test(),
        // C2 step 0 (suite pc-c2): the helpers phys_of, virt_of and mmio::map; c2probe stops the kernel (test rig only)
        "c2check" => crate::mem::check(),
        "c2probe" => crate::mem::probe(),
        // C2 step 1 (pc-c2 boot 4, test rig only): dma_of handed a stack address from a driver-side file. The stop must
        // name THIS file and line (dma_of's #[track_caller]), never mem.rs (the architect's NIC verdict, 22 Nov 2026)
        "c2probedma" => {
            if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
                crate::kprintln!("[mem] c2probedma refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may stop the kernel");
            } else {
                let local = [0u8; 32];
                let a = crate::mem::dma_of(local.as_ptr(), 32);
                crate::kprintln!("[mem] c2probedma: dma_of gave {:#x} for a stack address: NOT STOPPED", a);
            }
        }
        // G2 part 3: the kernel reads a ring-3 page outside the door; SMAP must stop it (test rig only, halts)
        "smapprobe" => crate::proc::smap_probe(),
        // G2 part 3: a program sets RFLAGS.AC, then asks for a raw read; SMAP must still stop it (test rig only, halts)
        "actest" => crate::proc::ac_test(),
        // the cell window for ring 3 (AFR-0001 7.6 S2): the test rig only (fw_cfg opt/afrisovera/test-grants)
        "celltest3" => crate::proc::cell_test(),
        "nettest3" => crate::proc::net_test(),
        "afrihostseed" => crate::proc::afrihost_seed(_rest.trim()),
        "afrihost" => crate::proc::afrihost_run(_rest.trim()),
        "afrimailseed" => crate::proc::afrimail_seed(_rest.trim()),
        "afrimail" => crate::proc::afrimail_run(_rest.trim()),
        "afrisync" => crate::proc::afrisync_run(_rest.trim()),
        "afriai" => crate::proc::afriai_run(_rest.trim()),
        "afrirelay" | "afriingress" => {
            let arg = _rest.trim();
            if arg == "seed" {
                crate::proc::afriingress_seed();
            } else {
                crate::proc::afrirelay_run(arg);
            }
        }
        "africloud" => crate::proc::africloud_run(_rest.trim()),
        "afriadmin" => crate::afriadmin::cmd(_rest.trim()),
        "afriwall" => {
            let trimmed = _rest.trim();
            let (sub, args) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
            match sub {
                "" | "status" => crate::virtio::afriwall_status(),
                "enable" => {
                    let _ = crate::virtio::afriwall_enable();
                }
                "disable" => crate::virtio::afriwall_disable(),
                "rotate" => {
                    let _ = crate::virtio::afriwall_rotate_key();
                }
                "rule" => {
                    let _ = crate::virtio::afriwall_set_rule(args.trim());
                }
                "dnat" => {
                    let _ = crate::virtio::afriwall_dnat_cmd(args.trim());
                }
                "selftest" => {
                    let _ = crate::virtio::afriwall_selftest();
                }
                "egresstest" => crate::proc::afriwall_egress_test(),
                _ => crate::kprintln!("afriwall: usage: afriwall status|enable|disable|rotate|rule <...>|dnat <...>|selftest|egresstest"),
            }
        }
        "afrinet" => {
            let trimmed = _rest.trim();
            let (sub, args) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
            match sub {
                "" | "status" | "nic" => crate::virtio::afrinet_status(),
                "zone" => crate::virtio::afrinet_set_zone(args.trim()),
                "ip" => crate::virtio::afrinet_set_ip(args.trim()),
                "forward" => match args.trim() {
                    "on" | "1" | "enable" => crate::virtio::afrinet_forward(true),
                    "off" | "0" | "disable" => crate::virtio::afrinet_forward(false),
                    _ => crate::kprintln!("usage: afrinet forward on|off"),
                },
                "pump" => {
                    let ms = args.trim().parse::<u64>().unwrap_or(500);
                    crate::virtio::afrinet_pump_ms(ms);
                }
                "sqm" => {
                    let sargs = args.trim();
                    let (ssub, srest) = sargs.split_once(' ').unwrap_or((sargs, ""));
                    match ssub {
                        "" | "status" => crate::virtio::afrisqm_status(),
                        "enable" => {
                            let mut w = srest.split_whitespace();
                            let flows = w.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(64);
                            let cap = w.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(1024);
                            let _ = crate::virtio::afrisqm_enable(flows, cap);
                        }
                        "disable" => crate::virtio::afrisqm_disable(),
                        "sattest" => {
                            let _ = crate::virtio::afrisqm_saturation_test();
                        }
                        _ => crate::kprintln!("usage: afrinet sqm status|enable [flows cap]|disable|sattest"),
                    }
                }
                "selftest" => {
                    let _ = crate::virtio::afrinet_selftest();
                }
                "demuxtest" => {
                    let _ = crate::virtio::afrinet_concurrent_demux_test(args.trim());
                }
                "hosttest" => crate::proc::afrinet_concurrent_host_test(args.trim()),
                _ => crate::kprintln!(
                    "afrinet: usage: afrinet status|zone <ethN wan|lan|dmz>|ip <ethN ip mask [gw]>|forward on|off|pump [ms]|sqm <subcmd>|selftest|demuxtest|hosttest"
                ),
            }
        }
        "afrilink" => crate::virtio::afrilink_cmd(_rest.trim()),
        "afrispot" => crate::virtio::afrispot_cmd(_rest.trim()),
        "rt3test" => crate::proc::rt_test(),
        "texttest3" => crate::proc::text_test(),
        // Daraja, foreign processes (AFR-0001 7.7): `daraja selftest` checks the hook (nothing is changed). Every
        // other `daraja` line is the shared shell's Android permission bridge, unchanged.
        "daraja" if _rest == "selftest" => crate::foreign::selftest(),
        // the forwarded call's cost beside two native floors (COMPAT_STAGE0_PLAN 17; pc-perf reads the line)
        "daraja" if _rest == "bench" => crate::foreign::bench(),
        // Daraja stage 0 step 3: a Linux test program through the bridge (test images with compat0; pc-compat0)
        "linux" => crate::foreign::linux_command(_rest),
        // Daraja stage W0: a Windows PE32+ test program through daraja-win (test images with win0; pc-win0)
        "win" => crate::foreign::windows_command(_rest),
        // Daraja stage M1: a macOS Mach-O CLI test program through daraja-mac (test images with mac0; pc-mac1)
        "mac" => crate::foreign::mac_command(_rest),
        // a CDC-NCM adapter's block counters; `usbnettest ncm`: the NCM block parser's selftest (reads only)
        "usbnettest" => crate::xhci::ncm_command(_rest),
        // where AfriSovera's boot file and boot entry would go next to Windows (reads only)
        "bootplan" => crate::esp::plan(),
        // device firmware files: each listed file, there and right or why not; `firmware test`: the loader's cases
        // (reads only)
        "firmware" => crate::fwdb::command(_rest),
        // a USB webcam: `camera` lists it, `camera on|off` (local keyboard or serial only), `camera stats|test`
        "camera" => crate::uvc::command(_rest),
        // Bluetooth slice 1: the controller, and a scan the owner types (bt.rs)
        "bt" => crate::bt::command(_rest),
        // the boot file copied into the EFI partition Windows starts from, on the owner's code (no boot entry yet); and out again
        "bootcopy" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (None, _, _, _) => crate::esp::copy(None),
                (Some("yes"), Some(c), None, _) => crate::esp::copy(Some(c)),
                (Some("remove"), None, _, _) => crate::esp::remove(None),
                (Some("remove"), Some("yes"), Some(c), None) => crate::esp::remove(Some(c)),
                _ => crate::kprintln!("bootcopy: type bootcopy (or bootcopy remove): it shows what would change and the code; nothing is written without the code"),
            }
        }
        // AfriSovera's own firmware boot entry (Boot#### at the END of BootOrder), on the owner's code; and out again
        "bootentry" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (None, _, _, _) => crate::bootent::add(None),
                (Some("yes"), Some(c), None, _) => crate::bootent::add(Some(c)),
                (Some("remove"), None, _, _) => crate::bootent::remove(None),
                (Some("remove"), Some("yes"), Some(c), None) => crate::bootent::remove(Some(c)),
                _ => crate::kprintln!("bootentry: type bootentry (or bootentry remove): it shows what would change and the code; nothing is written without the code"),
            }
        }
        // AfriSovera started ONCE at the next restart from its own entry (BootNext), on the owner's code
        "bootnext" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next()) {
                (None, _, _) => crate::bootent::next(None),
                (Some("yes"), Some(c), None) => crate::bootent::next(Some(c)),
                _ => crate::kprintln!("bootnext: type bootnext: it shows what would change and the code; nothing is written without the code"),
            }
        }
        // the update file update.afu on a USB stick, checked whole: signature, machine, version, boot file (reads only)
        "updatecheck" => crate::update::command(),
        "updatetry" | "updatekeep" | "updateback" => {
            let mut w = _rest.split_whitespace();
            let given = match (w.next(), w.next(), w.next()) {
                (None, _, _) => Some(None),
                (Some("yes"), Some(c), None) => Some(Some(c)),
                _ => None,
            };
            match (cmd, given) {
                ("updatetry", Some(g)) => crate::trial::try_(g),
                ("updatekeep", Some(g)) => crate::trial::keep_cmd(g),
                ("updateback", Some(g)) => crate::trial::back(g),
                _ => crate::kprintln!("{}: use  {}  (it asks for the owner's code)", cmd, cmd),
            }
        }
        "updatesetting" => crate::trial::setting(_rest.trim()),
        "updatestage" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (None, _, _, _) => crate::update::stage(None),
                (Some("yes"), Some(c), None, _) => crate::update::stage(Some(c)),
                (Some("remove"), None, _, _) => crate::update::unstage(None),
                (Some("remove"), Some("yes"), Some(c), None) => crate::update::unstage(Some(c)),
                _ => crate::kprintln!("updatestage: use  updatestage  or  updatestage remove  (each asks for the owner's code)"),
            }
        }
        "installplan" => match if _rest.is_empty() { Ok(1024) } else { _rest.parse::<u64>() } {
            // where AfriSovera's own partition would go on each internal disk (reads only)
            Ok(m) if (1..=1 << 20).contains(&m) => crate::gpt::list(m),
            _ => crate::kprintln!("installplan: give the size in MiB, 1 to 1048576 (default 1024), e.g. installplan 8192"),
        },
        // the partition tables copied to a USB stick (the internal disks only read), then compared
        "tablebackup" => match _rest {
            "" => crate::gpt::backup(false),
            "new" => crate::gpt::backup(true),
            _ => crate::kprintln!("tablebackup: type tablebackup (or tablebackup new to replace a copy taken before a change)"),
        },
        // the way back: the saved table written onto its disk again, on the owner's code
        "tablerestore" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (Some(d), None, None, None) => crate::gpt::restore(d, None),
                (Some(d), Some("yes"), Some(c), None) => crate::gpt::restore(d, Some(c)),
                _ => crate::kprintln!("tablerestore: say the disk, e.g. tablerestore nvme (it shows what would change and the code; nothing is written without the code)"),
            }
        }
        "tablecheck" => crate::gpt::check(),
        // the one command that writes an internal disk: AfriSovera's partition, on the owner's code
        "installpart" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next().and_then(|m| m.parse::<u64>().ok()), w.next(), w.next(), w.next()) {
                (Some(d), Some(m), None, None, None) if (1..=1 << 20).contains(&m) => crate::gpt::install(d, m, None),
                (Some(d), Some(m), Some("yes"), Some(c), None) if (1..=1 << 20).contains(&m) => crate::gpt::install(d, m, Some(c)),
                _ => crate::kprintln!("installpart: say the disk and the size in MiB, e.g. installpart nvme 8192 (it shows the plan and the code; nothing is written without the code)"),
            }
        }
        // a whole internal disk given to AfriSovera (a spare PC): boots with no USB stick
        "installdisk" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (Some(d), None, None, None) => crate::gpt::install_disk(d, None),
                (Some(d), Some("yes"), Some(c), None) => crate::gpt::install_disk(d, Some(c)),
                _ => crate::kprintln!("installdisk: say the disk, e.g. installdisk nvme (it shows what is on it and the code; nothing is written without the code; EVERYTHING on it is erased)"),
            }
        }
        // AfriSovera's partition formatted for the shell's files, on the owner's code
        "formatpart" => {
            let mut w = _rest.split_whitespace();
            match (w.next(), w.next(), w.next(), w.next()) {
                (Some(d), None, None, None) => crate::gpt::format(d, None),
                (Some(d), Some("yes"), Some(c), None) => crate::gpt::format(d, Some(c)),
                _ => crate::kprintln!("formatpart: say the disk, e.g. formatpart nvme (it shows the partition and the code; nothing is written without the code)"),
            }
        }
        // this PC's details sent ONCE to the owner's main PC (tools/report-receiver.py); one-way
        "report" => crate::report::command(_rest),
        // the same report pushed to the team's main PC, once or every few minutes, on screen; never a listener
        // (DIAG_REMOTE_PLAN.md, architect's verdict 21 Nov 2026)
        "diag" => crate::report::diag(_rest),
        // switching off and restarting (14 Nov 2026, the owner's HP): the friendly names too, and the files saved
        // first, as the power button does
        "shutdown" | "poweroff" => {
            crate::acpi::save_files("shutdown");
            crate::psci::poweroff();
        }
        "restart" | "reboot" => {
            crate::acpi::save_files("restart");
            crate::psci::reboot();
        }
        "lse1000" => crate::e1000::list(),
        "lsrtl" if _rest == "selftest" => {
            let _ = crate::rtl8169::selftest();
        }
        "lsrtl" => crate::rtl8169::list(),
        "lsusb" if _rest == "late" => crate::xhci::late_check(),
        "lsusb" if _rest == "late0" => crate::xhci::late0_check(),
        "lsusb" if _rest == "stall0" => crate::xhci::stall0_check(),
        "lsusb" if _rest == "stallhub" => crate::xhci::stallhub_check(),
        // the stick's gathered writes, then SYNCHRONIZE CACHE when it caches (AFR-0011 V2's msc_sync)
        "lsusb" if _rest == "sync" => crate::xhci::sync_cmd(),
        "lsusb" if _rest == "serialtest" => crate::xhci::serial_selftest(),
        "lsusb" => crate::xhci::list(),
        "lsps2" if _rest == "late" => crate::ps2::late_check(),
        "lsps2" if _rest == "cfg" => crate::ps2::cfg_check(),
        "lsps2" => crate::ps2::list(),
        "lsi2c" => crate::i2c_hid::command(_rest),
        "accel" => crate::ps2::accel_cmd(_rest),
        "usbaddr" => crate::xhci::addr_cmd(_rest),
        // the firmware's DSDT, SSDTs and FACP to the boot stick (AML rung C2; never MSDM or any other table)
        "acpisave" => crate::hwscan::acpi_save(),
        // F7 (HP ENVY field report): `help <word>` / `help <page>` show part of the shared list,
        // plain `help` ends with how to; the shared `help` prints it (helpview.rs filters)
        "help" => {
            crate::helpview::start(_rest);
            return false;
        }
        "history" => crate::uart::history_list(),
        "scrollback" => crate::conback::info(),
        "lshda" if _rest == "late" => crate::hda::late_check(),
        "lshda" => crate::hda::list(),
        // the PC's own microphone (HD Audio input): record up to 3 s, then play it back
        "mic" if crate::nia::sound_busy("mic") => {} // an app's sound stream owns the device (N-A1a)
        "mic" => crate::hda::mic_cmd(_rest),
        "lssd" => crate::sdhci::list(),
        "rtsx" => crate::rtsx::command(_rest),
        // sound through the PC's own HD Audio chip when there is no virtio-sound device
        // ... or through a USB headset or speaker, preferred when one is plugged in
        "audio" if _rest == "tone" && crate::nia::sound_busy("audio") => {} // an app owns the device (N-A1a)
        "audio" if !crate::virtio_core::sound_present() && crate::xhci::audio_present() => crate::xhci::audio_cmd(_rest),
        "audio" if !crate::virtio_core::sound_present() && crate::hda::present() => crate::hda::audio(_rest),
        "screeninfo" => crate::screen::info(),
        // F9b (HP ENVY field report): how the 640x480 console fills a bigger screen
        "screen" => crate::screen::command(_rest),
        "acpiinfo" => crate::acpi::info(),
        "claimdisk" => {
            // a blank internal disk is only ever used when the owner says so
            let ok = match _rest {
                "nvme" => crate::nvme::claim(),
                "sata" => crate::ahci::claim(),
                "ide" => crate::ide::claim(),
                "sd" => crate::sdhci::claim() || crate::rtsx::claim(),
                "emmc" => crate::sdhci::claim(),
                _ => {
                    crate::kprintln!("claimdisk: say which: claimdisk nvme, claimdisk sata, claimdisk ide, claimdisk sd or claimdisk emmc (only a BLANK disk can be claimed)");
                    return true;
                }
            };
            if ok {
                crate::kprintln!("claimdisk: the blank {} disk now holds AfriSovera's files", _rest);
                crate::vfs::sync_to_disk();
            } else {
                crate::kprintln!("claimdisk: no blank {} disk to claim (disks holding data are never touched)", _rest);
            }
        }
        "wmlist" => {
            let mut n = 0;
            for id in 0..4 {
                if let Some((x, y, w, h)) = crate::tonga::win_pos(id) {
                    crate::kprintln!("wm: window {} at {},{} size {}x{}", id, x, y, w, h);
                    n += 1;
                }
            }
            let z = crate::tonga::win_order();
            crate::kprintln!("wm: {} window(s){}, front to back {:?}", n, if crate::screen::wm_view() { ", on screen" } else { "" }, [z[3], z[2], z[1], z[0]]);
        }
        "gui" => {
            crate::screen::set_desktop(true); // its dock answers mouse clicks
            return false; // the shared `gui` draws it
        }
        // F8 (HP ENVY field report): `desk` alone opens the desktop, as `gui` does; its state
        // moved to `desk status`. PC only, so the shared shell.rs (and the ARM image) is unchanged.
        "desk" if _rest.is_empty() => {
            crate::screen::set_desktop(true); // its dock answers mouse clicks
            crate::framebuffer::set_console(false);
            crate::desk::show();
            crate::kprintln!("[desk] desktop opened; type 'desk status' for its state, 'clear' to return to console");
        }
        "desk" if _rest == "status" => crate::desk::command("list"),
        "desk" => {
            // `desk open files` etc. also bring the desktop up (shared code); let its dock take clicks too
            if !crate::desk::shown() && _rest != "list" {
                crate::screen::set_desktop(true);
            }
            return false;
        }
        "clear" => {
            crate::screen::set_wm_view(false);
            crate::screen::set_desktop(false);
            return false; // the shared `clear` still runs
        }
        // ADR 0008 step 1 (PC only, diagnostics): `rng sources` and `rng jitter dump <n>`. Plain `rng` and
        // `rng secret` still run the shared code.
        "rng" if _rest == "sources" => crate::rng::cmd_sources(),
        // F3 step 3: `rng secret <n>` prints ok or refused and the counters, never a byte (bare `rng secret` is shared and prints none).
        "rng" if _rest.starts_with("secret ") => match _rest[7..].trim().parse::<usize>() {
            Ok(n) if (1..=64).contains(&n) => crate::rng::cmd_secret(n),
            _ => crate::kprintln!("rng secret: type rng secret <n>, n from 1 to 64 (e.g. rng secret 32)"),
        },
        "rng" if _rest.starts_with("jitter") => {
            let mut w = _rest.split_whitespace().skip(1);
            match (w.next(), w.next().map(|s| s.parse::<u64>()), w.next()) {
                (Some("dump"), Some(Ok(n)), None) if (1..=100_000_000).contains(&n) => crate::rng::cmd_jitter_dump(n),
                _ => crate::kprintln!("rng jitter: type rng jitter dump <n>, n from 1 to 100000000 (e.g. rng jitter dump 1000000)"),
            }
        }
        "cpuinfo" => cpuinfo(),
        // the battery, AC adapter, lid and embedded controller the firmware describes, read only; `battery selftest`
        "battery" => crate::battery::cmd(_rest),
        "rtcinfo" => {
            crate::kprintln!("rtcinfo: CMOS RTC (MC146818) @ I/O port 0x70");
            crate::kprintln!("rtcinfo: present {}  status-B 0x{:02x}", crate::cmos::present(), crate::cmos::status_b());
            crate::kprintln!("rtcinfo: epoch seconds = {}", crate::cmos::epoch());
            rtc_compare();
        }
        "uartinfo" | "uartflags" => {
            // SAFETY: reads of COM1's line-status / interrupt-id / line-control registers.
            let (lsr, iir, lcr) = unsafe { (inb(0x3FD), inb(0x3FA), inb(0x3FB)) };
            crate::kprintln!("{}: 16550 @ I/O port 0x3f8 (COM1), polled", cmd);
            crate::kprintln!(
                "{}: LSR 0x{:02x} (data-ready {} THR-empty {} overrun {})  IIR 0x{:02x} (FIFO {})  LCR 0x{:02x}",
                cmd, lsr, lsr & 1, (lsr >> 5) & 1, (lsr >> 1) & 1, iir,
                if iir & 0xC0 == 0xC0 { "on" } else { "off" }, lcr
            );
        }
        "gicinfo" | "giccinfo" | "gicid" => {
            // SAFETY: IA32_APIC_BASE is architectural on every x86-64 CPU.
            let base = unsafe { rdmsr(0x1B) };
            crate::kprintln!("{}: no GIC on a PC; interrupts go through the local APIC", cmd);
            crate::kprintln!(
                "{}: local APIC base 0x{:x}, {} mode, globally {}",
                cmd,
                base & 0xF_FFFF_F000,
                if base & (1 << 10) != 0 { "x2APIC" } else { "xAPIC" },
                if base & (1 << 11) != 0 { "enabled" } else { "disabled" }
            );
        }
        "fwcfg" => {
            let mut sig = [0u8; 4];
            if !crate::qemu::fw_cfg_read(0x0000, &mut sig) {
                crate::kprintln!("fwcfg: no fw_cfg device on this PC (not running under QEMU)");
                return true;
            }
            let mut id = [0u8; 4];
            crate::qemu::fw_cfg_read(0x0001, &mut id);
            let mut nb = [0u8; 4];
            crate::qemu::fw_cfg_read(0x0019, &mut nb);
            crate::kprintln!("fwcfg: signature = {}", core::str::from_utf8(&sig).unwrap_or("?"));
            crate::kprintln!("fwcfg: id = 0x{:08x}", u32::from_le_bytes(id));
            crate::kprintln!("fwcfg: file count = {}", u32::from_be_bytes(nb));
        }
        "smpinfo" => {
            crate::kprintln!("smpinfo: cores online = {}", crate::cores_online());
            crate::kprintln!("smpinfo: the PC kernel runs on the boot processor only (application processors not started yet)");
        }
        "ttbr" => {
            crate::kprintln!("ttbr: no TTBR0/TTBR1 on x86-64; the page-table root is CR3 = 0x{:x}", cr(3));
        }
        "vbar" => {
            let (base, limit) = idtr();
            crate::kprintln!("vbar: no VBAR_EL1 on x86-64; the vector table is the IDT at 0x{:x} (limit 0x{:x})", base, limit);
        }
        "mmuinfo" => {
            let c0 = cr(0);
            crate::kprintln!(
                "mmuinfo: x86-64 CR0 = 0x{:x} (PG paging {}, WP write-protect {}, PE protected mode {})",
                c0, (c0 >> 31) & 1, (c0 >> 16) & 1, c0 & 1
            );
        }
        "tcrinfo" | "cpacr" => {
            // SAFETY: IA32_EFER is architectural on x86-64.
            let efer = unsafe { rdmsr(0xC000_0080) };
            let c4 = cr(4);
            crate::kprintln!(
                "{}: no AArch64 {} on x86-64; CR4 = 0x{:x} (PAE {}, OSFXSR {}), EFER = 0x{:x} (LME {}, NXE {})",
                cmd, if cmd == "cpacr" { "CPACR_EL1" } else { "TCR_EL1" },
                c4, (c4 >> 5) & 1, (c4 >> 9) & 1, efer, (efer >> 8) & 1, (efer >> 11) & 1
            );
        }
        "mairinfo" => {
            // SAFETY: IA32_PAT is architectural on x86-64.
            let pat = unsafe { rdmsr(0x277) };
            crate::kprintln!("mairinfo: no MAIR_EL1 on x86-64; the memory-type table is IA32_PAT = 0x{:016x}", pat);
        }
        "dczinfo" => not_here(cmd, "DCZID_EL0 (AArch64 cache-zero register)"),
        "cacheinfo" | "clidr" | "ccsidr" => not_here(cmd, "AArch64 cache ID registers (CTR/CLIDR/CCSIDR)"),
        "dfr" | "pfr" | "mmfr" | "mmfr1" | "isar" | "isar1" => {
            not_here(cmd, "AArch64 ID_AA64* feature register")
        }
        "pmcr" => not_here(cmd, "PMCR_EL0 (AArch64 performance monitors)"),
        "record" => crate::afrirec::cmd(_rest),
        "picha" => crate::picha::cmd(_rest),
        "hotspot" => crate::virtio::hotspot_cmd(_rest),
        "vpn" => crate::afrivpn::cmd(_rest),
        "privacy" => crate::afrivpn::privacy_cmd(_rest),
        "afrifind" => crate::afrifind::cmd(_rest),
        "smp" => crate::smp::cmd(_rest),
        "watchdog" => crate::proc::watchdog_cmd(_rest),
        "smpstress" => crate::proc::smp_stress_cmd(),
        "watchdogtest" => crate::proc::watchdog_test_cmd(),
        _ => return false,
    }
    true
}
