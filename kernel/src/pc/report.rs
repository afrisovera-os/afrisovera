//! `report <ip>[:port]`: the PC tells the owner's main PC how it is doing, over the home
//! network (docs/design/field-report.md).
//!
//! The owner boots AfriSovera on a spare PC whose screen nobody else can see. Typing
//! `report 192.168.1.20` sends ONE plain-text report to `tools/report-receiver.py` on the
//! main PC (port 7700 unless one is given): commit and build, firmware and screen, cores and
//! memory, the Asili device list, every ls* probe, the boot log, and any fault lines.
//!
//! One-way and owner-driven: nothing is sent unless the owner types the command, the
//! connection goes only to the address typed, nothing it receives is read as data or as a
//! command, and nothing is written to any disk.
//!
//! The console log is kept from power-on in two pieces: the boot lines (up to the shell's
//! "AfriSh ready." line, at most 16 KiB) and a ring of the LATEST 16 KiB after them, both fed by
//! the PC's print path (uart.rs). Nothing typed at the shell is ever in the boot lines, so a
//! report without the latest console (`diag` without `full`) holds none of it.

use core::fmt::Write;

#[path = "report_text.rs"]
mod report_text; // the boot lines' end and the Wi-Fi masking, pure (fuzz-host tests/report_text.rs)
use report_text::{contains, local_address, LOCAL_ONLY};
pub use report_text::mask_all;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, Ordering};

pub const PORT: u16 = 7700;
const HEAD_CAP: usize = 16 * 1024;
const TAIL_CAP: usize = 16 * 1024;
const BODY_CAP: usize = 96 * 1024;

static mut HEAD: [u8; HEAD_CAP] = [0; HEAD_CAP];
static mut HEAD_LEN: usize = 0;
/// report_text's OPEN, BANNER_SEEN or CLOSED: whether the boot lines still take console bytes.
static mut HEAD_STATE: u8 = report_text::OPEN;
static mut TAIL: [u8; TAIL_CAP] = [0; TAIL_CAP];
static mut TAIL_TOTAL: usize = 0; // bytes ever written to the ring
static mut BODY: [u8; BODY_CAP] = [0; BODY_CAP];
static mut BODY_LEN: usize = 0;
static mut BODY_CUT: bool = false;
/// While set, console output goes into the report body (a probe's answer), not the log.
static CAPTURE: AtomicBool = AtomicBool::new(false);

/// True while a probe of the field report runs: its output goes to the network (uvc.rs refuses `camera on` then).
pub fn capturing() -> bool {
    CAPTURE.load(Ordering::Relaxed)
}

/// The private console (security-model.md section 12): the runs whose own text was left out, and how many of their
/// lines, for the count line in place of their words. Three apps by name; any further ones share the last row,
/// "other apps".
const PRIVATE_ROWS: usize = 4;
const PRIVATE_NAME_MAX: usize = 24;
/// Each row's app name, copied (a run's name does not outlive the run); length 0 = an unused row.
static mut PRIVATE_NAME: [[u8; PRIVATE_NAME_MAX]; PRIVATE_ROWS] = [[0; PRIVATE_NAME_MAX]; PRIVATE_ROWS];
static mut PRIVATE_NLEN: [usize; PRIVATE_ROWS] = [0; PRIVATE_ROWS];
static mut PRIVATE_LINES: [u32; PRIVATE_ROWS] = [0; PRIVATE_ROWS];
/// A private line has started and not yet ended.
static mut PRIVATE_MID: bool = false;

