//! PS/2 (i8042) keyboard on the PC (5 Nov 2026), for PC step 4: most laptops' BUILT-IN
//! keyboard still reaches the CPU through an i8042-compatible controller, and so does QEMU
//! q35's default keyboard. Scancode set 1 (the controller's translation, which UEFI leaves
//! on), polled from the local-APIC timer interrupt like the USB keyboard (xhci.rs); every
//! key becomes a character on the console input ring COM1 fills (uart::inject).
//!
//! PS/2 mouse (7 Nov 2026), PC step 3: a laptop's built-in touchpad (in its PS/2-compatible
//! mode, which every Synaptics/Elan/ALPS pad starts in) and a PS/2 mouse reach the CPU
//! through the i8042's second (aux) port. Set to defaults (0xF6) and streaming (0xF4), its
//! standard 3-byte packets move the same pointer the USB mouse moves (xhci::pointer_input),
//! so window dragging and dock clicks work from a touchpad too. The pointer is shown from
//! its first packet on (a laptop's pad, not on every PC that only has the port).
//!
//! IRQ 12 (9 Nov 2026, HP ENVY field report F6: the touchpad was slow and unsteady): a real
//! i8042 holds ONE byte at a time and the pad waits while it is full, so reading only at
//! each timer tick (about 20 ms on a laptop) took about one byte per tick: 3-byte packets
//! at 100 a second fell behind and were lost. The aux port now interrupts (ISA IRQ 12 through
//! the IOAPIC) and each byte is taken as it lands; the timer tick still drains, as before.
//! The pad is also set as Linux sets it (100 samples a second, 8 counts per mm, twice its
//! power-on 4), and a part packet older than 40 ms (500 ms while polled only) is dropped, so
//! one lost byte cannot shift every packet after it.
//!
//! Acceleration (9 Nov 2026, F6 second part): each packet's speed is its counts over the time
//! since the packet before (at least the pad's own 10 ms, at most 100 ms), in mm/s at the set
//! resolution. Up to 100 mm/s the pointer moves 1:1 (fine work stays exact); above, the move
//! is multiplied, 2x at 250 mm/s and 3x from 400 mm/s, with the fractions carried over, so a
//! fast swipe crosses the screen. The console is drawn scaled onto the GOP (screen.rs), so a
//! count already covers more pixels on a bigger screen. `accel off` / `accel on` switch it.
//! Since 9 Nov 2026 the USB mouse's reports go through the same curve (`accelerate`).
//!
//! Wheel (9 Nov 2026, F7 last part: scroll the console with the touchpad or mouse): the
//! IntelliMouse knock at start-up (sample rates 200, 100, 80) turns a wheel mouse, and a
//! touchpad that offers scrolling in its PS/2 mode, into id 3 with 4-byte packets; the 4th
//! byte's notches scroll the console three lines each (conback.rs), not on the desktop.
//!
//! Caps Lock light (13 Nov 2026): Caps Lock is one state for the whole PC, shared by the PS/2
//! keyboard and a USB one (xhci.rs), so a laptop's own keyboard and a plugged-in one agree;
//! either key turns it. The PS/2 keyboard's light is set with 0xED and the LED byte (bit 2
//! is Caps Lock), each answered by the keyboard's 0xFA. That is sent from `service` (the idle
//! loop, interrupts off meanwhile so the timer's poll cannot take the answers), never from
//! the timer interrupt; key and mouse bytes that arrive in between are handled as usual.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64; // read: status; write: command

static ON: AtomicBool = AtomicBool::new(false);
static KEYS: AtomicU64 = AtomicU64::new(0);
static SCANCODES: AtomicU64 = AtomicU64::new(0);
static mut SHIFT: bool = false;
/// Caps Lock for every keyboard (PS/2 and USB); `toggle_caps` turns it and asks for the lights.
static CAPS: AtomicBool = AtomicBool::new(false);
/// UK (#ABU / ISO) layout vs US layout (auto-enabled on laptops without COM1 serial rig).
static UK_LAYOUT: AtomicBool = AtomicBool::new(false);
static LED_WANT: AtomicBool = AtomicBool::new(false);
static LED_SETS: AtomicU64 = AtomicU64::new(0);
static LED_FAILS: AtomicU64 = AtomicU64::new(0);
/// The bound on the time a light command keeps interrupts off (architect, 14 Nov 2026: a keyboard that never answers
/// must not stop the timer, the USB polls and sound for seconds), the longest it took, in microseconds, and the
/// light commands that failed in a row: at 2 the light is left alone for the boot (LED_OFF), Caps Lock still works.
const LED_BOUND_MS: u64 = 20;
static LED_MAX_US: AtomicU64 = AtomicU64::new(0);
static LED_RUN: AtomicU64 = AtomicU64::new(0);
static LED_OFF: AtomicBool = AtomicBool::new(false);
/// The test rig's silent keyboard (fw_cfg `opt/afrisovera/ps2-led-mute`, never reachable from the shell): the light
/// bytes are not sent, so no answer comes and the bound is what ends the wait. 0 not read yet, 1 on, 2 off.
static LED_MUTE: AtomicU64 = AtomicU64::new(0);
static mut E0: bool = false;
static mut ALT: bool = false;
/// Either Ctrl key held (A4: read only while a Nia app runs, for Ctrl+letter).
static mut CTRL: bool = false;
static mut SUPER: bool = false;
static mut SUPER_COMBO: bool = false;
/// Key repeat (14 Nov 2026, the owner's HP: `poweroff` came out as "poweroffff"). The keyboard repeats a held
/// key by sending its make code again, after a delay the firmware chose (which can be short), and a real i8042
/// polled each timer tick can hand over a make code twice. So repeats are timed here: a make code for a key
/// already down is taken only once the key has been down half a second, and then at most 30 a second. A key
/// whose release was lost counts as down; its next press is then taken once half a second has passed since.
static mut DOWN_AT: [u64; 256] = [0; 256];
static mut REP_AT: [u64; 256] = [0; 256];
static REPEATS_HELD: AtomicU64 = AtomicU64::new(0);
static REPEATS_TAKEN: AtomicU64 = AtomicU64::new(0);

