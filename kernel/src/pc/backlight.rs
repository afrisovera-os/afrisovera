//! `backlight` (PC track step 3, 14 Nov 2026; Stage G1 bounded write, 26 Nov 2026): how bright the
//! laptop's own screen is, as the Intel graphics chip's PWM has it.
//!
//! Written strictly from Intel Open Source HD Graphics Programmer's Reference Manuals (Skylake Gen9
//! PRM Vol 2c `BLC_PWM_PCH_CTL1`/`CTL2`, plus Lynx Point through Tiger Point PCH datasheets).
//! - `backlight`: read-only report of the firmware's PWM configuration.
//! - `backlight set <10..100>`: bounded duty update when `CTL1 bit 31 == 1` (firmware PWM active),
//!   valid `period > 0` and `duty <= period`, handling inverted polarity (`CTL1 bit 29 == 1`) and
//!   refusing `< 10%` so software can never black out the panel.
//! - `backlight selftest`: pure decoding checks without touching hardware.

use crate::intel_gfx_proto::{
    decode_pwm, plan_pwm_write, pwm_layout, pwm_percent, Layout, PwmWriteError,
    BLC_PWM_PCH_CTL1 as CTL1, BLC_PWM_PCH_CTL2 as CTL2, BLC_PWM_PCH_DUTY as DUTY,
};
use crate::{mmio, pci};
use core::ptr::{read_volatile, write_volatile};

#[inline]
unsafe fn rd32(base: u64, off: u64) -> u32 {
    read_volatile((base + off) as *const u32) // c2: an mmio::map address (virtual)
}

#[inline]
unsafe fn wr32(base: u64, off: u64, v: u32) {
    write_volatile((base + off) as *mut u32, v) // c2: an mmio::map address (virtual)
}

/// The first display controller (PCI class 0x03) on the first buses: (bus, dev, fn, id).
fn display() -> Option<(u8, u8, u8, u32)> {
    let mut idv = 0;
    let at = pci::find_by(8, |b, d, f, id| {
        idv = id;
        pci::cfg_read32(b, d, f, 8) >> 24 == 0x03
    })?;
    Some((at.0, at.1, at.2, idv))
}

fn pch_device_id() -> u16 {
    let pch = pci::cfg_read32(0, 0x1F, 0, 0);
    if pch & 0xFFFF == 0x8086 { (pch >> 16) as u16 } else { 0 }
}

fn map_blc_regs() -> Result<u64, &'static str> {
    let bar = pci::bar_mem(0, 2, 0, 0);
    let Some(pa) = (bar != 0).then(|| bar.checked_add(CTL1)).flatten() else {
        return Err("the chip has no usable register BAR");
    };
    let Some(virt) = mmio::map(pa, 0x10, mmio::Kind::Uncached, "intel-blc") else {
        return Err("the chip has no usable register BAR");
    };
    Ok(virt as u64) // c2: an mmio::map address (virtual)
}

/// `backlight`: the Intel graphics backlight PWM, read only.
pub fn show() {
    crate::kprintln!("backlight: the screen's backlight as the graphics chip has it (read only, nothing is changed)");
    let id = pci::cfg_read32(0, 2, 0, 0);
    let class = pci::cfg_read32(0, 2, 0, 8) >> 24;
    if id & 0xFFFF != 0x8086 || class != 0x03 {
        match display() {
            Some((b, d, f, did)) => crate::kprintln!(
                "backlight: no Intel graphics at 00:02.0; the display here is {:04x}:{:04x} at {:02x}:{:02x}.{}; only Intel graphics backlights are read so far",
                did & 0xFFFF,
                did >> 16,
                b,
                d,
                f
            ),
            None => crate::kprintln!("backlight: no display controller on PCI; nothing to read"),
        }
        return;
    }
    let pch_dev = pch_device_id();
    let fam = pwm_layout(pch_dev);
    crate::kprintln!(
        "backlight: Intel graphics 8086:{:04x} at 00:02.0; chipset 8086:{:04x} ({})",
        id >> 16,
        pch_dev,
        fam.map(|(_, n)| n).unwrap_or("not in AfriSovera's list")
    );
    if pci::cfg_read32(0, 2, 0, 4) & 0x2 == 0 {
        crate::kprintln!("backlight: the chip's registers are switched off (PCI memory decoding off); not read");
        return;
    }
    let base = match map_blc_regs() {
        Ok(b) => b,
        Err(why) => {
            crate::kprintln!("backlight: {}; not read", why);
            return;
        }
    };
    // SAFETY: three aligned dword reads inside BAR0, mapped uncached via mmio::map; reads change nothing.
    let (c1, c2, d) = unsafe { (rd32(base, 0), rd32(base, CTL2 - CTL1), rd32(base, DUTY - CTL1)) };
    let Some((l, _)) = fam else {
        crate::kprintln!(
            "backlight: raw registers C8250={:08x} C8254={:08x} C8258={:08x}; not decoded for this chipset, tell us its id",
            c1,
            c2,
            d
        );
        return;
    };
    let (on, inv, duty, period) = decode_pwm(l, c1, c2, d);
    if !on {
        crate::kprintln!(
            "backlight: PWM off; this panel's brightness is set another way (the panel's own DisplayPort control or the firmware), not read yet"
        );
        return;
    }
    match pwm_percent(inv, duty, period) {
        Some(p) => crate::kprintln!(
            "backlight: PWM on, duty {} of {}{}: about {}% bright",
            duty,
            period,
            if inv { " (inverted)" } else { "" },
            p
        ),
        None => crate::kprintln!("backlight: PWM on but the values make no sense (duty {}, period {}); not used", duty, period),
    }
}