/// A private run's text went to the screen only (uart.rs, under its print lock): count its lines, keep none of it.
/// A line is counted where it starts, however the print is cut into pieces.
pub fn note_private(app: &str, s: &str) {
    let a = &app.as_bytes()[..app.len().min(PRIVATE_NAME_MAX)];
    let a = if a.is_empty() { &b"an app"[..] } else { a };
    // SAFETY: called only under uart.rs's PRINT_LOCK, so one writer at a time.
    unsafe {
        let names = &mut *addr_of_mut!(PRIVATE_NAME);
        let nlen = &mut *addr_of_mut!(PRIVATE_NLEN);
        let lines = &mut *addr_of_mut!(PRIVATE_LINES);
        let i = match (0..PRIVATE_ROWS).find(|&i| &names[i][..nlen[i]] == a) {
            Some(i) => i,
            None => match (0..PRIVATE_ROWS).find(|&i| nlen[i] == 0) {
                Some(i) if i < PRIVATE_ROWS - 1 => {
                    names[i][..a.len()].copy_from_slice(a);
                    nlen[i] = a.len();
                    i
                }
                _ => {
                    let o = b"other apps";
                    names[PRIVATE_ROWS - 1][..o.len()].copy_from_slice(o);
                    nlen[PRIVATE_ROWS - 1] = o.len();
                    PRIVATE_ROWS - 1
                }
            },
        };
        for b in s.bytes() {
            if !PRIVATE_MID {
                lines[i] = lines[i].saturating_add(1);
                PRIVATE_MID = true;
            }
            if b == b'\n' {
                PRIVATE_MID = false;
            }
        }
    }
}

/// The count lines, in place of the private runs' text: "12 console lines from ngoma.wasm left out: its run is
/// private". Nothing when no run was private.
fn private_counts() {
    // SAFETY: kernel context, from `build` only.
    unsafe {
        let names = &*addr_of!(PRIVATE_NAME);
        let nlen = &*addr_of!(PRIVATE_NLEN);
        let lines = &*addr_of!(PRIVATE_LINES);
        if nlen.iter().all(|&l| l == 0) {
            return;
        }
        let _ = write!(Body, "\n== private runs (their own text is never kept or sent) ==\n");
        for i in 0..PRIVATE_ROWS {
            if nlen[i] > 0 {
                let n = lines[i];
                let name = core::str::from_utf8(&names[i][..nlen[i]]).unwrap_or("an app");
                let _ = write!(Body, "{} console line{} from {} left out: its run is private\n", n, if n == 1 { "" } else { "s" }, name);
            }
        }
    }
}

/// Every console print, from uart.rs (under its print lock, interrupts off): keep it.
pub fn feed(s: &str) {
    // SAFETY: called only under uart.rs's PRINT_LOCK, so one writer at a time.
    unsafe {
        if CAPTURE.load(Ordering::Relaxed) {
            body_put(s.as_bytes());
            return;
        }
        let mut b = s.as_bytes();
        if HEAD_STATE != report_text::CLOSED {
            // the boot lines end with the shell's banner line, however the print was cut into writes
            let head = &mut *addr_of_mut!(HEAD);
            let k = report_text::head_take(head, &mut *addr_of_mut!(HEAD_LEN), &mut *addr_of_mut!(HEAD_STATE), b);
            b = &b[k..];
        }
        let tail = addr_of_mut!(TAIL) as *mut u8;
        for &c in b {
            *tail.add(TAIL_TOTAL % TAIL_CAP) = c;
            TAIL_TOTAL += 1;
        }
    }
}

unsafe fn body_put(b: &[u8]) {
    let room = BODY_CAP - BODY_LEN;
    let n = room.min(b.len());
    let body = addr_of_mut!(BODY) as *mut u8;
    core::ptr::copy_nonoverlapping(b.as_ptr(), body.add(BODY_LEN), n);
    BODY_LEN += n;
    if n < b.len() {
        BODY_CUT = true;
    }
}

/// `write!` into the body (only between captures, so never under the print lock).
struct Body;
impl Write for Body {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        // SAFETY: kernel context, outside any capture: the only writer.
        unsafe { body_put(s.as_bytes()) };
        Ok(())
    }
}

/// The commit this kernel was built from, stamped by build.rs ("unknown" without git).
fn commit() -> &'static str {
    option_env!("AFRI_COMMIT").unwrap_or("unknown")
}

fn commit_date() -> &'static str {
    option_env!("AFRI_COMMIT_DATE").unwrap_or("unknown")
}

fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// `a.b.c.d` or `a.b.c.d:port`.
fn parse(arg: &str) -> Option<([u8; 4], u16)> {
    let (ip, port) = match arg.find(':') {
        Some(i) => (&arg[..i], arg[i + 1..].parse::<u16>().ok().filter(|&p| p != 0)?),
        None => (arg, PORT),
    };
    let mut out = [0u8; 4];
    let mut n = 0;
    for part in ip.split('.') {
        if n == 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        out[n] = part.parse::<u8>().ok()?;
        n += 1;
    }
    if n != 4 || out == [0; 4] || out == [255; 4] || out[0] == 127 || out[0] >= 224 {
        return None;
    }
    Some((out, port))
}

/// The probes, in the order the report lists them. Each only reads.
const PROBES: &[&str] = &[
    "date", "fwinfo", "screeninfo", "cpuinfo", "acpiinfo", "mem", "uptime", "ifconfig",
    "devices", "lsvirtio", "lsusb", "lsps2", "lsnvme", "lsahci", "lside", "lse1000", "lsrtl", "lssd",
    "lshda", "wifi", "hwscan", "usbaddr", "camera", "bt", "wifi status", "wifi diag",
    // the desk's frame times (afriui.md section 29, slice 2: the owner's machine gives the first real figures that
    // decide native by default; `screeninfo` above says what native would choose)
    "desk perf",
];

/// Lines of the console log that look like trouble.
const TROUBLE: &[&str] = &[
    "PANIC", "EXCEPTION", "panicked", "FAIL", "WRONG", "NOT STOPPED", "stuck", "timed out",
    "did not", "could not", "no reply", "not measured",
];

/// Copy the log (`HEAD` then the `TAIL` ring in order) through `f`, a line at a time.
unsafe fn log_lines(mut f: impl FnMut(&[u8])) {
    let head = &*addr_of!(HEAD);
    for l in head[..HEAD_LEN].split(|&c| c == b'\n') {
        f(l);
    }
    let tail = &*addr_of!(TAIL);
    let total = TAIL_TOTAL;
    let start = total.saturating_sub(TAIL_CAP);
    let mut line = [0u8; 256];
    let mut n = 0;
    for i in start..total {
        let c = tail[i % TAIL_CAP];
        if c == b'\n' || n == line.len() {
            f(&line[..n]);
            n = 0;
            if c == b'\n' {
                continue;
            }
        }
        line[n] = c;
        n += 1;
    }
    if n > 0 {
        f(&line[..n]);
    }
}



