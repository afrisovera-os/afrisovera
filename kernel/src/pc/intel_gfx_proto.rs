//! Pure `#![forbid(unsafe_code)]` Intel Skylake Gen9 display engine and PCH backlight PWM codecs.
//!
//! Clean-room module written strictly from:
//! - Intel Open Source HD Graphics Programmer's Reference Manuals (Skylake Gen9 PRM Vol 2c Registers, Vol 12 Display Engine)
//! - PCI Local Bus Specification 3.0 (BAR sizing) and VESA Enhanced EDID 1.4 (DDC2B `0x50` read)
//!
//! Zero `#![no_std]` hardware side effects and zero `crate::` dependencies; compiled unchanged into `fuzz-host`.

#![forbid(unsafe_code)]

/// Minimum Skylake GTTMMADR BAR0 aperture (8 MiB MMIO + 8 MiB GGTT).
pub const MIN_GTTMMADR_BYTES: u64 = 16 * 1024 * 1024;

/// PCI configuration offsets for Intel integrated graphics (`00:02.0`).
pub const PCI_REG_CMD: u8 = 0x04;
pub const PCI_REG_GGC: u8 = 0x50;
pub const PCI_REG_BDSM: u8 = 0x5C;

/// PCH Backlight PWM registers inside BAR0 (`GTTMMADR`, Skylake PRM Vol 2c).
pub const BLC_PWM_PCH_CTL1: u64 = 0xC8250;
pub const BLC_PWM_PCH_CTL2: u64 = 0xC8254;
pub const BLC_PWM_PCH_DUTY: u64 = 0xC8258;
pub const BLC_CTL1_ENABLE: u32 = 1 << 31;
pub const BLC_CTL1_INVERTED: u32 = 1 << 29;

/// Minimum allowed backlight brightness percentage so software can never black out a panel.
pub const MIN_BRIGHTNESS_PCT: u32 = 10;
pub const MAX_BRIGHTNESS_PCT: u32 = 100;

/// Display power wells and pipes/planes (Skylake PRM Vol 2c / Vol 12).
pub const PWR_WELL_CTL2: u64 = 0x45404;

pub const PIPE_SRCSZ_A: u64 = 0x6001C;
pub const PIPE_SRCSZ_B: u64 = 0x6101C;
pub const PIPE_SRCSZ_C: u64 = 0x6201C;

pub const TRANS_CONF_A: u64 = 0x70008;
pub const TRANS_CONF_B: u64 = 0x71008;
pub const TRANS_CONF_C: u64 = 0x72008;
pub const TRANS_CONF_EDP: u64 = 0x7F008;
pub const TRANS_CONF_ENABLE: u32 = 1 << 31;
pub const TRANS_CONF_STATE: u32 = 1 << 30;

pub const PIPE_FRMCOUNT_A: u64 = 0x70040;
pub const PIPE_FRMCOUNT_B: u64 = 0x71040;
pub const PIPE_FRMCOUNT_C: u64 = 0x72040;

pub const PLANE_CTL_1_A: u64 = 0x70180;
pub const PLANE_CTL_1_B: u64 = 0x71180;
pub const PLANE_CTL_1_C: u64 = 0x72180;
pub const PLANE_STRIDE_1_A: u64 = 0x70188;
pub const PLANE_STRIDE_1_B: u64 = 0x71188;
pub const PLANE_STRIDE_1_C: u64 = 0x72188;
pub const PLANE_SURF_1_A: u64 = 0x7019C;
pub const PLANE_SURF_1_B: u64 = 0x7119C;
pub const PLANE_SURF_1_C: u64 = 0x7219C;

/// GMBUS (Graphics Management Bus, DDC/I2C) registers in BAR0 (`0xC5100..0xC5114`).
pub const GMBUS0: u64 = 0xC5100;
pub const GMBUS1: u64 = 0xC5104;
pub const GMBUS2: u64 = 0xC5108;
pub const GMBUS3: u64 = 0xC510C;

pub const GMBUS_SW_CLR_INT: u32 = 1 << 31;
pub const GMBUS_SW_RDY: u32 = 1 << 30;
pub const GMBUS_CYCLE_STOP: u32 = 1 << 27;
pub const GMBUS_CYCLE_INDEX: u32 = 1 << 26;

pub const GMBUS2_INUSE: u32 = 1 << 15;
pub const GMBUS2_HW_RDY: u32 = 1 << 11;
pub const GMBUS2_NAK: u32 = 1 << 10;
pub const GMBUS2_ACTIVE: u32 = 1 << 9;