/// True when this make code is a repeat to drop (see DOWN_AT). `k` is the code, plus 128 for an E0 one.
unsafe fn repeat_dropped(k: usize, release: bool) -> bool {
    let now = crate::timer::cycles();
    let hz = crate::timer::hz().max(1);
    let (down, rep) = (&mut *core::ptr::addr_of_mut!(DOWN_AT), &mut *core::ptr::addr_of_mut!(REP_AT));
    if release {
        down[k] = 0;
        return false;
    }
    if down[k] == 0 {
        (down[k], rep[k]) = (now.max(1), now);
        return false;
    }
    if now.wrapping_sub(down[k]) < hz / 2 || now.wrapping_sub(rep[k]) < hz / 30 {
        REPEATS_HELD.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    rep[k] = now;
    REPEATS_TAKEN.fetch_add(1, Ordering::Relaxed);
    false
}

/// A key that is a desktop shortcut while the desktop is shown (set-1 scancodes): Alt+Tab,
/// Alt+F4, Super+arrows, Esc.
unsafe fn desk_key(code: u8, ext: bool) -> Option<u32> {
    use crate::desk::*;
    Some(match (code, ext) {
        (0x0F, false) if ALT => KEY_ALT_TAB,
        (0x3E, false) if ALT => KEY_ALT_F4,
        (0x4B, true) if SUPER => KEY_SUPER_LEFT,
        (0x4D, true) if SUPER => KEY_SUPER_RIGHT,
        (0x48, true) if SUPER => KEY_SUPER_UP,
        (0x50, true) if SUPER => KEY_SUPER_DOWN,
        (0x01, false) if !ALT && !SUPER => KEY_ESC,
        // the keyboard walk (afriui.md 14): arrows and Enter while the Circle is open,
        // Super+1..4 for the Spine's apps
        (0x48, true) if !ALT && !SUPER && walking() => KEY_UP,
        (0x50, true) if !ALT && !SUPER && walking() => KEY_DOWN,
        (0x4B, true) if !ALT && !SUPER && walking() => KEY_LEFT,
        (0x4D, true) if !ALT && !SUPER && walking() => KEY_RIGHT,
        (0x1C, _) if !ALT && !SUPER && walking() => KEY_ENTER,
        (0x53, true) if !ALT && !SUPER && walking() => KEY_DELETE,
        (0x02..=0x05, false) if SUPER => KEY_SUPER_1 + (code - 0x02) as u32,
        _ => return None,
    })
}
static MOUSE: AtomicBool = AtomicBool::new(false);
static MOUSE_USED: AtomicBool = AtomicBool::new(false);
static mut MOUSE_ID: u8 = 0;
static mut PKT: [u8; 4] = [0; 4];
static mut PKT_N: usize = 0;
static mut PKT_LEN: usize = 3; // 4 once the IntelliMouse knock gives a wheel (id 3)
static mut WHEEL: u64 = 0; // wheel notches seen
static mut MBUT: u8 = 0;
static mut PACKETS: u64 = 0;
static mut MCLICKS: u64 = 0;
static mut RESYNCS: u64 = 0;
static mut OVERFLOWS: u64 = 0;
static mut STALE: u64 = 0;
static mut AUX_LATE: u64 = 0; // mouse bytes dropped because they were not a command's answer
static mut CFG_LATE: u64 = 0; // bytes waiting when the config byte was read, kept off its answer
static mut LAST_BYTE: u64 = 0; // timer::cycles() of the packet byte before
static mut RATE: u8 = 0; // samples a second set, 0 = left as the pad started
static mut RES: u8 = 0; // counts per mm set, 0 = left as the pad started
static AUX_IRQ: AtomicBool = AtomicBool::new(false);
static AUX_IRQS: AtomicU64 = AtomicU64::new(0);
/// Suppress PS/2 aux pointer/button emission while an active I2C-HID Precision Touchpad drives the
/// cursor (avoiding duplicate cursor movement when firmware mirrors both buses). Importantly, `poll()`
/// MUST keep reading & discarding AUX bytes (`st & 0x20 != 0`) from i8042 port `0x60` so a real
/// single-byte i8042 FIFO never overflows and wedges the shared PS/2 keyboard.
static I2C_SUPPRESSED: AtomicBool = AtomicBool::new(false);
static AUX_SUPPRESSED_BYTES: AtomicU64 = AtomicU64::new(0);
static ACCEL: AtomicBool = AtomicBool::new(true);
static mut LAST_PKT: u64 = 0; // timer::cycles() when the packet before completed
static mut REM: (i32, i32) = (0, 0); // sixteenths of a count carried to the next packet
static mut SPED: u64 = 0; // packets moved more than 1:1

unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}
unsafe fn outb(port: u16, v: u8) {
    asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags));
}

/// How long the controller may take to empty its input buffer or fill its output buffer (200 ms, the old
/// 200,000 status reads at about 1 us each), and that count as the fallback when the TSC rate is not known.
const KBC_WAIT_US: u64 = 200_000;
const KBC_SPIN_CAP: u32 = 200_000;

/// The status bit `bit` set (or clear) within KBC_WAIT_US.
fn kbc_wait(bit: u8, set: bool) -> bool {
    let until = crate::timer::deadline_us(KBC_WAIT_US);
    for _ in 0..KBC_SPIN_CAP {
        // SAFETY: reads the i8042 status port.
        if (unsafe { inb(STATUS) } & bit != 0) == set {
            return true;
        }
        if crate::timer::past(until) {
            return false;
        }
    }
    false
}
fn wait_write() -> bool {
    kbc_wait(2, false)
}
fn wait_read() -> bool {
    kbc_wait(1, true)
}