/// The report, built into BODY for `to` (an address and port, or None: saved to the USB stick); its length.
/// `latest`: include the latest console (what was typed lately). `report` and `report save` do, as before; `diag`
/// leaves it out unless the person adds `full` at the machine (the architect's verdict, 21 Nov 2026).
fn build(to: Option<([u8; 4], u16)>, latest: bool) -> usize {
    // SAFETY: kernel context; the report statics are touched only here and in `feed`.
    unsafe {
        BODY_LEN = 0;
        BODY_CUT = false;
        let mac = crate::virtio_core::net_mac();
        let me = crate::virtio_core::dhcp_ip();
        let _ = write!(
            Body,
            "AFRISOVERA FIELD REPORT 1\n\
             commit: {} ({})\n\
             build: {} x86_64 UEFI (mansa-pc)\n",
            commit(), commit_date(), profile()
        );
        if crate::virtio_core::net_present() {
            let _ = write!(
                Body,
                "from: {}.{}.{}.{} mac {:02x}:{:02x}:{:02x}:--:--:-- ({})\n",
                me[0], me[1], me[2], me[3], mac[0], mac[1], mac[2], crate::nic::short()
            );
        } else {
            let _ = write!(Body, "from: no active network card\n");
        }
        match to {
            Some((ip, port)) => {
                let _ = write!(Body, "to: {}.{}.{}.{}:{}\n", ip[0], ip[1], ip[2], ip[3], port);
            }
            None => {
                let _ = write!(Body, "to: the USB stick AfriSovera started from (report save)\n");
            }
        }
        let _ = write!(
            Body,
            "cores: {} (ACPI)   memory: {} MiB\n",
            crate::acpi::cores(), crate::frame::total_frames() * 4 / 1024
        );
        for p in PROBES {
            let _ = write!(Body, "\n== {} ==\n", p);
            CAPTURE.store(true, Ordering::Relaxed);
            crate::shell::exec(p);
            CAPTURE.store(false, Ordering::Relaxed);
        }
        let _ = write!(Body, "\n== trouble lines in the console log ==\n");
        let mut hits = 0;
        log_lines(|l| {
            if hits < 60 && TROUBLE.iter().any(|t| contains(l, t)) {
                body_put(l);
                body_put(b"\n");
                hits += 1;
            }
        });
        if hits == 0 {
            let _ = write!(Body, "(none)\n");
        }
        let _ = write!(
            Body,
            "(a kernel panic stops the PC, so it cannot be sent afterwards: photograph that screen)\n"
        );
        private_counts();
        let head_len = HEAD_LEN;
        let total = TAIL_TOTAL;
        let _ = write!(Body, "\n== boot log (the first {} bytes since power-on) ==\n", head_len);
        body_put(&(&*addr_of!(HEAD))[..head_len]);
        if total > 0 && !latest {
            let _ = write!(Body, "\n== latest console: left out (`diag on <address> full` sends it) ==\n");
        }
        if total > 0 && latest {
            let shown = total.min(TAIL_CAP);
            let _ = write!(
                Body,
                "\n== latest console (the last {} of {} bytes after the boot log) ==\n",
                shown, total
            );
            let tail = &*addr_of!(TAIL);
            for i in total - shown..total {
                body_put(&[tail[i % TAIL_CAP]]);
            }
        }
        if BODY_CUT {
            BODY_LEN = BODY_CAP - 64;
            let _ = write!(Body, "\n[report cut at {} KiB]\n", BODY_CAP / 1024);
        }
        // no full MAC, no network name, no passphrase prompt (report_text.rs; fuzzed in fuzz-host)
        mask_all(&mut (&mut *addr_of_mut!(BODY))[..BODY_LEN]);
        let n = BODY_LEN;
        let _ = write!(Body, "\n== end of report ({} bytes before this line) ==\n", n);
        BODY_LEN
    }
}

/// The shell command.
pub fn command(arg: &str) {
    let arg = arg.trim();
    if arg == "save" {
        crate::kprintln!("[report] collecting this PC's details ...");
        let len = build(None, true);
        // SAFETY: the body is finished; nothing writes it while it is saved.
        let body = unsafe { &(&*addr_of!(BODY))[..len] };
        crate::kprintln!("[report] {} bytes ready, saving to the USB stick AfriSovera started from", len);
        crate::esp::report_save(body);
        return;
    }
    let (ip, port) = match parse(arg) {
        Some(d) if !arg.is_empty() => d,
        _ => {
            crate::kprintln!("report: give this PC's details to your main PC, one of two ways.");
            crate::kprintln!("  On Wi-Fi or a network cable to the home router:");
            crate::kprintln!("    1. on the main PC run tools/report-receiver.py; it shows its address");
            crate::kprintln!("    2. here type   report <that address>   e.g.  report 192.168.1.20");
            crate::kprintln!("       (port {} unless you add one: report 192.168.1.20:7701)", PORT);
            crate::kprintln!("  Without LAN reach (phone hotspot or offline):");
            crate::kprintln!("    1. here type   report save   (written to the USB stick AfriSovera started from)");
            crate::kprintln!("    2. plug the stick into the main PC and run tools/report-from-stick.bat");
            crate::kprintln!("  nothing is sent anywhere else, and nothing comes back in.");
            crate::kprintln!("  The report includes the last screen of text: don't send or save it right after typing anything private.");
            return;
        }
    };
    if !local_address(ip) {
        crate::kprintln!("report: NOT SENT: {}", LOCAL_ONLY);
        return;
    }
    if !crate::virtio_core::net_present() {
        crate::kprintln!("report: no active network card; connect Wi-Fi or plug a cable (lse1000, lsrtl and lsusb show what is there)");
        return;
    }
    if crate::virtio_core::report_lease().is_none() {
        crate::kprintln!("report: this PC has no IP address yet. Connect Wi-Fi or plug in the network cable.");
        return;
    }
    crate::kprintln!("[report] collecting this PC's details ...");
    let len = build(Some((ip, port)), true);
    send(ip, port, len);
}