pub const DDC_EDID_ADDR: u32 = 0x50;
const GMBUS_SPIN_CAP: u32 = 200_000;

/// Abstract register I/O for deterministic host/kernel testing and live MMIO.
pub trait RegIo {
    fn rd32(&mut self, off: u64) -> u32;
    fn wr32(&mut self, off: u64, val: u32);
    fn past_deadline(&self) -> bool;
}

/// Decode PCI BAR size from the `0xFFFF_FFFF` size probe (`sz_lo`, and `sz_hi` when `is_64bit`).
pub fn decode_bar_size_64(is_64bit: bool, sz_lo: u32, sz_hi: u32) -> u64 {
    let mask = if is_64bit {
        ((sz_hi as u64) << 32) | ((sz_lo & !0xF) as u64)
    } else {
        (sz_lo & !0xF) as u64
    };
    if mask == 0 {
        return 0;
    }
    if is_64bit {
        (!mask).wrapping_add(1)
    } else {
        (!(mask as u32)).wrapping_add(1) as u64
    }
}

/// True when a probed BAR0 size is a power of two covering at least the 16 MiB GTTMMADR aperture.
pub fn bar0_size_ok(size: u64) -> bool {
    size >= MIN_GTTMMADR_BYTES && size.is_power_of_two()
}

/// PCH backlight PWM register layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// Period (31:16) and duty (15:0) packed in `BLC_PWM_PCH_CTL2` (Lynx Point to Union Point).
    Packed,
    /// Period in `BLC_PWM_PCH_CTL2`, duty in `BLC_PWM_PCH_DUTY` (Cannon Point and later).
    Split,
}

/// Chipset family from the ISA bridge device id at `00:1f.0` (`id & 0xFF80`).
pub fn pwm_layout(pch: u16) -> Option<(Layout, &'static str)> {
    Some(match pch & 0xFF80 {
        0x8C00 | 0x9C00 => (Layout::Packed, "Lynx Point, 2013"),
        0x8C80 | 0x9C80 => (Layout::Packed, "Wildcat Point, 2014"),
        0xA100 | 0x9D00 => (Layout::Packed, "Sunrise Point, 2015"),
        0xA280 => (Layout::Packed, "Union Point, 2017"),
        0xA300 | 0x9D80 => (Layout::Split, "Cannon Point, 2018"),
        0x0280 | 0x0680 | 0xA380 => (Layout::Split, "Comet Point, 2019"),
        0x3480 => (Layout::Split, "Ice Point, 2019"),
        0xA080 | 0x4380 => (Layout::Split, "Tiger Point, 2020"),
        _ => return None,
    })
}

/// Decode `(on, inverted, duty, period)` from `BLC_PWM_PCH_CTL1/CTL2/DUTY`.
pub fn decode_pwm(l: Layout, c1: u32, c2: u32, d: u32) -> (bool, bool, u32, u32) {
    let on = c1 & BLC_CTL1_ENABLE != 0;
    let inv = c1 & BLC_CTL1_INVERTED != 0;
    match l {
        Layout::Packed => (on, inv, c2 & 0xFFFF, c2 >> 16),
        Layout::Split => (on, inv, d, c2),
    }
}

/// Brightness in percent (rounded), or `None` when `period == 0` or `duty > period`.
/// Inverted PWM (`CTL1 bit 29 == 1`) counts dark ticks, so lit ticks equal `period - duty`.
pub fn pwm_percent(inv: bool, duty: u32, period: u32) -> Option<u32> {
    if period == 0 || duty > period {
        return None;
    }
    let lit = if inv { period - duty } else { duty } as u64;
    Some(((lit * 100 + period as u64 / 2) / period as u64) as u32)
}

/// Refusal reason for `plan_pwm_write`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PwmWriteError {
    BelowMin,
    AboveMax,
    PwmOff,
    BadValues,
}

/// Validated register write plan for `backlight set <10..100>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PwmWritePlan {
    pub reg_off: u64,
    pub write_val: u32,
    pub new_duty: u32,
    pub period: u32,
    pub inverted: bool,
    pub actual_pct: u32,
}