/// Find the controller and turn its keyboard port on, interrupts off (we poll).
pub fn init() {
    // SAFETY: i8042 port I/O at boot, single core, before the timer polls it.
    unsafe {
        if inb(STATUS) == 0xFF {
            return; // no controller: the bus floats high
        }
        for _ in 0..64 {
            if inb(STATUS) & 1 == 0 {
                break;
            }
            inb(DATA); // drop whatever the firmware left
        }
        // no IRQ1/IRQ12 (polled), keep translation to set 1; the keyboard port on after
        let Some((cfg, new)) = cfg_rw(|c| (c & !0b11) | 1 << 6, false, false) else {
            crate::kprintln!("[ps2] i8042 did not answer, so no PS/2 keyboard");
            return;
        };
        UK_LAYOUT.store(!crate::uart::present(), Ordering::Relaxed);
        ON.store(true, Ordering::Relaxed);
        crate::kprintln!("[ps2] i8042 keyboard controller (config {:#04x} -> {:#04x}), scancode set 1, polled", cfg, new);
        mouse_init();
    }
}

/// Read the controller's configuration byte (0x20) and write back `f` of it (0x60). The
/// answer to 0x20 is simply the next byte in the output buffer, so a key or mouse byte already
/// waiting there (a pad the firmware left streaming, a key pressed at the wrong moment) would
/// be taken as the configuration, and writing that back can switch translation or a port off.
/// So both ports are closed first (0xAD, 0xA7), whatever already waits is handed to poll() when
/// `keep` (at run time) or dropped and counted (at boot), and a byte that comes with the aux
/// flag is never taken as the answer. The keyboard port is opened again after, the aux port
/// when `aux`. Some((read, written)), None if the controller did not answer.
unsafe fn cfg_rw(f: impl FnOnce(u8) -> u8, aux: bool, keep: bool) -> Option<(u8, u8)> {
    for c in [0xADu8, 0xA7] {
        if !wait_write() {
            return None;
        }
        outb(STATUS, c);
    }
    if keep {
        poll();
    }
    for _ in 0..64 {
        if inb(STATUS) & 1 == 0 {
            break;
        }
        inb(DATA);
        CFG_LATE += 1;
    }
    let mut out = None;
    if wait_write() {
        outb(STATUS, 0x20);
        for _ in 0..8 {
            if !wait_read() {
                break;
            }
            let st = inb(STATUS);
            let b = inb(DATA);
            if st & 0x20 == 0 {
                out = Some(b);
                break;
            }
            CFG_LATE += 1; // a mouse byte that slipped in: not the controller's answer
        }
    }
    let mut res = None;
    if let Some(cfg) = out {
        let new = f(cfg);
        if wait_write() {
            outb(STATUS, 0x60);
            if wait_write() {
                outb(DATA, new);
                res = Some((cfg, new));
            }
        }
    }
    if wait_write() {
        outb(STATUS, 0xAE); // the keyboard port on again
    }
    if aux && wait_write() {
        outb(STATUS, 0xA8);
    }
    res
}

/// One byte for the aux (mouse) port, and its answer: Some(0xFA) is the mouse's ACK.
/// Keyboard bytes that arrive meanwhile are dropped (nothing is typed while the PC boots).
/// A mouse byte already waiting (an answer that came after its command gave up, or a packet
/// from a pad the firmware left streaming) is dropped first and counted, so it is never taken
/// as this command's answer. After the command, bytes that are not an answer (ACK 0xFA,
/// RESEND 0xFE, ERROR 0xFC) are packet bytes still on their way: skipped and counted too.
/// RESEND sends the byte once more.
unsafe fn aux_cmd(cmd: u8) -> Option<u8> {
    aux_drain();
    let mut got = None;
    for _ in 0..2 {
        if !wait_write() {
            return None;
        }
        outb(STATUS, 0xD4); // the next data byte goes to port 2
        if !wait_write() {
            return None;
        }
        outb(DATA, cmd);
        got = aux_read();
        for _ in 0..8 {
            match got {
                Some(0xFA | 0xFE | 0xFC) | None => break,
                Some(_) => {
                    AUX_LATE += 1;
                    got = aux_read();
                }
            }
        }
        if got != Some(0xFE) {
            break;
        }
    }
    got
}

/// Drop whatever the controller already holds (mouse bytes are counted in AUX_LATE).
unsafe fn aux_drain() {
    for _ in 0..64 {
        let st = inb(STATUS);
        if st & 1 == 0 {
            break;
        }
        inb(DATA);
        if st & 0x20 != 0 {
            AUX_LATE += 1;
        }
    }
}

/// The next byte from the aux port, if one comes in time.
unsafe fn aux_read() -> Option<u8> {
    for _ in 0..8 {
        if !wait_read() {
            return None;
        }
        let st = inb(STATUS);
        let b = inb(DATA);
        if st & 0x20 != 0 {
            return Some(b);
        }
    }
    None
}