/// `backlight set <10..100>`: bounded duty adjustment on verified Intel PCH PWM hardware.
pub fn set(arg: &str) {
    if crate::trial::on_trial() {
        crate::kprintln!("backlight set: refused on a trial boot (read only until kept)");
        return;
    }
    let trimmed = arg.trim();
    let Ok(pct) = trimmed.parse::<u32>() else {
        crate::kprintln!("backlight set: give a brightness from 10 to 100 (for example: backlight set 60)");
        return;
    };
    if pct < 10 {
        crate::kprintln!("backlight set: refused (< 10% is blocked so the screen cannot go black; use 10..100)");
        return;
    }
    if pct > 100 {
        crate::kprintln!("backlight set: refused (> 100% is out of range; use 10..100)");
        return;
    }
    let id = pci::cfg_read32(0, 2, 0, 0);
    let class = pci::cfg_read32(0, 2, 0, 8) >> 24;
    if id & 0xFFFF != 0x8086 || class != 0x03 {
        crate::kprintln!("backlight set: refused (no Intel graphics at 00:02.0; nothing written)");
        return;
    }
    let pch_dev = pch_device_id();
    let Some((l, _)) = pwm_layout(pch_dev) else {
        crate::kprintln!("backlight set: refused (unverified chipset 8086:{:04x} PWM layout; nothing written)", pch_dev);
        return;
    };
    if pci::cfg_read32(0, 2, 0, 4) & 0x2 == 0 {
        crate::kprintln!("backlight set: refused (PCI memory decoding off; nothing written)");
        return;
    }
    let base = match map_blc_regs() {
        Ok(b) => b,
        Err(why) => {
            crate::kprintln!("backlight set: refused ({}; nothing written)", why);
            return;
        }
    };
    // SAFETY: aligned reads inside the 16-byte BLC register window mapped via mmio::map.
    let (c1, c2, d) = unsafe { (rd32(base, 0), rd32(base, CTL2 - CTL1), rd32(base, DUTY - CTL1)) };
    match plan_pwm_write(l, c1, c2, d, pct) {
        Err(PwmWriteError::BelowMin) => {
            crate::kprintln!("backlight set: refused (< 10% is blocked so the screen cannot go black; use 10..100)");
        }
        Err(PwmWriteError::AboveMax) => {
            crate::kprintln!("backlight set: refused (> 100% is out of range; use 10..100)");
        }
        Err(PwmWriteError::PwmOff) => {
            crate::kprintln!("backlight set: refused (PWM off in CTL1 bit 31; nothing written)");
        }
        Err(PwmWriteError::BadValues) => {
            crate::kprintln!("backlight set: refused (invalid PWM period or duty; nothing written)");
        }
        Ok(plan) => {
            // SAFETY: writes only the validated duty field inside the mapped BLC window (`CTL1` bit 31 == 1).
            let (c1b, c2b, db) = unsafe {
                wr32(base, plan.reg_off - CTL1, plan.write_val);
                (rd32(base, 0), rd32(base, CTL2 - CTL1), rd32(base, DUTY - CTL1))
            };
            let (_, inv, duty_now, period_now) = decode_pwm(l, c1b, c2b, db);
            let read_pct = pwm_percent(inv, duty_now, period_now).unwrap_or(plan.actual_pct);
            crate::kprintln!(
                "backlight set: {}% (duty {} of {}{}; read back {}%)",
                pct,
                duty_now,
                period_now,
                if inv { ", inverted" } else { "" },
                read_pct
            );
        }
    }
}

/// `backlight selftest`: the decoding on known register values, no hardware touched.
pub fn selftest() {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
        } else {
            fail += 1;
            crate::kprintln!("backlight selftest: {} FAILED", name);
        }
    };
    let p = Layout::Packed;
    let s = Layout::Split;
    check("packed half", decode_pwm(p, 0x8000_0000, 9765 << 16 | 4882, 0) == (true, false, 4882, 9765));
    check("packed half percent", pwm_percent(false, 4882, 9765) == Some(50));
    check("packed fifth", pwm_percent(false, 1953, 9765) == Some(20));
    check("inverted fifth", decode_pwm(p, 0xA000_0000, 0, 0).1 && pwm_percent(true, 1953, 9765) == Some(80));
    check("packed off", !decode_pwm(p, 0x2000_0000, 9765 << 16 | 4882, 0).0);
    check("split full", decode_pwm(s, 0x8000_0000, 30000, 30000) == (true, false, 30000, 30000) && pwm_percent(false, 30000, 30000) == Some(100));
    check("split ignores CTL2 duty half", decode_pwm(s, 0x8000_0000, 0x0001_0000, 0x8000) == (true, false, 0x8000, 0x0001_0000));
    check("no period", pwm_percent(false, 5, 0).is_none());
    check("duty past period", pwm_percent(false, 11, 10).is_none());
    check("dark", pwm_percent(false, 0, 10) == Some(0));
    check("HP Sunrise Point (9d48)", matches!(pwm_layout(0x9D48), Some((Layout::Packed, _))));
    check("Cannon Point (9d84)", matches!(pwm_layout(0x9D84), Some((Layout::Split, _))));
    check("QEMU ICH9 (2918) unknown", pwm_layout(0x2918).is_none());
    crate::kprintln!("backlight selftest: {} of {} pass", pass, pass + fail);
}