/// Compute a safe bounded PWM register write for `pct` in `10..=100`.
///
/// Refuses `< 10%` and `> 100%`, requires `CTL1 bit 31 == 1` (PWM enabled by firmware),
/// guards `period == 0` and `duty > period`, and handles inverted polarity (`CTL1 bit 29 == 1`)
/// by writing `period - lit` while clamping `lit >= ceil(period * 10 / 100)` so effective
/// brightness never falls below 10% of `period` in either polarity.
pub fn plan_pwm_write(l: Layout, c1: u32, c2: u32, d: u32, pct: u32) -> Result<PwmWritePlan, PwmWriteError> {
    if pct < MIN_BRIGHTNESS_PCT {
        return Err(PwmWriteError::BelowMin);
    }
    if pct > MAX_BRIGHTNESS_PCT {
        return Err(PwmWriteError::AboveMax);
    }
    let (on, inverted, duty, period) = decode_pwm(l, c1, c2, d);
    if !on {
        return Err(PwmWriteError::PwmOff);
    }
    if period == 0 || duty > period {
        return Err(PwmWriteError::BadValues);
    }
    let min_lit = ((period as u64 * MIN_BRIGHTNESS_PCT as u64 + 99) / 100)
        .max(1)
        .min(period as u64) as u32;
    let raw_lit = (pct as u64 * period as u64 / 100) as u32;
    let lit = raw_lit.max(min_lit).min(period);
    let new_duty = if inverted { period - lit } else { lit };
    let (reg_off, write_val) = match l {
        Layout::Packed => (BLC_PWM_PCH_CTL2, (c2 & 0xFFFF_0000) | (new_duty & 0xFFFF)),
        Layout::Split => (BLC_PWM_PCH_DUTY, new_duty),
    };
    let actual_pct = pwm_percent(inverted, new_duty, period).unwrap_or(pct);
    Ok(PwmWritePlan { reg_off, write_val, new_duty, period, inverted, actual_pct })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StolenInfo {
    pub ggc: u32,
    pub data_mib: u32,
    pub ggtt_mib: u32,
    pub bdsm_base: u32,
}

/// Decode `GGC` (`0x50`) and `BDSM` (`0x5C`) Gen9 stolen-memory configuration (read-only).
pub fn decode_stolen(ggc: u32, bdsm: u32) -> StolenInfo {
    let gms = (ggc >> 8) & 0xFF;
    let data_mib = match gms {
        0 => 0,
        1..=0x10 => gms * 32,
        0xF0..=0xFE => (gms - 0xEF) * 4,
        _ => 0,
    };
    let ggms = (ggc >> 6) & 0x03;
    let ggtt_mib = if ggms == 0 { 0 } else { 1u32 << ggms };
    StolenInfo { ggc, data_mib, ggtt_mib, bdsm_base: bdsm & 0xFFF0_0000 }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PowerWells {
    pub raw: u32,
    pub pw1: bool,
    pub pw2: bool,
    pub misc_io: bool,
    pub ddi_a_edp: bool,
    pub ddi_b: bool,
    pub ddi_c: bool,
    pub ddi_d: bool,
}

/// Decode `PWR_WELL_CTL2` (`0x45404`, Skylake PRM Vol 2c).
pub fn decode_power_wells(v: u32) -> PowerWells {
    PowerWells {
        raw: v,
        pw1: v & (1 << 28) != 0,
        pw2: v & (1 << 30) != 0,
        misc_io: v & (1 << 0) != 0,
        ddi_a_edp: v & (1 << 2) != 0,
        ddi_b: v & (1 << 4) != 0,
        ddi_c: v & (1 << 6) != 0,
        ddi_d: v & (1 << 8) != 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PipeInfo {
    pub letter: char,
    pub enabled: bool,
    pub state_on: bool,
    pub width: u32,
    pub height: u32,
    pub frmcount: u32,
}

/// Decode one display pipe (`TRANS_CONF`, `PIPE_SRCSZ`, `PIPE_FRMCOUNT`).
pub fn decode_pipe(letter: char, trans_conf: u32, srcsz: u32, frmcount: u32) -> PipeInfo {
    let enabled = trans_conf & TRANS_CONF_ENABLE != 0;
    let state_on = trans_conf & TRANS_CONF_STATE != 0;
    let width = ((srcsz >> 16) & 0x1FFF) + 1;
    let height = (srcsz & 0x0FFF) + 1;
    PipeInfo { letter, enabled, state_on, width, height, frmcount }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlaneInfo {
    pub enabled: bool,
    pub fmt: u8,
    pub tile: u8,
    pub stride_bytes: u32,
    pub surf_ggtt: u32,
}

/// Decode primary plane (`PLANE_CTL_1_*`, `PLANE_STRIDE_1_*`, `PLANE_SURF_1_*`).
pub fn decode_plane(ctl: u32, stride_reg: u32, surf_reg: u32) -> PlaneInfo {
    let enabled = ctl & (1 << 31) != 0;
    let fmt = ((ctl >> 24) & 0x0F) as u8;
    let tile = ((ctl >> 10) & 0x07) as u8;
    let unit = match tile {
        1 => 512,
        4 | 5 => 128,
        _ => 64,
    };
    let stride_bytes = (stride_reg & 0x3FF) * unit;
    let surf_ggtt = surf_reg & 0xFFFF_F000;
    PlaneInfo { enabled, fmt, tile, stride_bytes, surf_ggtt }
}

pub fn tile_name(tile: u8) -> &'static str {
    match tile {
        0 => "linear",
        1 => "X-tiled",
        4 => "Y-tiled",
        5 => "Yf-tiled",
        _ => "other",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GfxSnapshot {
    pub stolen: StolenInfo,
    pub wells: PowerWells,
    pub edp_trans_on: bool,
    pub pipes: [PipeInfo; 3],
    pub plane_a: PlaneInfo,
}

/// Collect a read-only Stage G1 snapshot of Gen9 display state.
pub fn read_snapshot<R: RegIo>(io: &mut R, ggc: u32, bdsm: u32) -> GfxSnapshot {
    let stolen = decode_stolen(ggc, bdsm);
    let wells = decode_power_wells(io.rd32(PWR_WELL_CTL2));
    let edp_conf = io.rd32(TRANS_CONF_EDP);
    let edp_trans_on = edp_conf & TRANS_CONF_ENABLE != 0;
    let pipes = [
        decode_pipe('A', io.rd32(TRANS_CONF_A), io.rd32(PIPE_SRCSZ_A), io.rd32(PIPE_FRMCOUNT_A)),
        decode_pipe('B', io.rd32(TRANS_CONF_B), io.rd32(PIPE_SRCSZ_B), io.rd32(PIPE_FRMCOUNT_B)),
        decode_pipe('C', io.rd32(TRANS_CONF_C), io.rd32(PIPE_SRCSZ_C), io.rd32(PIPE_FRMCOUNT_C)),
    ];
    let plane_a = decode_plane(io.rd32(PLANE_CTL_1_A), io.rd32(PLANE_STRIDE_1_A), io.rd32(PLANE_SURF_1_A));
    GfxSnapshot { stolen, wells, edp_trans_on, pipes, plane_a }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GmbusErr {
    BadPin,
    Busy,
    Nak,
    Timeout,
}

/// Build the `GMBUS1` command word for a 128-byte DDC2B EDID read at slave `0x50` index `0x00`.
pub const fn gmbus_edid_cmd() -> u32 {
    GMBUS_SW_RDY | GMBUS_CYCLE_STOP | GMBUS_CYCLE_INDEX | (128 << 16) | (DDC_EDID_ADDR << 1) | 1
}

/// Bounded read-only 128-byte EDID read over GMBUS (`0xC5100`). Never modifies panel/pipe state.
pub fn gmbus_read_edid<R: RegIo>(io: &mut R, pin: u8, out: &mut [u8; 128]) -> Result<(), GmbusErr> {
    if !(1..=6).contains(&pin) {
        return Err(GmbusErr::BadPin);
    }
    if io.rd32(GMBUS2) & GMBUS2_INUSE != 0 {
        return Err(GmbusErr::Busy);
    }
    io.wr32(GMBUS1, GMBUS_SW_CLR_INT);
    io.wr32(GMBUS1, 0);
    io.wr32(GMBUS0, pin as u32);
    io.wr32(GMBUS1, gmbus_edid_cmd());

    let mut off = 0usize;
    let mut spins = 0u32;
    while off < 128 {
        let st = io.rd32(GMBUS2);
        if st & GMBUS2_NAK != 0 {
            io.wr32(GMBUS1, GMBUS_SW_CLR_INT);
            io.wr32(GMBUS1, 0);
            io.wr32(GMBUS0, 0);
            return Err(GmbusErr::Nak);
        }
        if st & GMBUS2_HW_RDY != 0 {
            let word = io.rd32(GMBUS3);
            out[off..off + 4].copy_from_slice(&word.to_le_bytes());
            off += 4;
            continue;
        }
        spins += 1;
        if spins >= GMBUS_SPIN_CAP || io.past_deadline() {
            io.wr32(GMBUS0, 0);
            return Err(GmbusErr::Timeout);
        }
    }

    let mut idle_spins = 0u32;
    while io.rd32(GMBUS2) & GMBUS2_ACTIVE != 0 {
        idle_spins += 1;
        if idle_spins >= 4096 || io.past_deadline() {
            break;
        }
    }
    io.wr32(GMBUS0, 0);
    Ok(())
}