/// Turn the aux port on and the mouse or touchpad behind it to streaming, polled like the
/// keyboard (IRQ12 stays off). No ACK = no PS/2 mouse; the keyboard is unaffected.
unsafe fn mouse_init() {
    // the aux port on, its clock on, both interrupts off
    if cfg_rw(|c| c & !(1 << 5 | 0b11), true, false).is_none() {
        return;
    }
    if aux_cmd(0xF6) != Some(0xFA) {
        crate::kprintln!("[ps2] no PS/2 mouse or touchpad on the aux port");
        return;
    }
    if aux_cmd(0xF2) == Some(0xFA) {
        MOUSE_ID = aux_read().unwrap_or(0);
    }
    // The IntelliMouse knock (rates 200, 100, 80, then ask the id again): a wheel mouse, or
    // a touchpad that offers scrolling in its PS/2 mode, answers id 3 and sends 4-byte
    // packets, the 4th byte the wheel. Anything else stays a plain 3-byte mouse.
    if MOUSE_ID == 0 && [200u8, 100, 80].iter().all(|&r| aux_cmd(0xF3) == Some(0xFA) && aux_cmd(r) == Some(0xFA)) {
        if aux_cmd(0xF2) == Some(0xFA) {
            MOUSE_ID = aux_read().unwrap_or(0);
            if MOUSE_ID == 3 {
                PKT_LEN = 4;
            }
        }
    }
    // Linux's psmouse settings: 100 samples a second, resolution 3 = 8 counts per mm
    if aux_cmd(0xF3) == Some(0xFA) && aux_cmd(100) == Some(0xFA) {
        RATE = 100;
    }
    if aux_cmd(0xE8) == Some(0xFA) && aux_cmd(3) == Some(0xFA) {
        RES = 8;
    }
    if aux_cmd(0xF4) != Some(0xFA) {
        crate::kprintln!("[ps2] the PS/2 mouse did not start streaming");
        return;
    }
    MOUSE.store(true, Ordering::Relaxed);
    crate::kprintln!(
        "[ps2] PS/2 mouse or touchpad (id {:#04x}) on the aux port, {}, polled",
        { MOUSE_ID },
        if PKT_LEN == 4 { "4-byte packets with a wheel" } else { "3-byte packets" }
    );
}

/// One mouse byte; every third (fourth with a wheel), from a byte with bit 3 set, completes a packet.
unsafe fn mouse_byte(b: u8) {
    let now = crate::timer::cycles();
    let ms = if AUX_IRQ.load(Ordering::Relaxed) { 40 } else { 500 };
    if PKT_N > 0 && now.wrapping_sub(LAST_BYTE) > crate::timer::hz() / 1000 * ms {
        STALE += 1; // the rest of that packet never came: start again from this byte
        PKT_N = 0;
    }
    LAST_BYTE = now;
    if PKT_N == 0 && b & 0x08 == 0 {
        RESYNCS += 1; // not a packet's first byte: wait for one
        return;
    }
    PKT[PKT_N] = b;
    PKT_N += 1;
    if PKT_N < PKT_LEN {
        return;
    }
    PKT_N = 0;
    let [h, x, y, z] = PKT;
    if PKT_LEN == 4 && z != 0 {
        // the wheel (signed; negative = rolled away from the user): scroll the console back
        WHEEL += (z as i8).unsigned_abs() as u64;
        crate::uart::console_wheel(z as i8 as i32); // the console, or the desk's Terminal while the desk shows
    }
    PACKETS += 1;
    MOUSE_USED.store(true, Ordering::Relaxed);
    let buttons = h & 7;
    MCLICKS += (buttons & !MBUT).count_ones() as u64;
    MBUT = buttons;
    let (mut dx, mut dy) = (0i32, 0i32);
    if h & 0xC0 != 0 {
        OVERFLOWS += 1; // the counts are not to be trusted; keep the buttons only
    } else {
        dx = x as i32 - ((h as i32 & 0x10) << 4);
        dy = -(y as i32 - ((h as i32 & 0x20) << 3)); // PS/2 counts up; the screen down
    }
    let ms = (now.wrapping_sub(LAST_PKT) / (crate::timer::hz() / 1000).max(1)).clamp(1000 / RATE.max(100) as u64, 100);
    LAST_PKT = now;
    if ms == 100 {
        REM = (0, 0); // after a pause, start fresh
    }
    let (ax, ay, sped) = accelerate(dx, dy, ms as u32, if RES == 0 { 4 } else { RES as u32 }, &mut *core::ptr::addr_of_mut!(REM));
    SPED += sped as u64;
    crate::xhci::pointer_input(buttons, ax, ay);
}

/// One move through the acceleration curve (the touchpad's packets and the USB mouse's
/// reports alike): `ms` since the move before, `per_mm` counts per millimetre, `rem` the
/// sixteenths carried from the move before. Returns the move to make and whether it was
/// sped up; 1:1 when acceleration is off or the move is slow.
pub(crate) fn accelerate(dx: i32, dy: i32, ms: u32, per_mm: u32, rem: &mut (i32, i32)) -> (i32, i32, bool) {
    if !ACCEL.load(Ordering::Relaxed) || (dx == 0 && dy == 0) {
        return (dx, dy, false);
    }
    let (ax, ay) = (dx.unsigned_abs(), dy.unsigned_abs());
    let counts = ax.max(ay) + ax.min(ay) / 2; // about the length of the move
    let g = gain16(counts * 1000 / ms.max(1) / per_mm.max(1)) as i32;
    let (fx, fy) = (dx * g + rem.0, dy * g + rem.1);
    let (mx, my) = (fx / 16, fy / 16);
    *rem = (fx - mx * 16, fy - my * 16);
    (mx, my, g > 16)
}

/// The acceleration at a speed in mm/s, in sixteenths: 1x up to 100 mm/s, rising in a
/// straight line to 3x at 400 mm/s and staying there.
fn gain16(mm_s: u32) -> u32 {
    if mm_s <= 100 {
        16
    } else if mm_s >= 400 {
        48
    } else {
        16 + (mm_s - 100) * 32 / 300
    }
}

/// `accel` / `accel on` / `accel off`: the pointer acceleration of the touchpad and the USB
/// mouse (one switch, one curve).
pub fn accel_cmd(arg: &str) {
    match arg.trim() {
        "on" => ACCEL.store(true, Ordering::Relaxed),
        "off" => ACCEL.store(false, Ordering::Relaxed),
        "" => {}
        _ => {
            crate::kprintln!("accel: say on or off (accel alone shows it)");
            return;
        }
    }
    accel_line();
    crate::xhci::accel_line();
}

/// Whether pointer acceleration is on (`accel on`, the default).
pub(crate) fn accel_on() -> bool {
    ACCEL.load(Ordering::Relaxed)
}