/// Send the report `build` just made (its first `len` bytes) to `ip`:`port`, and say how it went. True when it was
/// received. Every send goes through a fresh `build`, so the masking always applies and the console is as it is now.
pub fn send(ip: [u8; 4], port: u16, len: usize) -> bool {
    if !local_address(ip) {
        // the entry points refuse first; this is the last line, so no caller can send off the local network
        crate::kprintln!("report: NOT SENT: {}", LOCAL_ONLY);
        return false;
    }
    // SAFETY: the body is finished; nothing writes it while it is being sent.
    let body = unsafe { &(&*addr_of!(BODY))[..len] };
    crate::kprintln!("[report] {} bytes ready, sending to {}.{}.{}.{}:{}", len, ip[0], ip[1], ip[2], ip[3], port);
    use crate::virtio_core::ReportErr as E;
    match crate::virtio_core::report_send(ip, port, body) {
        Ok(r) => {
            crate::kprintln!(
                "[report] SENT {} bytes to {}.{}.{}.{}:{} in {} segments ({} resent), {} ms{}",
                len, ip[0], ip[1], ip[2], ip[3], port, r.segments, r.retransmits, r.ms,
                if r.closed { "" } else { " (the close was not answered; the report was received)" }
            );
            true
        }
        Err(e) => {
            crate::kprint!("report: NOT SENT: ");
            match e {
                E::NoCard => crate::kprintln!("no active network card"),
                E::NoLease => crate::kprintln!("this PC has no IP address (connect Wi-Fi or plug a cable)"),
                E::NoRoute => crate::kprintln!("that address is on another network and the router gave no gateway"),
                E::NoArp(h) => crate::kprintln!(
                    "nobody at {}.{}.{}.{} answered. Is that the right address, on the same router?",
                    h[0], h[1], h[2], h[3]
                ),
                E::Refused => crate::kprintln!(
                    "{}.{}.{}.{} is there but nothing listens on port {}; start tools/report-receiver.py first",
                    ip[0], ip[1], ip[2], ip[3], port
                ),
                E::NoAnswer => crate::kprintln!(
                    "{}.{}.{}.{} never answered; its firewall may block Python (allow it on private networks)",
                    ip[0], ip[1], ip[2], ip[3]
                ),
                E::Stalled(n) => crate::kprintln!("the receiver stopped answering after {} of {} bytes", n, len),
                E::Reset(n) => crate::kprintln!("the receiver closed the connection after {} of {} bytes", n, len),
            }
            false
        }
    }
}

/// How often `diag on` sends, unless the person says `every <seconds>`; and the longest it stays on.
const DIAG_EVERY_S: u64 = 300;
const DIAG_FOR_S: u64 = 30 * 60;

/// Ctrl+C typed since the last look (the console ring: the serial line and the keyboards both feed it).
fn ctrl_c() -> bool {
    let mut hit = false;
    while let Some(b) = crate::uart::getc() {
        if b == 3 {
            hit = true;
        }
    }
    hit
}

