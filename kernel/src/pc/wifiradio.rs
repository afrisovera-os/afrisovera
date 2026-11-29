//! The Wi-Fi radio under the station on a real PC (W4b; pc/main.rs builds this file as `air`). The test image builds
//! pc/wifisim.rs in its place, with the same interface.
//!
//! W6: the Intel 7265 driver (pc/iwm.rs) behind it. Nothing at boot: `probe` still finds no radio, so a cable or
//! nothing stays the PC's network card. After `wifi up` succeeds, `attach` gives the station this radio for
//! `wifi scan` and `wifi status` only (wifinet.rs `attach_radio`), and `wifi down` takes it away.
//!
//! This radio only listens (the architect's W6 verdict, Q1): `tx`, `join` and `associated` refuse, and the scan it
//! starts is passive (iwm_cmd.rs checks the request's bytes before it is sent).

use crate::wlan::frame::{BssInfo, Mac};
use crate::wlan::mlme::Radio;

/// A cable wins over Wi-Fi on a real PC: Wi-Fi is the card only when there is no wired one.
pub const PREFERRED: bool = false;
pub const DESCRIBE: &str = "Wi-Fi";
pub const SHORT: &str = "wifi";

pub struct Air {
    own: Mac,
    /// the last popped frame's signal (dBm) and channel
    signal: i8,
    channel: u8,
}

impl Air {
    /// The radio at start-up: none (the chip is brought up only by `wifi up`, never at boot).
    pub fn probe() -> Option<Air> {
        None
    }

    /// The radio once `wifi up` has brought the chip up: its own address from the NVM.
    pub fn attach() -> Option<Air> {
        crate::iwm::mac().map(|own| Air { own, signal: 0, channel: 0 })
    }

    /// Time moves (ms since power-on): the chip's receive ring is read (from a command, interrupts on).
    pub fn tick(&mut self, _now: u64) {
        crate::iwm::poll();
    }

    /// The next received frame, into `dst`.
    pub fn pop(&mut self, dst: &mut [u8]) -> Option<usize> {
        let (n, signal, channel) = crate::iwm::pop(dst)?;
        self.signal = signal.clamp(-128, 127) as i8;
        self.channel = channel.min(255) as u8;
        Some(n)
    }

    /// The last popped frame's signal and channel.
    pub fn meta(&self) -> (i8, u8) {
        (self.signal, self.channel)
    }

    /// Is the chip's scan still running?
    pub fn scan_running(&self) -> bool {
        crate::iwm::scan_running()
    }

    /// More lines for `wifi status`.
    pub fn status_line(&self) {}

    /// Exact step that failed in the last `join` call, if any.
    pub fn join_err(&self) -> Option<&'static str> {
        crate::iwm::last_join_err()
    }
}

impl Radio for Air {
    fn mac(&self) -> Mac {
        self.own
    }
    fn tx(&mut self, f: &[u8]) -> bool {
        crate::iwm::tx(f)
    }
    fn start_scan(&mut self) -> bool {
        match crate::iwm::scan_start() {
            Ok(_) => true,
            Err(why) => {
                crate::kprintln!("wifi scan: {}", why);
                false
            }
        }
    }
    fn join(&mut self, b: &BssInfo) -> bool {
        crate::iwm::join(b)
    }
    fn associated(&mut self, b: &BssInfo, aid: u16) -> bool {
        crate::iwm::associated(b, aid)
    }
    fn leave(&mut self) {
        crate::iwm::leave();
    }
}

pub fn sim_ap_active() -> bool {
    false
}

pub fn sim_ap_wire_test(
    _ap: &mut crate::wlan::ap::ApHost,
    pass: &mut [u8],
    _ssid: &[u8],
    _ch: u8,
    _fill_rng: &mut dyn FnMut(&mut [u8]) -> bool,
) -> Result<(), &'static str> {
    crate::wlan::crypto::wipe(pass);
    Err("no simulated AP radio in normal build")
}