fn accel_line() {
    if !ACCEL.load(Ordering::Relaxed) {
        crate::kprintln!("ps2: acceleration off (1:1); `accel on` switches it on");
        return;
    }
    let x = |v: u32| {
        let g = gain16(v);
        alloc::format!("x{}.{:02}", g / 16, g % 16 * 100 / 16)
    };
    // SAFETY: scalar read of the counter.
    let sped = unsafe { SPED };
    crate::kprintln!(
        "ps2: acceleration on: {} at 50 mm/s, {} at 100, {} at 175, {} at 250, {} from 400; {} packet(s) sped up",
        x(50), x(100), x(175), x(250), x(400), sped
    );
}

/// Route IRQ 12 to the aux port and switch its interrupt on in the i8042 (after the IOAPIC
/// and the local APIC are up). Keys stay polled; nothing changes when there is no mouse.
pub fn enable_aux_irq() {
    if !MOUSE.load(Ordering::Relaxed) {
        return;
    }
    crate::cpu::cli();
    // SAFETY: i8042 port I/O with interrupts off, so the timer's poll cannot interleave.
    unsafe {
        crate::cpu::ioapic_route(12, crate::cpu::PS2_VECTOR);
        // aux interrupt on; the keyboard's stays off. Bytes already waiting go to poll().
        if cfg_rw(|c| c | 0b10, true, true).is_some() {
            AUX_IRQ.store(true, Ordering::Relaxed);
        }
    }
    poll(); // a byte already waiting raised no edge: take it now
    crate::cpu::sti();
}

/// IRQ 12: the aux port has a byte (and the keyboard may too): drain as the tick does.
pub fn aux_irq() {
    AUX_IRQS.fetch_add(1, Ordering::Relaxed);
    poll();
}

/// Set 1 make code -> (plain, shifted) ASCII.
fn ascii(sc: u8) -> Option<(u8, u8)> {
    const ROW1: &[u8; 13] = b"1234567890-=\x7f";
    const ROW1S: &[u8; 13] = b"!@#$%^&*()_+\x7f";
    const ROW2: &[u8; 12] = b"qwertyuiop[]";
    const ROW2S: &[u8; 12] = b"QWERTYUIOP{}";
    const ROW3: &[u8; 12] = b"asdfghjkl;'`";
    const ROW3S: &[u8; 12] = b"ASDFGHJKL:\"~";
    const ROW4: &[u8; 11] = b"\\zxcvbnm,./";
    const ROW4S: &[u8; 11] = b"|ZXCVBNM<>?";
    let uk = uk_layout();
    Some(match sc {
        0x01 => (0x1B, 0x1B),
        0x03 if uk => (b'2', b'"'),
        0x02..=0x0E => (ROW1[(sc - 0x02) as usize], ROW1S[(sc - 0x02) as usize]),
        0x0F => (b'\t', b'\t'),
        0x10..=0x1B => (ROW2[(sc - 0x10) as usize], ROW2S[(sc - 0x10) as usize]),
        0x1C => (b'\r', b'\r'),
        0x28 if uk => (b'\'', b'@'),
        0x1E..=0x29 => (ROW3[(sc - 0x1E) as usize], ROW3S[(sc - 0x1E) as usize]),
        0x2B if uk => (b'#', b'~'),
        0x2B..=0x35 => (ROW4[(sc - 0x2B) as usize], ROW4S[(sc - 0x2B) as usize]),
        0x37 => (b'*', b'*'),
        0x39 => (b' ', b' '),
        0x47 => (b'7', b'7'),
        0x48 => (b'8', b'8'),
        0x49 => (b'9', b'9'),
        0x4A => (b'-', b'-'),
        0x4B => (b'4', b'4'),
        0x4C => (b'5', b'5'),
        0x4D => (b'6', b'6'),
        0x4E => (b'+', b'+'),
        0x4F => (b'1', b'1'),
        0x50 => (b'2', b'2'),
        0x51 => (b'3', b'3'),
        0x52 => (b'0', b'0'),
        0x53 => (b'.', b'.'),
        0x56 => (b'\\', b'|'),
        _ => return None,
    })
}

/// Called from the local-APIC timer interrupt and from IRQ 12 (both interrupt gates on the
/// boot core, so never nested): every key pressed since the last tick becomes console input.
pub fn poll() {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: i8042 port reads; runs inside the timer interrupt, so never re-entered.
    unsafe {
        for _ in 0..32 {
            let st = inb(STATUS);
            if st & 1 == 0 {
                break;
            }
            let sc = inb(DATA);
            if st & 0x20 != 0 {
                if I2C_SUPPRESSED.load(Ordering::Acquire) {
                    AUX_SUPPRESSED_BYTES.fetch_add(1, Ordering::Relaxed);
                } else if MOUSE.load(Ordering::Relaxed) {
                    mouse_byte(sc);
                }
                continue; // a mouse byte (port 2), not a key
            }
            key_byte(sc);
        }
    }
}