/// `diag send <address> [full]`, `diag on <address> [full] [every <seconds>]` (DIAG_REMOTE_PLAN.md, the architect's
/// verdict of 21 Nov 2026): this PC's report pushed to tools/report-receiver.py, never a listener. `diag on` sends
/// again every few minutes, on screen, until Ctrl+C, 30 minutes or a reboot. The latest console goes only with `full`.
pub fn diag(arg: &str) {
    let mut words = arg.split_whitespace();
    let verb = words.next().unwrap_or("");
    let target = words.next().and_then(parse);
    let mut full = false;
    let mut every = DIAG_EVERY_S;
    let mut bad = false;
    while let Some(w) = words.next() {
        match w {
            "full" => full = true,
            "every" => match words.next().and_then(|n| n.parse::<u64>().ok()) {
                Some(n) if (5..=3600).contains(&n) => every = n,
                _ => bad = true,
            },
            _ => bad = true,
        }
    }
    let Some((ip, port)) = target.filter(|_| (verb == "send" || verb == "on") && !bad) else {
        crate::kprintln!("diag: send this PC's details to the team's main PC (tools/report-receiver.py), on screen.");
        crate::kprintln!("  diag send <address>        once, e.g.  diag send 192.168.1.20");
        crate::kprintln!("  diag on <address>          again every {} minutes until Ctrl+C or {} minutes", DIAG_EVERY_S / 60, DIAG_FOR_S / 60);
        crate::kprintln!("  add  full  to include the latest screen text (what was typed lately); add  every <seconds>");
        crate::kprintln!("  (5 to 3600) to send more or less often. Nothing listens here and nothing comes back in.");
        return;
    };
    if !local_address(ip) {
        crate::kprintln!("diag: NOT SENT: {}", LOCAL_ONLY);
        return;
    }
    if !crate::virtio_core::net_present() {
        crate::kprintln!("diag: no active network card; connect Wi-Fi or plug a cable (lse1000, lsrtl and lsusb show what is there)");
        return;
    }
    if crate::virtio_core::report_lease().is_none() {
        crate::kprintln!("diag: this PC has no IP address yet. Connect Wi-Fi or plug in the network cable.");
        return;
    }
    let what = if full { "with the latest screen text" } else { "without the latest screen text" };
    if verb == "send" {
        crate::kprintln!("[diag] collecting this PC's details ({}) ...", what);
        let len = build(Some((ip, port)), full);
        send(ip, port, len);
        return;
    }
    let until = crate::timer::deadline_us(DIAG_FOR_S * 1_000_000);
    if until.is_none() {
        crate::kprintln!("diag on: the clock's rate is not known yet, so it cannot time its sends; use diag send");
        return;
    }
    crate::kprintln!(
        "[diag] ON: this PC's details go to {}.{}.{}.{}:{} every {} s ({}), until Ctrl+C or {} minutes",
        ip[0], ip[1], ip[2], ip[3], port, every, what, DIAG_FOR_S / 60
    );
    let mut sent = 0u32;
    let mut tries = 0u32;
    loop {
        tries += 1;
        crate::kprintln!("[diag] send {} ...", tries);
        let len = build(Some((ip, port)), full);
        if send(ip, port, len) {
            sent += 1;
        }
        let next = crate::timer::deadline_us(every * 1_000_000);
        loop {
            if ctrl_c() {
                crate::kprintln!("[diag] OFF: stopped by Ctrl+C after {} send(s), {} received", tries, sent);
                return;
            }
            if crate::timer::past(until) {
                crate::kprintln!("[diag] OFF: {} minutes are up after {} send(s), {} received", DIAG_FOR_S / 60, tries, sent);
                return;
            }
            if crate::timer::past(next) {
                break;
            }
            crate::timer::sleep_ms(100);
        }
    }
}

/// Save a masked hardware report from the Settings GUI onto the boot USB stick (`\AFREPORT\<n>.TXT`).
pub fn gui_save_usb() -> &'static str {
    crate::kprintln!("[report] collecting this PC's details for USB save ...");
    let len = build(None, true);
    // SAFETY: build() completed above and nothing else accesses BODY concurrently on this core.
    let body = unsafe { &(&*addr_of!(BODY))[..len] };
    if crate::esp::report_save(body) {
        "Saved hardware report to USB (\\AFREPORT)"
    } else {
        "USB save failed (check Terminal log)"
    }
}

/// Push a masked hardware report from the Settings GUI over LAN/Wi-Fi to `tools/report-receiver.py`.
pub fn gui_send_lan(arg: &str) -> &'static str {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return "Type main PC IP first, or Save USB";
    }
    let Some((ip, port)) = parse(trimmed) else {
        return "Invalid IP (type e.g. 192.168.1.20)";
    };
    if !local_address(ip) {
        return "Local LAN IP only (192.168.x.x / 10.x.x.x)";
    }
    if !crate::virtio_core::net_present() || crate::virtio_core::report_lease().is_none() {
        return "Connect to Wi-Fi first (need local IP)";
    }
    crate::kprintln!("[report] collecting this PC's details for GUI send ...");
    let len = build(Some((ip, port)), false);
    if send(ip, port, len) {
        "Sent hardware report to main PC!"
    } else {
        "Send failed (check receiver and IP)"
    }
}