/// One byte from the keyboard port (set 1, translated): a key pressed or released.
/// SAFETY: callers run with interrupts off (the timer interrupt, IRQ 12, or `service`
/// after cli), so the key state below is never touched from two places at once.
unsafe fn key_byte(sc: u8) {
    if sc == 0xFA || sc == 0xFE {
        return; // a late answer to a light command (ACK, resend), not a key
    }
    SCANCODES.fetch_add(1, Ordering::Relaxed);
    if sc == 0xE0 {
        E0 = true;
        return;
    }
    let ext = E0;
    E0 = false;
    let release = sc & 0x80 != 0;
    let code = sc & 0x7F;
    if repeat_dropped(code as usize | (ext as usize) << 7, release) {
        return;
    }
    if code == 0x38 {
        ALT = !release; // left Alt, or right Alt (E0 38)
        return;
    }
    if ext && (code == 0x5B || code == 0x5C) {
        // a Windows key: alone, it opens the desktop's launcher when released
        if release {
            if crate::desk::shown() && !SUPER_COMBO {
                crate::desk::post_key(crate::desk::KEY_SUPER);
            }
            SUPER_COMBO = false;
        }
        SUPER = !release;
        return;
    }
    if !release && crate::desk::shown() {
        if SUPER {
            SUPER_COMBO = true;
        }
        if let Some(k) = desk_key(code, ext) {
            crate::desk::post_key(k);
            return;
        }
    }
    if code == 0x1D {
        CTRL = !release; // left Ctrl, or right Ctrl (E0 1D)
        return;
    }
    // A4: while a Nia app or Ring-3 Cell app runs (except while typing a Wi-Fi password),
    // keys reach the app as terminal sequences; Super with anything stays the desk's.
    if !release && !SUPER && (crate::nia::app_running() || crate::desk::cell_owned()) && !crate::desk::wifi_typing_active() && !crate::desk::w18d_typing_active() {
        let mods = if SHIFT { crate::desk::cell_abi::SHIFT } else { 0 }
            | if ALT { crate::desk::cell_abi::ALT } else { 0 }
            | if CTRL { crate::desk::cell_abi::CTRL } else { 0 };
        if let Some(n) = app_special(code, ext) {
            if crate::keyseq::inject_special(n, mods, crate::uart::inject) {
                KEYS.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        if let (false, Some((plain, shifted))) = (ext, ascii(code)) {
            // Caps Lock turns letters, as on the normal path below (the driver owner's review)
            let up = SHIFT ^ (caps_lock() && plain.is_ascii_lowercase());
            let c = if up { shifted } else { plain };
            if crate::keyseq::inject_char(c, CTRL, ALT, crate::uart::inject) {
                KEYS.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }
    match code {
        0x2A | 0x36 => SHIFT = !release,
        0x3A if !release => toggle_caps(),
        0x48 | 0x50 if ext && !release => crate::uart::history_key(code == 0x48), // Up/Down: shell history
        0x49 | 0x51 if ext && !release && SHIFT => crate::uart::console_page(code == 0x49), // Shift+PgUp/PgDn
        0x35 if ext && !release => {
            if !crate::desk::push_hid_byte(b'/') {
                crate::uart::inject(b'/');
            }
            KEYS.fetch_add(1, Ordering::Relaxed);
        }
        _ if release || ext && code != 0x1C => {} // releases; Left/Right and the like
        _ => {
            if let Some((plain, shifted)) = ascii(code) {
                let letter = plain.is_ascii_lowercase();
                let up = SHIFT ^ (caps_lock() && letter);
                let c = if up { shifted } else { plain };
                if !crate::desk::push_hid_byte(c) {
                    crate::uart::inject(c);
                }
                KEYS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// A4: a set 1 make code as a special key's number (keyseq.rs), for a running Nia app. The cursor and editing
/// keys are the E0 ones (the keypad's own codes stay the keypad's); F1 to F10 are 3B to 44, F11 and F12 57 and 58.
fn app_special(code: u8, ext: bool) -> Option<u32> {
    use crate::keyseq as k;
    Some(match (ext, code) {
        (true, 0x48) => k::UP,
        (true, 0x50) => k::DOWN,
        (true, 0x4B) => k::LEFT,
        (true, 0x4D) => k::RIGHT,
        (true, 0x47) => k::HOME,
        (true, 0x4F) => k::END,
        (true, 0x49) => k::PGUP,
        (true, 0x51) => k::PGDN,
        (true, 0x52) => k::INS,
        (true, 0x53) => k::DEL,
        (false, 0x3B..=0x44) => k::F1 + (code - 0x3B) as u32,
        (false, 0x57) => k::F1 + 10,
        (false, 0x58) => k::F1 + 11,
        _ => return None,
    })
}

/// True while Caps Lock is on (for the PS/2 keyboard and the USB one alike).
pub fn caps_lock() -> bool {
    CAPS.load(Ordering::Relaxed)
}

/// The Caps Lock key on any keyboard: turn the shared state and ask every keyboard's light
/// to follow. The lights are set later from the idle loop (`service` here, xhci::service).
pub fn toggle_caps() {
    CAPS.fetch_xor(true, Ordering::Relaxed);
    LED_WANT.store(true, Ordering::Relaxed);
    crate::xhci::caps_light();
}

/// True when UK (#ABU / ISO) keyboard mapping is active (`Shift+2 -> "`, `Shift+' -> @`, `0x2B -> #/~`).
pub fn uk_layout() -> bool {
    UK_LAYOUT.load(Ordering::Relaxed)
}

/// Toggle between UK and US keyboard mappings; returns the new state (`true` = UK).
pub fn toggle_uk_layout() -> bool {
    !UK_LAYOUT.fetch_xor(true, Ordering::Relaxed)
}

/// The i8042 status bit `bit` set (or clear) before TSC `until`, and within 200,000 reads.
fn wait_by(bit: u8, set: bool, until: u64) -> bool {
    for _ in 0..KBC_SPIN_CAP {
        // SAFETY: reads the i8042 status port.
        if (unsafe { inb(STATUS) } & bit != 0) == set {
            return true;
        }
        if crate::timer::cycles() >= until {
            return false;
        }
    }
    false
}

/// One command byte for the keyboard and its answer, interrupts off, all of it before TSC `until`. Mouse bytes
/// and keys that come before the answer are handled as poll() would. True on the keyboard's ACK (0xFA); false on
/// a resend or error answer, or none in time. `mute`: the test rig's silent keyboard (the byte is not sent).
unsafe fn kbd_cmd(b: u8, until: u64, mute: bool) -> bool {
    if !wait_by(2, false, until) {
        return false;
    }
    if !mute {
        outb(DATA, b);
    }
    for _ in 0..16 {
        if !wait_by(1, true, until) {
            return false;
        }
        let st = inb(STATUS);
        let v = inb(DATA);
        if st & 0x20 != 0 {
            if I2C_SUPPRESSED.load(Ordering::Acquire) {
                AUX_SUPPRESSED_BYTES.fetch_add(1, Ordering::Relaxed);
            } else if MOUSE.load(Ordering::Relaxed) {
                mouse_byte(v);
            }
            continue;
        }
        match v {
            0xFA => return true,
            0xFE | 0xFC => return false,
            _ => key_byte(v), // a key pressed just then
        }
    }
    false
}

/// From the idle loop (cpu::wfi): set the PS/2 keyboard's Caps Lock light when Caps Lock
/// changed. Interrupts are off while the two bytes and their answers go by, so the timer's
/// poll() cannot take an answer as a key; that time is bound at LED_BOUND_MS by the TSC. A
/// refused or unanswered command is counted; after 2 in a row the light is left alone.
pub fn service() {
    if !ON.load(Ordering::Relaxed) || !LED_WANT.swap(false, Ordering::Relaxed) || LED_OFF.load(Ordering::Relaxed) {
        return;
    }
    if LED_MUTE.load(Ordering::Relaxed) == 0 {
        let m = crate::qemu::fw_cfg_file(b"opt/afrisovera/ps2-led-mute");
        LED_MUTE.store(if m { 1 } else { 2 }, Ordering::Relaxed);
    }
    let mute = LED_MUTE.load(Ordering::Relaxed) == 1;
    let hz = crate::timer::hz().max(1);
    let was_on = crate::cpu::interrupts_on();
    crate::cpu::cli();
    let t0 = crate::timer::cycles();
    let until = t0 + hz * LED_BOUND_MS / 1000;
    // SAFETY: i8042 port I/O with interrupts off, as in late_check.
    let ok = unsafe { kbd_cmd(0xED, until, mute) && kbd_cmd((caps_lock() as u8) << 2, until, mute) };
    let us = crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / hz;
    if was_on {
        crate::cpu::sti();
    }
    LED_MAX_US.fetch_max(us, Ordering::Relaxed);
    if ok {
        LED_SETS.fetch_add(1, Ordering::Relaxed);
        LED_RUN.store(0, Ordering::Relaxed);
    } else {
        LED_FAILS.fetch_add(1, Ordering::Relaxed);
        if LED_RUN.fetch_add(1, Ordering::Relaxed) + 1 >= 2 {
            LED_OFF.store(true, Ordering::Relaxed);
            crate::uart::fresh_line(); // the person may be in the middle of typing a command
            crate::kprintln!("[ps2] keyboard does not answer light commands; Caps Lock still works, its light is left alone");
        }
    }
}

/// `lsps2`: the controller and its counters.
pub fn list() {
    if !ON.load(Ordering::Relaxed) {
        crate::kprintln!("ps2: no i8042 keyboard controller");
        return;
    }
    crate::kprintln!(
        "ps2: i8042 keyboard, polled; {} scancodes read, {} keys typed",
        SCANCODES.load(Ordering::Relaxed),
        KEYS.load(Ordering::Relaxed)
    );
    crate::kprintln!(
        "ps2: key repeat: {} repeats held back, {} taken (a held key repeats after 0.5 s, at most 30 a second)",
        REPEATS_HELD.load(Ordering::Relaxed),
        REPEATS_TAKEN.load(Ordering::Relaxed)
    );
    crate::kprintln!(
        "ps2: keyboard caps lock {}, its light set {} times, {} refused",
        if caps_lock() { "on" } else { "off" },
        LED_SETS.load(Ordering::Relaxed),
        LED_FAILS.load(Ordering::Relaxed)
    );
    crate::kprintln!(
        "ps2: light commands: longest {} us with interrupts off (bound {} ms){}",
        LED_MAX_US.load(Ordering::Relaxed),
        LED_BOUND_MS,
        if LED_OFF.load(Ordering::Relaxed) { ", given up for this boot" } else { "" }
    );
    // SAFETY: scalar reads of the mouse counters.
    unsafe {
        if CFG_LATE > 0 {
            crate::kprintln!("ps2: {} byte(s) waiting were kept off a config byte read", { CFG_LATE });
        }
        if !MOUSE.load(Ordering::Relaxed) {
            crate::kprintln!("ps2: no PS/2 mouse or touchpad");
            return;
        }
        crate::kprintln!(
            "ps2: mouse/touchpad id {:#04x}, polled; {} packets, buttons {:03b}, {} clicks",
            { MOUSE_ID }, { PACKETS }, { MBUT }, { MCLICKS }
        );
        match crate::xhci::pointer() {
            Some((x, y)) if MOUSE_USED.load(Ordering::Relaxed) => crate::kprintln!("ps2: pointer at {},{}", x, y),
            _ => crate::kprintln!("ps2: not moved yet (the pointer appears at the first touch)"),
        }
        let set = |v: u8, unit: &'static str| if v == 0 { alloc::format!("as found") } else { alloc::format!("{} {}", v, unit) };
        crate::kprintln!(
            "ps2: rate {}, resolution {}; {}",
            set(RATE, "samples/s"),
            set(RES, "counts/mm"),
            if AUX_IRQ.load(Ordering::Relaxed) {
                alloc::format!("IRQ 12, {} interrupts", AUX_IRQS.load(Ordering::Relaxed))
            } else {
                alloc::format!("polled only (no IRQ 12)")
            }
        );
        accel_line();
        if PKT_LEN == 4 {
            crate::kprintln!("ps2: wheel on (4-byte packets); {} notch(es), 3 console lines each", { WHEEL });
        } else {
            crate::kprintln!("ps2: no wheel (3-byte packets)");
        }
        if RESYNCS + OVERFLOWS + STALE > 0 {
            crate::kprintln!(
                "ps2: {} stray byte(s) skipped, {} overflowing packet(s), {} part packet(s) dropped",
                { RESYNCS }, { OVERFLOWS }, { STALE }
            );
        }
        if AUX_LATE > 0 {
            crate::kprintln!("ps2: {} late mouse byte(s) dropped before or after a command", { AUX_LATE });
        }
        let sup_bytes = AUX_SUPPRESSED_BYTES.load(Ordering::Relaxed);
        if I2C_SUPPRESSED.load(Ordering::Acquire) || sup_bytes > 0 {
            crate::kprintln!(
                "ps2: aux {} by i2c-hid ({} byte(s) drained from i8042)",
                if I2C_SUPPRESSED.load(Ordering::Acquire) { "suppressed" } else { "restored" },
                sup_bytes
            );
        }
    }
}

/// `lsps2 late`: a test switch. Stops the stream, asks the mouse's id the raw way and reads
/// only its ACK, so the id byte is left waiting (as when a command gave up and its answer came
/// later), then asks the id again with aux_cmd(); right only if the late byte was dropped and
/// not taken as this command's answer. Streaming is switched on again after. Interrupts are
/// off meanwhile, so the timer's poll and IRQ 12 cannot take the bytes.
pub fn late_check() {
    if !MOUSE.load(Ordering::Relaxed) {
        crate::kprintln!("lsps2 late: no PS/2 mouse or touchpad");
        return;
    }
    crate::cpu::cli();
    // SAFETY: i8042 port I/O with interrupts off, as in enable_aux_irq.
    let (off, left, ack, id, on, dropped) = unsafe {
        let before = AUX_LATE;
        let off = aux_cmd(0xF5) == Some(0xFA);
        let mut left = false;
        if wait_write() {
            outb(STATUS, 0xD4);
            if wait_write() {
                outb(DATA, 0xF2);
                left = aux_read() == Some(0xFA) && wait_read();
            }
        }
        let ack = aux_cmd(0xF2);
        let id = if ack == Some(0xFA) { aux_read() } else { None };
        let on = aux_cmd(0xF4) == Some(0xFA);
        (off, left, ack, id, on, AUX_LATE - before)
    };
    crate::cpu::sti();
    // SAFETY: scalar read of boot-time state.
    let want = unsafe { MOUSE_ID };
    let ok = off && left && ack == Some(0xFA) && id == Some(want) && on && dropped == 1;
    crate::kprintln!(
        "lsps2 late: an unread id byte {}; the next command got {:#04x}, then id {:#04x} (mouse id {:#04x}), {} dropped, streaming {}: {}",
        if left { "was left waiting" } else { "never came" },
        ack.unwrap_or(0),
        id.unwrap_or(0),
        want,
        dropped,
        if on { "on again" } else { "NOT on again" },
        if ok { "OK" } else { "WRONG" }
    );
}

/// `lsps2 cfg`: a test switch. Stops the stream, asks the mouse's id the raw way and reads only
/// its ACK, so the id byte is left waiting in the controller, then reads and writes back the
/// configuration byte with cfg_rw() and reads it once more; right only if the waiting byte was
/// kept off the first read (both reads the same, polled keyboard, translation on, the aux
/// interrupt as enable_aux_irq left it). Streaming is switched on again after; interrupts off.
pub fn cfg_check() {
    if !MOUSE.load(Ordering::Relaxed) {
        crate::kprintln!("lsps2 cfg: no PS/2 mouse or touchpad");
        return;
    }
    crate::cpu::cli();
    // SAFETY: i8042 port I/O with interrupts off, as in enable_aux_irq.
    let (left, a, b, on, dropped) = unsafe {
        let before = CFG_LATE;
        let off = aux_cmd(0xF5) == Some(0xFA);
        let mut left = false;
        if off && wait_write() {
            outb(STATUS, 0xD4);
            if wait_write() {
                outb(DATA, 0xF2);
                left = aux_read() == Some(0xFA) && wait_read();
            }
        }
        let a = cfg_rw(|c| c, true, false).map(|x| x.0);
        let b = cfg_rw(|c| c, true, false).map(|x| x.0);
        let on = aux_cmd(0xF4) == Some(0xFA);
        (left, a, b, on, CFG_LATE - before)
    };
    crate::cpu::sti();
    let irq = if AUX_IRQ.load(Ordering::Relaxed) { 0b10 } else { 0 };
    let ok = left && a.is_some() && a == b && dropped == 1 && on && a.map_or(false, |c| c & 0b11 == irq && c & 1 << 6 != 0);
    crate::kprintln!(
        "lsps2 cfg: a mouse byte {}; the config byte read {:#04x}, then {:#04x}, {} kept off it, streaming {}: {}",
        if left { "was left waiting" } else { "never came" },
        a.unwrap_or(0),
        b.unwrap_or(0),
        dropped,
        if on { "on again" } else { "NOT on again" },
        if ok { "OK" } else { "WRONG" }
    );
}

/// True when the i8042 keyboard is on.
pub fn present() -> bool {
    ON.load(Ordering::Relaxed)
}

/// True when a PS/2 mouse or touchpad answered and is streaming.
pub fn mouse_present() -> bool {
    MOUSE.load(Ordering::Relaxed)
}

/// True once the PS/2 mouse or touchpad has sent a packet (the pointer is shown from then on).
pub fn mouse_used() -> bool {
    MOUSE_USED.load(Ordering::Relaxed)
}

/// Enable or disable PS/2 aux mouse event suppression when I2C-HID Precision Touchpad takes over.
/// The i8042 hardware FIFO continues to be drained & discarded so the shared PS/2 keyboard never wedges.
pub fn set_i2c_suppressed(on: bool) {
    // SAFETY: PKT_N is only touched with interrupts off or before sti; reset partial packet state on transition.
    if !on {
        unsafe { PKT_N = 0 };
    }
    I2C_SUPPRESSED.store(on, Ordering::Release);
}

/// True while PS/2 aux pointer events are suppressed in favor of an active I2C-HID touchpad.
pub fn i2c_suppressed() -> bool {
    I2C_SUPPRESSED.load(Ordering::Acquire)
}
