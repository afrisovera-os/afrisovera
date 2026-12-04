//! The desk's words, by id, in each language (LANGUAGES_PLAN.md in the OS notes; afriui.md section 27).
//!
//! Every string a person reads on the desk has an id here (`Msg`) and an English text. The drawing code asks for
//! `t(id)` or `fill(id, args, line)`, never a literal, so another language is one more table and no drawing change.
//!
//! - Sentences are whole, with numbered gaps `{0}` `{1}` `{2}`, so a language can put a number wherever its grammar
//!   wants. A gap that has no argument is left out; a `{` not followed by a digit and `}` is drawn as itself.
//! - What stays English on purpose: the `[desk]` serial lines and shell output (tests grade them), command words,
//!   file names, and the names AfriSovera, Mansa, Tonga and Nia.
//! - Static tables in .rodata: no heap, nothing parsed at run time.
//!
//! Stage 1 added the ids with English only (the desk drew exactly the pixels it drew before). Stage 2 adds the
//! switch (Settings, `desk lang <code>`, kept in afrisovera.conf) and Twi, every Twi string a Draft until a fluent
//! speaker checks it.

use core::sync::atomic::{AtomicU8, Ordering};
use super::locale::Form;

/// Is a string checked by a fluent speaker, or a machine draft? Every non-English string carries one.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Machine-drafted: Settings shows an ochre "draft" mark beside the language until a speaker checks it.
    Draft,
    /// Read and corrected by a fluent speaker (their initials and the date in a comment beside it).
    Checked,
}

/// The languages the desk can speak. The order is the order of the Settings chip.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang {
    En = 0,
    Tw = 1,
    Es = 2,
    Fr = 3,
    Pt = 4,
    Id = 5,
    De = 6,
    Tr = 7,
    /// Hindi, Marathi and Nepali (stage 7): Devanagari, shaped by the desk since C3 and C3b.
    Hi = 8,
    Mr = 9,
    Ne = 10,
    /// The test language (stage 6): pseudo-English that shows what skipped the catalogue. Never in LANGS, so never
    /// in Settings' list or `desk lang`'s codes; reached only by `desk lang qps`, and never saved.
    Qps = 255,
}

pub const LANGS: [Lang; 11] = [
    Lang::En, Lang::Tw, Lang::Es, Lang::Fr, Lang::Pt, Lang::Id, Lang::De, Lang::Tr, Lang::Hi, Lang::Mr, Lang::Ne,
];

/// Which way a language's text and the desk run (for the scripts engineer's mirrored desk, SHAPING_PLAN.md C2).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Ltr,
    Rtl,
}

#[allow(dead_code)]
impl Lang {
    /// The ISO 639 code, as written in afrisovera.conf and typed in `desk lang <code>`.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Tw => "tw",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::Pt => "pt",
            Lang::Id => "id",
            Lang::De => "de",
            Lang::Tr => "tr",
            Lang::Hi => "hi",
            Lang::Mr => "mr",
            Lang::Ne => "ne",
            Lang::Qps => "qps",
        }
    }
    /// The language's name in itself, as the Settings chip shows it.
    #[allow(dead_code)]
    pub fn own_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Tw => "Twi",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::Pt => "Português",
            Lang::Id => "Bahasa Indonesia",
            Lang::De => "Deutsch",
            Lang::Tr => "Türkçe",
            Lang::Hi => "\u{0939}\u{093F}\u{0928}\u{094D}\u{0926}\u{0940}",
            Lang::Mr => "\u{092E}\u{0930}\u{093E}\u{0920}\u{0940}",
            Lang::Ne => "\u{0928}\u{0947}\u{092A}\u{093E}\u{0932}\u{0940}",
            Lang::Qps => "qps (test)",
        }
    }
    /// Left to right for every language so far; Arabic, Urdu and Persian will say Rtl when they join the catalogue.
    pub fn dir(self) -> Dir {
        match self {
            Lang::En | Lang::Tw | Lang::Es | Lang::Fr | Lang::Pt | Lang::Id | Lang::De | Lang::Tr | Lang::Hi | Lang::Mr | Lang::Ne
            | Lang::Qps => Dir::Ltr,
        }
    }
    pub fn from_code(c: &str) -> Option<Lang> {
        LANGS.iter().copied().find(|l| l.code() == c)
    }
    /// The next language in the Settings chip's order, round to the first.
    pub fn next(self) -> Lang {
        if self == Lang::Qps {
            return Lang::En;
        }
        LANGS[(self as usize + 1) % LANGS.len()]
    }
    /// The test language: never listed, never saved, its safety words drawn in pseudo form.
    pub fn is_test(self) -> bool {
        self == Lang::Qps
    }
}

static CUR: AtomicU8 = AtomicU8::new(Lang::En as u8);

/// The language the desk draws in now.
pub fn current() -> Lang {
    let v = CUR.load(Ordering::Relaxed);
    if v == Lang::Qps as u8 {
        return Lang::Qps;
    }
    LANGS.iter().copied().find(|l| *l as u8 == v).unwrap_or(Lang::En)
}

/// Choose the language the desk draws in (the caller redraws).
pub fn set(l: Lang) {
    CUR.store(l as u8, Ordering::Relaxed);
}

macro_rules! catalogue {
    ($($id:ident = $en:literal,)*) => {
        /// One id for every string a person reads on the desk.
        #[allow(dead_code)]
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum Msg { $($id,)* }
        /// How many ids there are.
        pub const COUNT: usize = [$(Msg::$id),*].len();
        /// The ids' names, for `desk lang` and the speakers' sheet.
        #[allow(dead_code)]
        pub const IDS: [&str; COUNT] = [$(stringify!($id)),*];
        /// The English text of every id: the source every other language translates, and the fallback.
        pub static EN: [&str; COUNT] = [$($en),*];
        /// Every id in order, so a check can walk them.
        pub const ALL: [Msg; COUNT] = [$(Msg::$id),*];
    };
}

catalogue! {
    // the window names (the title bar, the Circle's tiles)
    AppFiles = "Files",
    AppTerminal = "Terminal",
    AppSettings = "Settings",
    AppAbout = "About",
    AppCell = "Cell",
    // Settings
    SetDisplay = "Display",
    SetPixels = "{0} x {1} logical pixels",
    SetScale = "Scale",
    SetScaleAuto = "Auto",
    SetLook = "Look",
    SetLookCut = "Cut",
    SetLookRound = "Round",
    SetLookGlass = "Glass",
    SetInput = "Input",
    SetPointer = "Pointer",
    SetTouch = "Touch",
    SetDesktop = "Desktop",
    SetWallpaper = "Monument wallpaper",
    SetClock24 = "24-hour clock",
    SetMotion = "Motion",
    SetNetwork = "Network",
    SetNoDevice = "No network device",
    SetNoAddress = "Link up, no address yet",
    SetConnected = "   Connected  {0}",
    SetSystem = "System",
    SetCores = "one:{0#} core, {1} memory|other:{0#} cores, {1} memory",
    SetBooted = "one:Booted {0#} time, up {1} s|other:Booted {0#} times, up {1} s",
    // About
    AboutMotto = "Own your device - own your future",
    AboutKernel = "Kernel",
    AboutDesktop = "Desktop",
    AboutDevice = "Device",
    AboutMemory = "Memory",
    AboutKernelIs = "Mansa microkernel, Rust",
    AboutDesktopIs = "Tonga, Sovereign UI",
    AboutArm = "ARM64 (phone)",
    AboutPc = "x86-64 (PC)",
    AboutDeviceIs = "one:{0}, {1#} core|other:{0}, {1#} cores",
    AboutMemoryIs = "{0}, up {1} s",
    // Files
    FilesName = "Name",
    FilesSize = "Size",
    FilesNone = "No files yet",
    FilesBytes = "one:{0#} byte|other:{0#} bytes",
    FilesWasm = "WebAssembly program",
    FilesRunIt = "Run it from Terminal:",
    FilesBinary = "Binary data",
    FilesSelect = "Select a file",
    // Files' Open and Delete (OPEN_WITH_PLAN.md, 22 Nov); English only for now
    FilesOpen = "Open",
    FilesDelete = "Delete",
    FilesLeftOver = "left over",
    FilesUsed = "one:{0} of {1#} file used|other:{0} of {1#} files used",
    FilesNoApp = "No app opens {0} files yet",
    FilesNoEnding = "No app opens this file: it has no .md, .csv or .txt ending",
    FilesDamaged = "{0} was damaged by a power cut; not opened",
    FilesNotAvailable = "{0} is not available",
    FilesBusy = "Not opened: the shell is busy",
    FilesNameBad = "This file's name cannot be opened",
    FilesDeleteAsk = "Press Delete again to delete {0}",
    FilesDeleted = "Deleted {0}",
    FilesSystem = "{0} is the system's file; not deleted",
    // the clock and power on the Spine and the bar
    ClockUtc = "UTC",
    PowerAc = "AC",
    // the Circle
    CircleNoNet = "No network",
    CircleNoAddress = "Link up, no address",
    CircleSummary = "one:{0},  {1},  {2#} file|other:{0},  {1},  {2#} files",
    CircleDevice = "This device",
    CircleUp = "Up {0} s.  Super or Esc closes the Circle.",
    // notices and the title bar
    NotesTitle = "Notifications",
    NotesNone = "Nothing new",
    NoteWelcome = "Welcome to AfriSovera",
    TitleUnsigned = "unsigned",
    TitleAnyway = "Close anyway",
    // the language switch (stage 2)
    SetLanguage = "Language",
    SetDraft = "draft",
    // the Terminal scrolled back (afriui.md section 28; the owner's HP, 14 Nov)
    TermBack = "one:{0#} line back, any key returns|other:{0#} lines back, any key returns",
    // the power panel on the Spine (the owner's HP, 14 Nov: no way to shut down from the desk); English only for now
    PowerTitle = "Power",
    PowerOff = "Shut down",
    PowerRestart = "Restart",
    PowerOffAsk = "Shut down now?",
    PowerRestartAsk = "Restart now?",
    PowerUnsaved = "Open apps close without saving.",
    // the Circle's app tiles (afriui.md section 32)
    CircleBusy = "The Terminal is busy; try again soon.",
    PowerCancel = "Cancel",
    // the trial mark on the Spine (safe updates U4, the architect's note 1, 15 Nov): a new version on trial saves nothing
    TrialMark = "TRIAL",
    TrialPhrase = "TRIAL unsaved",
    TrialNotice = "Trial: nothing you change is saved until version {0} is kept (updatekeep).",
    // Hardware Speed Adviser (SC-7a): Settings mode row and non-modal pressure prompt
    SetSpeedMode = "Speed mode",
    SpeedPeak = "Peak Speed",
    SpeedTogether = "Run All Together",
    AdviserTitle = "Speed: {0}% RAM, {1} ms",
    AdviserBody = "Pause idle apps?",
    // Sovereign Cloud control sub-panel (SC-6 / SC-7b, Settings -> Cloud)
    SetCloud = "Cloud",
    CloudTitle = "Cloud",
    CloudBack = "Back",
    CloudEnable = "Cloud mode",
    CloudPeers = "Active peers: {0}",
    CloudServices = "Services",
    CloudAiWorker = "AI worker",
    CloudAiJobs = "AI jobs: {0}",
    CloudSvcHost = "AfriHost",
    CloudSvcWall = "AfriWall",
    CloudSvcLink = "AfriLink",
    CloudSvcSync = "AfriSync",
    CloudOn = "Active",
    CloudOff = "Off",
    CloudStandby = "Ready",
    CloudSetup = "Setup Server",
    CloudSetupTitle = "Setup Server",
    CloudConfirm = "Confirm",
    CloudCancel = "Cancel",
    CloudRollback = "Rollback",
    CloudSetupPreview = "Preview ready (0 writes)",
    CloudSetupApplied = "Applied atomically",
    CloudSetupRolledBack = "Rolled back safely",
    CloudSetupRefused = "Refused (read-only)",
    CloudTabOverview = "Overview",
    CloudTabPairSync = "Pair",
    CloudTabWebMail = "Web",
    CloudTabNetAi = "Net & AI",
    CloudPairNow = "Pair New PC",
    CloudSyncNow = "Sync Storage",
    CloudOpenMail = "Open Webmail",
    CloudSvcSpot = "AfriSpot",
    CloudQueued = "Queued for shell prompt",
    CloudBusy = "Close running app first",
    CloudAiStatus = "AI Cluster",
    CloudMailStatus = "Check Mail",
    // W17-D desktop utilities
    ShotSaved = "Saved {0}",
    ShotNone = "Open the desktop first",
    RecBadgeShort = "REC",
    KaziTitle = "Kazi Tasks",
    KaziAll = "All",
    KaziOpen = "Open",
    KaziDone = "Done",
    KaziNone = "No tasks yet",
    KaziClose = "Close",
    PichaTitle = "Picha",
    PichaBrush = "Brush",
    PichaBox = "Box",
    PichaRedact = "Redact",
    PichaFlipShort = "FlipH",
    PichaInvertShort = "Inv",
    PichaSave = "Save",
    PichaClose = "Close",
    PichaSaved = "Saved {0}",
    CloudSvcVpn = "AfriVPN",
    AfrifindLocked = "Device locked",
    // W18-C AfriSovera Studio IDE
    StudioTitle = "AfriSovera Studio",
    StudioBuildShort = "Build",
    StudioRunShort = "Run",
    StudioSave = "Save",
    StudioClose = "Close",
    StudioOutShort = "Output",
    StudioReady = "Ready",
    // W18-D Kazi CRUD & Files search
    KaziAddShort = "+ Add",
    KaziHintShort = "New task",
    FilesSearchShort = "Search",
}

/// The text of an id in the current language (English when the language has no text for it yet).
pub fn t(m: Msg) -> &'static [u8] {
    text_in(current(), m)
}

/// Safety words (the architect's condition 1, 13 Nov): what a person relies on to stay safe. A language shows its
/// own words for these only when a fluent speaker has checked them; until then the desk draws the English. Camera,
/// permission and password prompts, and the update trial notices join this list as they join the catalogue.
pub const SAFETY: [Msg; 13] = [
    Msg::TitleUnsigned,
    Msg::TitleAnyway,
    Msg::SetDraft,
    // the power panel's words that confirm or warn: a draft must never be what someone reads before switching off or
    // losing work (the architect, 14 Nov). PowerTitle and PowerCancel need not be.
    Msg::PowerOffAsk,
    Msg::PowerRestartAsk,
    Msg::PowerUnsaved,
    Msg::PowerOff,
    Msg::PowerRestart,
    // the trial mark (safe updates U4, 15 Nov): what tells a person their work is not being saved
    Msg::TrialMark,
    Msg::TrialPhrase,
    Msg::TrialNotice,
    // SC-9 cloud server commit & rollback actions
    Msg::CloudConfirm,
    Msg::CloudRollback,
];

pub fn is_safety(m: Msg) -> bool {
    SAFETY.iter().any(|&s| s == m)
}

/// A language's own entry for an id, before any fallback: ("", Draft) when it has none.
fn entry(l: Lang, m: Msg) -> (&'static str, Status) {
    match l {
        Lang::En => (EN[m as usize], Status::Checked),
        Lang::Tw => TW[m as usize],
        Lang::Es => ES[m as usize],
        Lang::Fr => FR[m as usize],
        Lang::Pt => PT[m as usize],
        Lang::Id => ID[m as usize],
        Lang::De => DE[m as usize],
        Lang::Tr => TR[m as usize],
        Lang::Hi => HI[m as usize],
        Lang::Mr => MR[m as usize],
        Lang::Ne => NE[m as usize],
        Lang::Qps => QPS[m as usize],
    }
}

/// The text of an id in a given language, falling back to English: when the language has no text yet, and for a
/// safety word that is still a draft.
pub fn text_in(l: Lang, m: Msg) -> &'static [u8] {
    source(l, m).1
}

/// The text of an id in language `l` and the language it really is in: English when `l` has no text yet, and for a
/// safety word that is still a draft (all its plural forms share one status, so one Draft form means English).
/// Numbers and plural forms follow the language of the text, so an English fallback reads as English throughout.
pub fn source(l: Lang, m: Msg) -> (Lang, &'static [u8]) {
    let (own, st) = entry(l, m);
    if own.is_empty() || (is_safety(m) && st != Status::Checked && !l.is_test()) {
        (Lang::En, EN[m as usize].as_bytes())
    } else {
        (l, own.as_bytes())
    }
}

/// A language's table, indexed by id, from a list of (id, text, status): an id the list leaves out is "" (shown in
/// English and counted). Built at compile time.
const fn table(pairs: &[(Msg, &'static str, Status)]) -> [(&'static str, Status); COUNT] {
    let mut t = [("", Status::Draft); COUNT];
    let mut i = 0;
    while i < pairs.len() {
        t[pairs[i].0 as usize] = (pairs[i].1, pairs[i].2);
        i += 1;
    }
    t
}

use self::Status::Draft;

/// Twi (Akan, Asante), drafted by machine on 13 Nov 2026. Every string is a Draft until a fluent speaker reads it;
/// a checked one becomes `Checked` with the checker's initials and the date in a comment. Product names, the
/// architecture names and UTC stay as they are; am, pm and AC are left out (shown in English) until a speaker says
/// what the clock and the plug should read.
static TW: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Nkrataa", Draft),
    (Msg::AppTerminal, "Terminal", Draft),
    (Msg::AppSettings, "Nhyehyɛe", Draft),
    (Msg::AppAbout, "Ɛho nsɛm", Draft),
    (Msg::AppCell, "Cell", Draft),
    (Msg::SetDisplay, "Hwɛbea", Draft),
    (Msg::SetPixels, "{0} x {1} pixels", Draft),
    (Msg::SetInput, "Nhyɛmu", Draft),
    (Msg::SetPointer, "Pointa", Draft),
    (Msg::SetTouch, "Nsa ka", Draft),
    (Msg::SetDesktop, "Adwumayɛ pon", Draft),
    (Msg::SetWallpaper, "Nkaedum mfoni", Draft),
    (Msg::SetClock24, "Dɔnhwerew 24", Draft),
    (Msg::SetMotion, "Nkankɔ", Draft),
    (Msg::SetNetwork, "Nkitahodi", Draft),
    (Msg::SetNoDevice, "Nkitahodi afiri biara nni hɔ", Draft),
    (Msg::SetNoAddress, "Ɛkeka ho, nanso address nni hɔ", Draft),
    (Msg::SetConnected, "   Ɛkeka ho  {0}", Draft),
    (Msg::SetSystem, "Sistem", Draft),
    (Msg::SetCores, "Core {0}, memory {1}", Draft),
    (Msg::SetBooted, "Wɔabue no mpɛn {0}, ɛreyɛ adwuma {1} s", Draft),
    (Msg::AboutMotto, "Wo afiri yɛ wo dea, wo daakye yɛ wo dea", Draft),
    (Msg::AboutKernel, "Kernel", Draft),
    (Msg::AboutDesktop, "Adwumayɛ pon", Draft),
    (Msg::AboutDevice, "Afiri", Draft),
    (Msg::AboutMemory, "Memory", Draft),
    (Msg::AboutKernelIs, "Mansa microkernel, Rust", Draft),
    (Msg::AboutDesktopIs, "Tonga, Sovereign UI", Draft),
    (Msg::AboutArm, "ARM64 (fon)", Draft),
    (Msg::AboutPc, "x86-64 (kɔmputa)", Draft),
    (Msg::AboutDeviceIs, "{0}, core {1}", Draft),
    (Msg::AboutMemoryIs, "{0}, adwuma {1} s", Draft),
    (Msg::FilesName, "Din", Draft),
    (Msg::FilesSize, "Kɛseɛ", Draft),
    (Msg::FilesNone, "Fael biara nni hɔ", Draft),
    (Msg::FilesBytes, "byte {0}", Draft),
    (Msg::FilesWasm, "WebAssembly dwumadi", Draft),
    (Msg::FilesRunIt, "Bue no wɔ Terminal mu:", Draft),
    (Msg::FilesBinary, "Binary data", Draft),
    (Msg::FilesSelect, "Yi fael bi", Draft),
    (Msg::ClockUtc, "UTC", Draft),
    (Msg::CircleNoNet, "Nkitahodi nni hɔ", Draft),
    (Msg::CircleNoAddress, "Ɛkeka ho, address nni hɔ", Draft),
    (Msg::CircleSummary, "{0},  {1},  fael {2}", Draft),
    (Msg::CircleDevice, "Afiri yi", Draft),
    (Msg::CircleUp, "Adwuma {0} s.  Super anaa Esc to mu.", Draft),
    (Msg::NotesTitle, "Nkra", Draft),
    (Msg::NotesNone, "Biribi foforo nni hɔ", Draft),
    (Msg::NoteWelcome, "Akwaaba wɔ AfriSovera", Draft),
    (Msg::TitleUnsigned, "wɔnhyɛɛ ase", Draft),
    (Msg::TitleAnyway, "To mu ara", Draft),
    (Msg::SetLanguage, "Kasa", Draft),
    (Msg::PowerCancel, "Gyae", Draft),
    (Msg::SetSpeedMode, "Ntɛmpɛ tebea", Draft),
    (Msg::SpeedPeak, "Ntɛmpɛ pa ara", Draft),
    (Msg::SpeedTogether, "Bue ne nyinaa", Draft),
    (Msg::AdviserTitle, "Ntɛmpɛ: RAM {0}%, {1} ms", Draft),
    (Msg::AdviserBody, "Gyae adwuma a ɛda hɔ?", Draft),
    (Msg::SetCloud, "Omununkum", Draft),
    (Msg::CloudTitle, "Omununkum", Draft),
    (Msg::CloudBack, "San", Draft),
    (Msg::CloudEnable, "Omununkum tebea", Draft),
    (Msg::CloudPeers, "Ayɔnkofo a wɔwɔ hɔ: {0}", Draft),
    (Msg::CloudServices, "Adwuma", Draft),
    (Msg::CloudAiWorker, "AI adwuma", Draft),
    (Msg::CloudAiJobs, "AI nnwuma: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Ɛyɛ adwuma", Draft),
    (Msg::CloudOff, "Adum", Draft),
    (Msg::CloudStandby, "Ayɛ krado", Draft),
    (Msg::CloudSetup, "Hyehyɛ Sɛva", Draft),
    (Msg::CloudSetupTitle, "Hyehyɛ Sɛva", Draft),
    (Msg::CloudConfirm, "Pene so", Draft),
    (Msg::CloudCancel, "Gyae", Draft),
    (Msg::CloudRollback, "San akyi", Draft),
    (Msg::CloudSetupPreview, "Ahwɛanso (ntwerɛ 0)", Draft),
    (Msg::CloudSetupApplied, "De adi dwuma pɛpɛɛpɛ", Draft),
    (Msg::CloudSetupRolledBack, "Asan akyi dwoodwoo", Draft),
    (Msg::CloudSetupRefused, "Wɔampene (kenkan nko)", Draft),
    (Msg::CloudTabOverview, "Nsɛm nyinaa", Draft),
    (Msg::CloudTabPairSync, "Ka bom", Draft),
    (Msg::CloudTabWebMail, "Wɛb", Draft),
    (Msg::CloudTabNetAi, "Net ne AI", Draft),
    (Msg::CloudPairNow, "Ka PC foforo bom", Draft),
    (Msg::CloudSyncNow, "Hyia siebea", Draft),
    (Msg::CloudOpenMail, "Bue Webmail", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "Ɛretwɛn ahyɛde", Draft),
    (Msg::SetScale, "Kɛseyɛ", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Suban", Draft),
    (Msg::SetLookCut, "Twa", Draft),
    (Msg::SetLookRound, "Kuru", Draft),
    (Msg::SetLookGlass, "Ahwehwɛ", Draft),
    (Msg::CloudBusy, "To app a ɛrekɔ so mu", Draft),
    (Msg::CloudAiStatus, "AI Kuw", Draft),
    (Msg::CloudMailStatus, "Hwɛ Mail", Draft),
]);

/// Spanish (Español), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-en-es at revision 5bc4493d463c (licence apache-2.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
static ES: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Archivos", Draft),
    (Msg::AppSettings, "Configuración", Draft),
    (Msg::AppAbout, "Acerca de", Draft),
    (Msg::SetDisplay, "Visor", Draft),
    (Msg::SetPixels, "{0} x {1} píxeles lógicos", Draft),
    (Msg::SetInput, "Entrada", Draft),
    (Msg::SetPointer, "Puntero", Draft),
    (Msg::SetTouch, "Touch", Draft),
    (Msg::SetDesktop, "Escritorio", Draft),
    (Msg::SetWallpaper, "Fondo de pantalla del monumento", Draft),
    (Msg::SetClock24, "Reloj 24 horas", Draft),
    (Msg::SetMotion, "Moción", Draft),
    (Msg::SetNetwork, "Red", Draft),
    (Msg::SetNoDevice, "Ningún dispositivo de red", Draft),
    (Msg::SetNoAddress, "Enlace, no hay dirección todavía", Draft),
    (Msg::SetConnected, "   Conectado {0}", Draft),
    (Msg::SetSystem, "Sistema", Draft),
    (Msg::SetCores, "one:{0#} núcleo, {1} de memoria|many:{0#} de núcleos, {1} de memoria|other:{0#} núcleos, {1} de memoria", Draft),
    (Msg::SetBooted, "one:Iniciado {0#} vez, activo {1} s|many:Iniciado {0#} de veces, activo {1} s|other:Iniciado {0#} veces, activo {1} s", Draft),
    (Msg::AboutMotto, "Posee tu dispositivo - posee tu futuro", Draft),
    (Msg::AboutDesktop, "Escritorio", Draft),
    (Msg::AboutDevice, "Dispositivo", Draft),
    (Msg::AboutMemory, "Memoria", Draft),
    (Msg::AboutDeviceIs, "one:{0}, {1#} núcleo|many:{0}, {1#} de núcleos|other:{0}, {1#} núcleos", Draft),
    (Msg::AboutMemoryIs, "{0}, activo {1} s", Draft),
    (Msg::FilesName, "Nombre", Draft),
    (Msg::FilesSize, "Tamaño", Draft),
    (Msg::FilesNone, "Aún no hay archivos.", Draft),
    (Msg::FilesBytes, "one:{0#} byte|many:{0#} de bytes|other:{0#} bytes", Draft),
    (Msg::FilesWasm, "Programa WebAssembly", Draft),
    (Msg::FilesRunIt, "Ejecutarlo desde Terminal:", Draft),
    (Msg::FilesBinary, "Datos binarios", Draft),
    (Msg::FilesSelect, "Seleccione un archivo", Draft),
    (Msg::CircleNoNet, "Sin red", Draft),
    (Msg::CircleNoAddress, "Enlace, no hay dirección", Draft),
    (Msg::CircleSummary, "one:{0}, {1}, {2#} archivo|many:{0}, {1}, {2#} de archivos|other:{0}, {1}, {2#} archivos", Draft),
    (Msg::CircleDevice, "Este dispositivo", Draft),
    (Msg::CircleUp, "Up {0} s. Super o Esc cierra el círculo.", Draft),
    (Msg::NotesTitle, "Notificaciones", Draft),
    (Msg::NotesNone, "Nada nuevo", Draft),
    (Msg::NoteWelcome, "Bienvenido a AfriSovera", Draft),
    (Msg::TitleUnsigned, "sin firmar", Draft),
    (Msg::TitleAnyway, "Cierra de todos modos.", Draft),
    (Msg::SetLanguage, "Idioma", Draft),
    (Msg::SetDraft, "proyecto", Draft),
    (Msg::TermBack, "one:{0#} línea atrás, cualquier tecla vuelve|many:{0#} de líneas atrás, cualquier tecla vuelve|other:{0#} líneas atrás, cualquier tecla vuelve", Draft),
    (Msg::SetSpeedMode, "Modo rápido", Draft),
    (Msg::SpeedPeak, "Velocidad máxima", Draft),
    (Msg::SpeedTogether, "Todo junto", Draft),
    (Msg::AdviserTitle, "Velocidad: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "¿Pausar apps?", Draft),
    (Msg::SetCloud, "Nube", Draft),
    (Msg::CloudTitle, "Nube", Draft),
    (Msg::CloudBack, "Atrás", Draft),
    (Msg::CloudEnable, "Modo nube", Draft),
    (Msg::CloudPeers, "Pares activos: {0}", Draft),
    (Msg::CloudServices, "Servicios", Draft),
    (Msg::CloudAiWorker, "Obrero IA", Draft),
    (Msg::CloudAiJobs, "Tareas IA: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Activo", Draft),
    (Msg::CloudOff, "Apagado", Draft),
    (Msg::CloudStandby, "Listo", Draft),
    (Msg::CloudSetup, "Configurar servidor", Draft),
    (Msg::CloudSetupTitle, "Configurar servidor", Draft),
    (Msg::CloudConfirm, "Confirmar", Draft),
    (Msg::CloudCancel, "Cancelar", Draft),
    (Msg::CloudRollback, "Revertir", Draft),
    (Msg::CloudSetupPreview, "Vista previa (0 cambios)", Draft),
    (Msg::CloudSetupApplied, "Aplicado de forma segura", Draft),
    (Msg::CloudSetupRolledBack, "Revertido sin riesgos", Draft),
    (Msg::CloudSetupRefused, "Rechazado (solo lectura)", Draft),
    (Msg::CloudTabOverview, "Resumen", Draft),
    (Msg::CloudTabPairSync, "Enlazar", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Red e IA", Draft),
    (Msg::CloudPairNow, "Enlazar PC nuevo", Draft),
    (Msg::CloudSyncNow, "Sincronizar", Draft),
    (Msg::CloudOpenMail, "Abrir Webmail", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "En cola para consola", Draft),
    (Msg::SetScale, "Escala", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Estilo", Draft),
    (Msg::SetLookCut, "Corte", Draft),
    (Msg::SetLookRound, "Curvo", Draft),
    (Msg::SetLookGlass, "Cristal", Draft),
    (Msg::CloudBusy, "Cierra la app activa", Draft),
    (Msg::CloudAiStatus, "Clúster IA", Draft),
    (Msg::CloudMailStatus, "Ver Correo", Draft),
]);

/// French (Français), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-en-fr at revision dd7f6540a7a4 (licence apache-2.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
/// Left out (too wide for their place on the desk; the English shows until a speaker gives a shorter word): AboutMemoryIs, CircleUp, FilesRunIt, FilesWasm, SetPointer, SetTouch, TermBack.
static FR: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Fichiers", Draft),
    (Msg::AppSettings, "Paramètres", Draft),
    (Msg::AppAbout, "À propos", Draft),
    (Msg::SetDisplay, "Affichage", Draft),
    (Msg::SetPixels, "{0} x {1} pixels logiques", Draft),
    (Msg::SetInput, "Entrée", Draft),
    (Msg::SetDesktop, "Bureau", Draft),
    (Msg::SetWallpaper, "Papier peint monumental", Draft),
    (Msg::SetClock24, "24 heures sur 24", Draft),
    (Msg::SetMotion, "Motion", Draft),
    (Msg::SetNetwork, "Réseau", Draft),
    (Msg::SetNoDevice, "Pas de périphérique réseau", Draft),
    (Msg::SetNoAddress, "Lien vers le haut, pas d'adresse pour l'instant", Draft),
    (Msg::SetConnected, "   Connecté {0}", Draft),
    (Msg::SetSystem, "Système", Draft),
    (Msg::SetCores, "one:{0#} cœur, {1} de mémoire|many:{0#} de cœurs, {1} de mémoire|other:{0#} cœurs, {1} de mémoire", Draft),
    (Msg::SetBooted, "Démarrage {0} fois, jusqu'à {1} s", Draft),
    (Msg::AboutMotto, "Posséder votre appareil - posséder votre futur", Draft),
    (Msg::AboutDesktop, "Bureau", Draft),
    (Msg::AboutDevice, "Périphérique", Draft),
    (Msg::AboutMemory, "Mémoire", Draft),
    (Msg::AboutDeviceIs, "one:{0}, {1#} cœur|many:{0}, {1#} de cœurs|other:{0}, {1#} cœurs", Draft),
    (Msg::FilesName, "Dénomination", Draft),
    (Msg::FilesSize, "Taille", Draft),
    (Msg::FilesNone, "Pas encore de fichiers", Draft),
    (Msg::FilesBytes, "one:{0#} octet|many:{0#} d'octets|other:{0#} octets", Draft),
    (Msg::FilesBinary, "Données binaires", Draft),
    (Msg::FilesSelect, "Sélectionnez un fichier", Draft),
    (Msg::CircleNoNet, "Pas de réseau", Draft),
    (Msg::CircleNoAddress, "Lien vers le haut, pas d'adresse", Draft),
    (Msg::CircleSummary, "one:{0}, {1}, {2#} fichier|many:{0}, {1}, {2#} de fichiers|other:{0}, {1}, {2#} fichiers", Draft),
    (Msg::CircleDevice, "Ce dispositif", Draft),
    (Msg::NotesTitle, "Notifications", Draft),
    (Msg::NotesNone, "Rien de nouveau", Draft),
    (Msg::NoteWelcome, "Bienvenue à AfriSovera", Draft),
    (Msg::TitleUnsigned, "non signé", Draft),
    (Msg::TitleAnyway, "Fermer de toute façon", Draft),
    (Msg::SetLanguage, "Langue", Draft),
    (Msg::SetDraft, "projet", Draft),
    (Msg::SetSpeedMode, "Vitesse", Draft),
    (Msg::SpeedPeak, "Vitesse max", Draft),
    (Msg::SpeedTogether, "Tout exécuter", Draft),
    (Msg::AdviserTitle, "Vitesse: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "Mettre en pause ?", Draft),
    (Msg::SetCloud, "Nuage", Draft),
    (Msg::CloudTitle, "Nuage", Draft),
    (Msg::CloudBack, "Retour", Draft),
    (Msg::CloudEnable, "Mode nuage", Draft),
    (Msg::CloudPeers, "Pairs actifs : {0}", Draft),
    (Msg::CloudServices, "Services", Draft),
    (Msg::CloudAiWorker, "Ouvrier IA", Draft),
    (Msg::CloudAiJobs, "Tâches IA : {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Actif", Draft),
    (Msg::CloudOff, "Arrêt", Draft),
    (Msg::CloudStandby, "Prêt", Draft),
    (Msg::CloudSetup, "Configurer serveur", Draft),
    (Msg::CloudSetupTitle, "Configurer serveur", Draft),
    (Msg::CloudConfirm, "Confirmer", Draft),
    (Msg::CloudCancel, "Annuler", Draft),
    (Msg::CloudRollback, "Rétablir", Draft),
    (Msg::CloudSetupPreview, "Aperçu prêt (0 écriture)", Draft),
    (Msg::CloudSetupApplied, "Appliqué atomiquement", Draft),
    (Msg::CloudSetupRolledBack, "Rétabli sans risque", Draft),
    (Msg::CloudSetupRefused, "Refusé (lecture seule)", Draft),
    (Msg::CloudTabOverview, "Apercu", Draft),
    (Msg::CloudTabPairSync, "Lier", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Reseau IA", Draft),
    (Msg::CloudPairNow, "Lier un PC", Draft),
    (Msg::CloudSyncNow, "Synchroniser", Draft),
    (Msg::CloudOpenMail, "Ouvrir Webmail", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "Action en file", Draft),
    (Msg::SetScale, "Échelle", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Style", Draft),
    (Msg::SetLookCut, "Biseau", Draft),
    (Msg::SetLookRound, "Rond", Draft),
    (Msg::SetLookGlass, "Verre", Draft),
    (Msg::CloudBusy, "Fermez l app active", Draft),
    (Msg::CloudAiStatus, "Cluster IA", Draft),
    (Msg::CloudMailStatus, "Voir Mail", Draft),
]);

/// Portuguese (Português), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-tc-big-en-pt at revision 9f2863d807ec (licence cc-by-4.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
/// Left out (too wide for their place on the desk; the English shows until a speaker gives a shorter word): AppSettings, SetPointer, AboutDeviceIs.
static PT: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Ficheiros", Draft),
    (Msg::AppAbout, "Acerca", Draft),
    (Msg::SetDisplay, "Mostrar", Draft),
    (Msg::SetPixels, "{0} x {1} pixels lógicos", Draft),
    (Msg::SetInput, "Entrada", Draft),
    (Msg::SetTouch, "Toque", Draft),
    (Msg::SetDesktop, "Área de trabalho", Draft),
    (Msg::SetWallpaper, "Papel de parede de monumento", Draft),
    (Msg::SetClock24, "Relógio 24 horas", Draft),
    (Msg::SetMotion, "Moção", Draft),
    (Msg::SetNetwork, "Rede", Draft),
    (Msg::SetNoDevice, "Nenhum dispositivo de rede", Draft),
    (Msg::SetNoAddress, "Link up, nenhum endereço ainda", Draft),
    (Msg::SetConnected, "   Conectado {0}", Draft),
    (Msg::SetSystem, "Sistema", Draft),
    (Msg::SetCores, "one:{0#} núcleo, {1} de memória|many:{0#} de núcleos, {1} de memória|other:{0#} núcleos, {1} de memória", Draft),
    (Msg::SetBooted, "one:Iniciado {0#} vez, ativo há {1} s|many:Iniciado {0#} de vezes, ativo há {1} s|other:Iniciado {0#} vezes, ativo há {1} s", Draft),
    (Msg::AboutMotto, "Possuir o seu dispositivo - possuir o seu futuro", Draft),
    (Msg::AboutDesktop, "Área de trabalho", Draft),
    (Msg::AboutDevice, "Dispositivo", Draft),
    (Msg::AboutMemory, "Memória", Draft),
    (Msg::AboutMemoryIs, "{0}, ativo {1} s", Draft),
    (Msg::FilesName, "Nome", Draft),
    (Msg::FilesSize, "Tamanho", Draft),
    (Msg::FilesNone, "Nenhum arquivo ainda", Draft),
    (Msg::FilesBytes, "one:{0#} byte|many:{0#} de bytes|other:{0#} bytes", Draft),
    (Msg::FilesWasm, "Programa WebAssembly", Draft),
    (Msg::FilesRunIt, "Execute-o a partir do terminal:", Draft),
    (Msg::FilesBinary, "Dados binários", Draft),
    (Msg::FilesSelect, "Selecione um arquivo", Draft),
    (Msg::CircleNoNet, "Nenhuma rede", Draft),
    (Msg::CircleNoAddress, "Ligar, sem endereço", Draft),
    (Msg::CircleSummary, "one:{0}, {1}, {2#} arquivo|many:{0}, {1}, {2#} de arquivos|other:{0}, {1}, {2#} arquivos", Draft),
    (Msg::CircleDevice, "Este dispositivo", Draft),
    (Msg::CircleUp, "Até {0} s. Super ou Esc fecha o Círculo.", Draft),
    (Msg::NotesTitle, "Notificações", Draft),
    (Msg::NotesNone, "Nada de novo", Draft),
    (Msg::NoteWelcome, "Bem-vindo ao AfriSovera", Draft),
    (Msg::TitleUnsigned, "unsigned", Draft),
    (Msg::TitleAnyway, "Fechar de qualquer maneira", Draft),
    (Msg::SetLanguage, "Língua", Draft),
    (Msg::SetDraft, "projecto", Draft),
    (Msg::TermBack, "one:{0#} linha atrás, qualquer tecla volta|many:{0#} de linhas atrás, qualquer tecla volta|other:{0#} linhas atrás, qualquer tecla volta", Draft),
    (Msg::SetSpeedMode, "Velocidade", Draft),
    (Msg::SpeedPeak, "Velocidade máx.", Draft),
    (Msg::SpeedTogether, "Executar tudo", Draft),
    (Msg::AdviserTitle, "Velocidade: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "Pausar apps inativos?", Draft),
    (Msg::SetCloud, "Nuvem", Draft),
    (Msg::CloudTitle, "Nuvem", Draft),
    (Msg::CloudBack, "Voltar", Draft),
    (Msg::CloudEnable, "Modo nuvem", Draft),
    (Msg::CloudPeers, "Pares ativos: {0}", Draft),
    (Msg::CloudServices, "Serviços", Draft),
    (Msg::CloudAiWorker, "Operário IA", Draft),
    (Msg::CloudAiJobs, "Tarefas IA: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Ativo", Draft),
    (Msg::CloudOff, "Desligado", Draft),
    (Msg::CloudStandby, "Pronto", Draft),
    (Msg::CloudSetup, "Configurar servidor", Draft),
    (Msg::CloudSetupTitle, "Configurar servidor", Draft),
    (Msg::CloudConfirm, "Confirmar", Draft),
    (Msg::CloudCancel, "Cancelar", Draft),
    (Msg::CloudRollback, "Reverter", Draft),
    (Msg::CloudSetupPreview, "Prévia pronta (0 gravações)", Draft),
    (Msg::CloudSetupApplied, "Aplicado atomicamente", Draft),
    (Msg::CloudSetupRolledBack, "Revertido com segurança", Draft),
    (Msg::CloudSetupRefused, "Recusado (somente leitura)", Draft),
    (Msg::CloudTabOverview, "Resumo", Draft),
    (Msg::CloudTabPairSync, "Parear", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Rede e IA", Draft),
    (Msg::CloudPairNow, "Parear novo PC", Draft),
    (Msg::CloudSyncNow, "Sincronizar", Draft),
    (Msg::CloudOpenMail, "Abrir Webmail", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "Na fila do terminal", Draft),
    (Msg::SetScale, "Escala", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Estilo", Draft),
    (Msg::SetLookCut, "Corte", Draft),
    (Msg::SetLookRound, "Curvo", Draft),
    (Msg::SetLookGlass, "Vidro", Draft),
    (Msg::CloudBusy, "Feche o app ativo", Draft),
    (Msg::CloudAiStatus, "Cluster IA", Draft),
    (Msg::CloudMailStatus, "Ver Email", Draft),
]);

/// Indonesian (Bahasa Indonesia), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-en-id at revision 6e4c52d61a6b (licence apache-2.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
/// Left out (too wide for their place on the desk; the English shows until a speaker gives a shorter word): AboutMotto, CircleUp, SetPointer.
static ID: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Berkas", Draft),
    (Msg::AppSettings, "Pengaturan", Draft),
    (Msg::AppAbout, "Tentang", Draft),
    (Msg::SetDisplay, "Tampilan", Draft),
    (Msg::SetPixels, "{0} x {1} piksel logis", Draft),
    (Msg::SetInput, "Masukan", Draft),
    (Msg::SetTouch, "Sentuh", Draft),
    (Msg::SetDesktop, "Desktop", Draft),
    (Msg::SetWallpaper, "wallpaper monumen", Draft),
    (Msg::SetClock24, "24 jam", Draft),
    (Msg::SetMotion, "Gerak", Draft),
    (Msg::SetNetwork, "Jaringan", Draft),
    (Msg::SetNoDevice, "Tak ada perangkat jaringan", Draft),
    (Msg::SetNoAddress, "Link up, tidak ada alamat belum", Draft),
    (Msg::SetConnected, "   Terhubung {0}", Draft),
    (Msg::SetSystem, "Sistem", Draft),
    (Msg::SetCores, "{0} inti, memori {1}", Draft),
    (Msg::SetBooted, "Dinyalakan {0} kali, aktif {1} s", Draft),
    (Msg::AboutDesktop, "Desktop", Draft),
    (Msg::AboutDevice, "Perangkat", Draft),
    (Msg::AboutMemory, "Memori", Draft),
    (Msg::AboutDeviceIs, "{0}, {1} inti", Draft),
    (Msg::AboutMemoryIs, "{0}, aktif {1} s", Draft),
    (Msg::FilesName, "Nama", Draft),
    (Msg::FilesSize, "Ukuran", Draft),
    (Msg::FilesNone, "Belum ada berkas", Draft),
    (Msg::FilesBytes, "{0} byte", Draft),
    (Msg::FilesWasm, "Program WebAssembly", Draft),
    (Msg::FilesRunIt, "Jalankan dari Terminal:", Draft),
    (Msg::FilesBinary, "Data binari", Draft),
    (Msg::FilesSelect, "Pilih sebuah berkas", Draft),
    (Msg::CircleNoNet, "Tidak ada jaringan", Draft),
    (Msg::CircleNoAddress, "Link up, tidak ada alamat", Draft),
    (Msg::CircleSummary, "{0}, {1}, {2} file", Draft),
    (Msg::CircleDevice, "Perangkat ini", Draft),
    (Msg::NotesTitle, "Pemberitahuan", Draft),
    (Msg::NotesNone, "Tidak ada yang baru", Draft),
    (Msg::NoteWelcome, "Selamat Datang di AfriSovera", Draft),
    (Msg::TitleUnsigned, "unsigned", Draft),
    (Msg::TitleAnyway, "Tetap tutup", Draft),
    (Msg::SetLanguage, "Bahasa", Draft),
    (Msg::SetDraft, "draft", Draft),
    (Msg::TermBack, "{0} baris kembali, setiap kunci kembali", Draft),
    (Msg::SetSpeedMode, "Mode cepat", Draft),
    (Msg::SpeedPeak, "Kecepatan Penuh", Draft),
    (Msg::SpeedTogether, "Jalankan Semua", Draft),
    (Msg::AdviserTitle, "Laju: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "Jeda app diam?", Draft),
    (Msg::SetCloud, "Awan", Draft),
    (Msg::CloudTitle, "Awan", Draft),
    (Msg::CloudBack, "Kembali", Draft),
    (Msg::CloudEnable, "Mode awan", Draft),
    (Msg::CloudPeers, "Rekan aktif: {0}", Draft),
    (Msg::CloudServices, "Layanan", Draft),
    (Msg::CloudAiWorker, "Pekerja AI", Draft),
    (Msg::CloudAiJobs, "Tugas AI: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Aktif", Draft),
    (Msg::CloudOff, "Mati", Draft),
    (Msg::CloudStandby, "Siap", Draft),
    (Msg::CloudSetup, "Atur Server", Draft),
    (Msg::CloudSetupTitle, "Atur Server", Draft),
    (Msg::CloudConfirm, "Konfirmasi", Draft),
    (Msg::CloudCancel, "Batal", Draft),
    (Msg::CloudRollback, "Pulihkan", Draft),
    (Msg::CloudSetupPreview, "Pratinjau siap (0 tulis)", Draft),
    (Msg::CloudSetupApplied, "Diterapkan atomik", Draft),
    (Msg::CloudSetupRolledBack, "Dipulihkan aman", Draft),
    (Msg::CloudSetupRefused, "Ditolak (baca saja)", Draft),
    (Msg::CloudTabOverview, "Ringkas", Draft),
    (Msg::CloudTabPairSync, "Pasang", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Net & AI", Draft),
    (Msg::CloudPairNow, "Pasangkan PC Baru", Draft),
    (Msg::CloudSyncNow, "Sinkron Penyimpanan", Draft),
    (Msg::CloudOpenMail, "Buka Webmail", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "Antre di terminal", Draft),
    (Msg::SetScale, "Skala", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Tampilan", Draft),
    (Msg::SetLookCut, "Potong", Draft),
    (Msg::SetLookRound, "Bulat", Draft),
    (Msg::SetLookGlass, "Kaca", Draft),
    (Msg::CloudBusy, "Tutup aplikasi aktif", Draft),
    (Msg::CloudAiStatus, "Klaster AI", Draft),
    (Msg::CloudMailStatus, "Cek Mail", Draft),
]);

/// German (Deutsch), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-en-de at revision 6183067f769a (licence cc-by-4.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
/// Left out (too wide for their place on the desk; the English shows until a speaker gives a shorter word): CircleUp, FilesRunIt, SetTouch, TermBack.
static DE: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Dateien", Draft),
    (Msg::AppSettings, "Einstellungen", Draft),
    (Msg::AppAbout, "Über", Draft),
    (Msg::SetDisplay, "Anzeige", Draft),
    (Msg::SetPixels, "{0} x {1} logische Pixel", Draft),
    (Msg::SetInput, "Eingabe", Draft),
    (Msg::SetPointer, "Zeiger", Draft),
    (Msg::SetDesktop, "Arbeitsfläche", Draft),
    (Msg::SetWallpaper, "Denkmal Tapete", Draft),
    (Msg::SetClock24, "24-Stunden-Uhr", Draft),
    (Msg::SetMotion, "Antrag", Draft),
    (Msg::SetNetwork, "Netzwerk", Draft),
    (Msg::SetNoDevice, "Kein Netzwerkgerät", Draft),
    (Msg::SetNoAddress, "Link up, noch keine Adresse", Draft),
    (Msg::SetConnected, "   Verbunden {0}", Draft),
    (Msg::SetSystem, "System", Draft),
    (Msg::SetCores, "one:{0#} Kern, {1} Speicher|other:{0#} Kerne, {1} Speicher", Draft),
    (Msg::SetBooted, "one:{0#} Start, seit {1} s aktiv|other:{0#} Starts, seit {1} s aktiv", Draft),
    (Msg::AboutMotto, "Besitzen Sie Ihr Gerät - besitzen Sie Ihre Zukunft", Draft),
    (Msg::AboutDesktop, "Arbeitsfläche", Draft),
    (Msg::AboutDevice, "Gerät", Draft),
    (Msg::AboutMemory, "Speicher", Draft),
    (Msg::AboutDeviceIs, "one:{0}, {1#} Kern|other:{0}, {1#} Kerne", Draft),
    (Msg::AboutMemoryIs, "{0}, seit {1} s aktiv", Draft),
    (Msg::FilesName, "Bezeichnung", Draft),
    (Msg::FilesSize, "Größe", Draft),
    (Msg::FilesNone, "Noch keine Dateien", Draft),
    (Msg::FilesBytes, "one:{0#} Byte|other:{0#} Bytes", Draft),
    (Msg::FilesWasm, "WebAssembly-Programm", Draft),
    (Msg::FilesBinary, "Binäre Daten", Draft),
    (Msg::FilesSelect, "Eine Datei auswählen", Draft),
    (Msg::CircleNoNet, "Kein Netz", Draft),
    (Msg::CircleNoAddress, "Verlinken, keine Adresse", Draft),
    (Msg::CircleSummary, "one:{0}, {1}, {2#} Datei|other:{0}, {1}, {2#} Dateien", Draft),
    (Msg::CircleDevice, "Dieses Gerät", Draft),
    (Msg::NotesTitle, "Mitteilungen", Draft),
    (Msg::NotesNone, "Nichts Neues", Draft),
    (Msg::NoteWelcome, "Willkommen bei AfriSovera", Draft),
    (Msg::TitleUnsigned, "unsigniert", Draft),
    (Msg::TitleAnyway, "Schließen Sie sich sowieso.", Draft),
    (Msg::SetLanguage, "Sprache", Draft),
    (Msg::SetDraft, "Entwurf", Draft),
    (Msg::SetSpeedMode, "Tempo", Draft),
    (Msg::SpeedPeak, "Höchsttempo", Draft),
    (Msg::SpeedTogether, "Alles ausführen", Draft),
    (Msg::AdviserTitle, "Tempo: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "Ruhende Apps pausieren?", Draft),
    (Msg::SetCloud, "Wolke", Draft),
    (Msg::CloudTitle, "Wolke", Draft),
    (Msg::CloudBack, "Zurück", Draft),
    (Msg::CloudEnable, "Wolkenmodus", Draft),
    (Msg::CloudPeers, "Aktive Knoten: {0}", Draft),
    (Msg::CloudServices, "Dienste", Draft),
    (Msg::CloudAiWorker, "KI-Arbeiter", Draft),
    (Msg::CloudAiJobs, "KI-Jobs: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Aktiv", Draft),
    (Msg::CloudOff, "Aus", Draft),
    (Msg::CloudStandby, "Bereit", Draft),
    (Msg::CloudSetup, "Server einrichten", Draft),
    (Msg::CloudSetupTitle, "Server einrichten", Draft),
    (Msg::CloudConfirm, "Bestätigen", Draft),
    (Msg::CloudCancel, "Abbrechen", Draft),
    (Msg::CloudRollback, "Zurück", Draft),
    (Msg::CloudSetupPreview, "Vorschau (0 Schreibzugriffe)", Draft),
    (Msg::CloudSetupApplied, "Atomar übernommen", Draft),
    (Msg::CloudSetupRolledBack, "Sicher zurückgesetzt", Draft),
    (Msg::CloudSetupRefused, "Abgelehnt (Nur-Lesen)", Draft),
    (Msg::CloudTabOverview, "Ubersicht", Draft),
    (Msg::CloudTabPairSync, "Koppeln", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Netz & KI", Draft),
    (Msg::CloudPairNow, "Neuen PC koppeln", Draft),
    (Msg::CloudSyncNow, "Speicher abgleichen", Draft),
    (Msg::CloudOpenMail, "Webmail offnen", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "In Konsole eingereiht", Draft),
    (Msg::SetScale, "Skala", Draft),
    (Msg::SetScaleAuto, "Auto", Draft),
    (Msg::SetLook, "Optik", Draft),
    (Msg::SetLookCut, "Schnitt", Draft),
    (Msg::SetLookRound, "Rund", Draft),
    (Msg::SetLookGlass, "Glas", Draft),
    (Msg::CloudBusy, "Laufende App schliessen", Draft),
    (Msg::CloudAiStatus, "KI-Cluster", Draft),
    (Msg::CloudMailStatus, "Mail prüfen", Draft),
]);

/// Turkish (Türkçe), machine drafts on 14 Nov 2026 by Helsinki-NLP/opus-mt-tc-big-en-tr at revision e539fc16a8a1 (licence cc-by-4.0), made in the cloud by
/// tools/lang/draft.py. Every string is a Draft until a fluent speaker checks it; the safety words are drawn in
/// English until then whatever this table says.
/// Left out (too wide for their place on the desk; the English shows until a speaker gives a shorter word): CircleUp.
static TR: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "Dosyalar", Draft),
    (Msg::AppSettings, "Ayarlar", Draft),
    (Msg::AppAbout, "Hakkında", Draft),
    (Msg::SetDisplay, "Göster", Draft),
    (Msg::SetPixels, "{0} x {1} mantıksal piksel", Draft),
    (Msg::SetInput, "Giriş", Draft),
    (Msg::SetPointer, "İşaretçi", Draft),
    (Msg::SetTouch, "Dokun", Draft),
    (Msg::SetDesktop, "Masaüstü", Draft),
    (Msg::SetWallpaper, "Anıt duvar kağıdı", Draft),
    (Msg::SetClock24, "24 saat", Draft),
    (Msg::SetMotion, "Hareket", Draft),
    (Msg::SetNetwork, "Ağ", Draft),
    (Msg::SetNoDevice, "Ağ aygıtı yok", Draft),
    (Msg::SetNoAddress, "Bağlantı, henüz adres yok", Draft),
    (Msg::SetConnected, "   Bağlı {0}", Draft),
    (Msg::SetSystem, "Sistem", Draft),
    (Msg::SetCores, "{0} çekirdek, {1} bellek", Draft),
    (Msg::SetBooted, "{0} kez başlatıldı, {1} s açık", Draft),
    (Msg::AboutMotto, "Cihazınıza sahip olun - geleceğinize sahip olun", Draft),
    (Msg::AboutDesktop, "Masaüstü", Draft),
    (Msg::AboutDevice, "Aygıt", Draft),
    (Msg::AboutMemory, "Bellek", Draft),
    (Msg::AboutDeviceIs, "{0}, {1} çekirdek", Draft),
    (Msg::AboutMemoryIs, "{0}, {1} s açık", Draft),
    (Msg::FilesName, "İsim", Draft),
    (Msg::FilesSize, "Boyut", Draft),
    (Msg::FilesNone, "Henüz dosya yok", Draft),
    (Msg::FilesBytes, "{0} bayt", Draft),
    (Msg::FilesWasm, "WebAssembly programı", Draft),
    (Msg::FilesRunIt, "Terminal'den çalıştır:", Draft),
    (Msg::FilesBinary, "İkili veri", Draft),
    (Msg::FilesSelect, "Bir dosya seçin", Draft),
    (Msg::CircleNoNet, "Ağ yok", Draft),
    (Msg::CircleNoAddress, "Bağlan, adres yok", Draft),
    (Msg::CircleSummary, "{0}, {1}, {2} dosya", Draft),
    (Msg::CircleDevice, "Bu cihaz", Draft),
    (Msg::NotesTitle, "Bildirimler", Draft),
    (Msg::NotesNone, "Yeni bir şey yok.", Draft),
    (Msg::NoteWelcome, "Afrika'ya Hoş Geldiniz", Draft),
    (Msg::TitleUnsigned, "imzasız", Draft),
    (Msg::TitleAnyway, "Yine de kapat.", Draft),
    (Msg::SetLanguage, "Dil", Draft),
    (Msg::SetDraft, "taslak", Draft),
    (Msg::TermBack, "{0} satır geri, herhangi bir anahtar döner", Draft),
    (Msg::SetSpeedMode, "Hız modu", Draft),
    (Msg::SpeedPeak, "Tam Hız", Draft),
    (Msg::SpeedTogether, "Hepsini Çalıştır", Draft),
    (Msg::AdviserTitle, "Hız: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "Boştakiler dursun mu?", Draft),
    (Msg::SetCloud, "Bulut", Draft),
    (Msg::CloudTitle, "Bulut", Draft),
    (Msg::CloudBack, "Geri", Draft),
    (Msg::CloudEnable, "Bulut modu", Draft),
    (Msg::CloudPeers, "Etkin eşler: {0}", Draft),
    (Msg::CloudServices, "Hizmetler", Draft),
    (Msg::CloudAiWorker, "YZ işçisi", Draft),
    (Msg::CloudAiJobs, "YZ işi: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "Etkin", Draft),
    (Msg::CloudOff, "Kapalı", Draft),
    (Msg::CloudStandby, "Hazır", Draft),
    (Msg::CloudSetup, "Sunucuyu Kur", Draft),
    (Msg::CloudSetupTitle, "Sunucuyu Kur", Draft),
    (Msg::CloudConfirm, "Onayla", Draft),
    (Msg::CloudCancel, "İptal", Draft),
    (Msg::CloudRollback, "Geri Al", Draft),
    (Msg::CloudSetupPreview, "Önizleme hazır (0 yazma)", Draft),
    (Msg::CloudSetupApplied, "Atomik uygulandı", Draft),
    (Msg::CloudSetupRolledBack, "Güvenle geri alındı", Draft),
    (Msg::CloudSetupRefused, "Reddedildi (salt okunur)", Draft),
    (Msg::CloudTabOverview, "Ozet", Draft),
    (Msg::CloudTabPairSync, "Esle", Draft),
    (Msg::CloudTabWebMail, "Web", Draft),
    (Msg::CloudTabNetAi, "Ag ve YZ", Draft),
    (Msg::CloudPairNow, "Yeni PC Esle", Draft),
    (Msg::CloudSyncNow, "Depolama Esitle", Draft),
    (Msg::CloudOpenMail, "Webmail Ac", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "Komut sirasinda", Draft),
    (Msg::SetScale, "Ölçek", Draft),
    (Msg::SetScaleAuto, "Oto", Draft),
    (Msg::SetLook, "Görünüm", Draft),
    (Msg::SetLookCut, "Kesim", Draft),
    (Msg::SetLookRound, "Oval", Draft),
    (Msg::SetLookGlass, "Cam", Draft),
    (Msg::CloudBusy, "Once acik uygulamayi kapat", Draft),
    (Msg::CloudAiStatus, "YZ Kümesi", Draft),
    (Msg::CloudMailStatus, "Posta Bak", Draft),
]);

/// Hindi, Marathi and Nepali (stage 7): machine drafts, every one Draft until a fluent speaker checks it; the safety
/// words draw in English until then. Filled from the cloud drafts (tools/lang/draft.py).
static HI: [(&str, Status); COUNT] = table(&[
    // hi, machine drafts by google/madlad400-3b-mt at fa184c675da0 and, where its draft failed the checks, Helsinki-NLP/opus-mt-en-hi
    // at 75d7f7c9232b (apache-2.0). Picked by the stage 7 checks: no stray Latin words or marks,
    // plural markers kept, names kept as written, and fit (desk lang fit). Every one Draft until a fluent speaker
    // checks it; the ids left out, and why, are on the speakers' sheet.
    (Msg::AppFiles, "फ़ाइलें", Draft),
    (Msg::AppSettings, "विन्यास", Draft),
    (Msg::AppAbout, "के बारे में", Draft),
    (Msg::SetDisplay, "प्रदर्शक", Draft),
    (Msg::SetPixels, "{0} x {1} लॉजिकल पिक्सेल", Draft),
    (Msg::SetInput, "इनपुट", Draft),
    (Msg::SetPointer, "संकेतक", Draft),
    (Msg::SetTouch, "टच", Draft),
    (Msg::SetDesktop, "डेस्कटॉप", Draft),
    (Msg::SetWallpaper, "स्मारक वालपेपर", Draft),
    (Msg::SetClock24, "24- घंटे की घड़ी", Draft),
    (Msg::SetMotion, "गति", Draft),
    (Msg::SetNetwork, "नेटवर्क", Draft),
    (Msg::SetNoDevice, "कोई नेटवर्क उपकरण नहीं", Draft),
    (Msg::SetNoAddress, "लिंक अप, अभी कोई पता नहीं", Draft),
    (Msg::SetConnected, "   कनेक्टेड {0}", Draft),
    (Msg::SetSystem, "तंत्र", Draft),
    (Msg::AboutMotto, "अपने उपकरण का स्वामित्व - अपने भविष्य का स्वामित्व", Draft),
    (Msg::AboutDesktop, "डेस्कटॉप", Draft),
    (Msg::AboutDevice, "उपकरण", Draft),
    (Msg::AboutMemory, "मेमोरी", Draft),
    (Msg::AboutMemoryIs, "{0}, ऊपर {1} सेकंड", Draft),
    (Msg::FilesName, "नाम", Draft),
    (Msg::FilesSize, "आकार", Draft),
    (Msg::FilesNone, "अभी कोई फ़ाइलें नहीं", Draft),
    (Msg::FilesBytes, "one:{0#} बाइट|other:{0#} बाइट", Draft),
    (Msg::FilesRunIt, "इसे टर्मिनल से चलाएँ:", Draft),
    (Msg::FilesBinary, "बाइनरी डाटा", Draft),
    (Msg::FilesSelect, "फ़ाइल चुनें", Draft),
    (Msg::CircleNoNet, "कोई नेटवर्क नहीं", Draft),
    (Msg::CircleNoAddress, "लिंक अप, कोई पता नहीं", Draft),
    (Msg::CircleDevice, "यह उपकरण", Draft),
    (Msg::CircleUp, "{0} s.  सुपर या ESC वृत्त को बंद कर देता है।", Draft),
    (Msg::NotesTitle, "अधिसूचना", Draft),
    (Msg::NotesNone, "कुछ नया नहीं", Draft),
    (Msg::TitleUnsigned, "हस्ताक्षरित नहीं", Draft),
    (Msg::TitleAnyway, "जैसे भी हो बंद करें", Draft),
    (Msg::SetLanguage, "भाषा", Draft),
    (Msg::SetDraft, "ड्राफ्ट", Draft),
    (Msg::TermBack, "one:{0#} लाइन बैक, कोई कुंजी लौटाता है|other:{0#} लाइन बैक, कोई कुंजी लौटाता है", Draft),
    (Msg::PowerTitle, "पावर", Draft),
    (Msg::PowerOff, "बंद करें", Draft),
    (Msg::PowerRestart, "फिर से प्रारंभ करें", Draft),
    (Msg::PowerOffAsk, "अब बंद कर दिया?", Draft),
    (Msg::PowerRestartAsk, "अब फिर से प्रारंभ करें?", Draft),
    (Msg::PowerUnsaved, "सहेजे बगैर अनुप्रयोग बंद करें.", Draft),
    (Msg::CircleBusy, "टर्मिनल व्यस्त है; जल्द ही फिर से कोशिश करें.", Draft),
    (Msg::PowerCancel, "रद्द करें", Draft),
    (Msg::SetSpeedMode, "गति मोड", Draft),
    (Msg::SpeedPeak, "शीर्ष गति", Draft),
    (Msg::SpeedTogether, "सब साथ चलाएँ", Draft),
    (Msg::AdviserTitle, "गति: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "अन्य ऐप रोकें?", Draft),
    (Msg::SetCloud, "क्लाउड", Draft),
    (Msg::CloudTitle, "क्लाउड", Draft),
    (Msg::CloudBack, "वापस", Draft),
    (Msg::CloudEnable, "क्लाउड मोड", Draft),
    (Msg::CloudPeers, "सक्रिय सहकर्मी: {0}", Draft),
    (Msg::CloudServices, "सेवाएँ", Draft),
    (Msg::CloudAiWorker, "AI कर्मी", Draft),
    (Msg::CloudAiJobs, "AI कार्य: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "सक्रिय", Draft),
    (Msg::CloudOff, "बंद", Draft),
    (Msg::CloudStandby, "तैयार", Draft),
    (Msg::CloudSetup, "सर्वर सेटअप", Draft),
    (Msg::CloudSetupTitle, "सर्वर सेटअप", Draft),
    (Msg::CloudConfirm, "पुष्टि करें", Draft),
    (Msg::CloudCancel, "रद्द करें", Draft),
    (Msg::CloudRollback, "वापस लें", Draft),
    (Msg::CloudSetupPreview, "पूर्वावलोकन तैयार (0 लेखन)", Draft),
    (Msg::CloudSetupApplied, "सुरक्षित रूप से लागू", Draft),
    (Msg::CloudSetupRolledBack, "सफलतापूर्वक वापस लिया गया", Draft),
    (Msg::CloudSetupRefused, "अस्वीकृत (केवल पढ़ने योग्य)", Draft),
    (Msg::CloudTabOverview, "सार", Draft),
    (Msg::CloudTabPairSync, "जोड़ें", Draft),
    (Msg::CloudTabWebMail, "वेब", Draft),
    (Msg::CloudTabNetAi, "नेट व AI", Draft),
    (Msg::CloudPairNow, "नया PC जोड़ें", Draft),
    (Msg::CloudSyncNow, "स्टोरेज सिंक करें", Draft),
    (Msg::CloudOpenMail, "वेबमेल खोलें", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "शेल के लिए कतार में", Draft),
    (Msg::SetScale, "स्केल", Draft),
    (Msg::SetScaleAuto, "ऑटो", Draft),
    (Msg::SetLook, "रूप", Draft),
    (Msg::SetLookCut, "कट", Draft),
    (Msg::SetLookRound, "गोल", Draft),
    (Msg::SetLookGlass, "कांच", Draft),
    (Msg::CloudBusy, "पहले चालू ऐप बंद करें", Draft),
    (Msg::CloudAiStatus, "AI क्लस्टर", Draft),
    (Msg::CloudMailStatus, "मेल जांचें", Draft),
]);
static MR: [(&str, Status); COUNT] = table(&[
    // mr, machine drafts by google/madlad400-3b-mt at fa184c675da0 (opus-mt-en-mr returned KDE leftovers
    // and is not used) (apache-2.0). Picked by the stage 7 checks: no stray Latin words or marks,
    // plural markers kept, names kept as written, and fit (desk lang fit). Every one Draft until a fluent speaker
    // checks it; the ids left out, and why, are on the speakers' sheet.
    (Msg::AppFiles, "फाइल", Draft),
    (Msg::AppSettings, "संयोजना", Draft),
    (Msg::AppAbout, "विषयी", Draft),
    (Msg::SetPixels, "{0} x {1} लॉजिकल पिक्सेल", Draft),
    (Msg::SetInput, "इनपुट", Draft),
    (Msg::SetPointer, "पॉइंटर", Draft),
    (Msg::SetTouch, "टच", Draft),
    (Msg::SetDesktop, "डेस्कटॉप", Draft),
    (Msg::SetWallpaper, "स्मारक वॉलपेपर", Draft),
    (Msg::SetClock24, "२४- तासाची घड्याळ", Draft),
    (Msg::SetMotion, "हालचाली", Draft),
    (Msg::SetNoDevice, "संजाळ साधन आढळले नाही", Draft),
    (Msg::SetNoAddress, "लिंक अप, अद्याप पत्ता नाही", Draft),
    (Msg::SetSystem, "प्रणाली", Draft),
    (Msg::AboutDesktop, "डेस्कटॉप", Draft),
    (Msg::AboutDevice, "साधन", Draft),
    (Msg::AboutMemory, "स्मृती", Draft),
    (Msg::FilesNone, "अद्याप फाइल आढळले नाही", Draft),
    (Msg::FilesRunIt, "टर्मिनल पासून चालवा:", Draft),
    (Msg::FilesBinary, "द्विचर माहिती", Draft),
    (Msg::FilesSelect, "फाइल निवडा", Draft),
    (Msg::CircleNoNet, "संजाळ नाही", Draft),
    (Msg::CircleNoAddress, "लिंक अप, पत्ता नाही", Draft),
    (Msg::CircleDevice, "हे साधन", Draft),
    (Msg::NotesNone, "नविन काही नाही", Draft),
    (Msg::TitleUnsigned, "स्वाक्षरी न केलेले", Draft),
    (Msg::TitleAnyway, "तरीही बंद करा", Draft),
    (Msg::SetDraft, "ड्राफ्ट", Draft),
    (Msg::PowerOff, "बंद करा", Draft),
    (Msg::PowerRestart, "पुन्हप्रारंभ करा", Draft),
    (Msg::PowerOffAsk, "आता बंद करा?", Draft),
    (Msg::PowerRestartAsk, "आता पुन्हप्रारंभ करा?", Draft),
    (Msg::PowerUnsaved, "संचयीत न करता अनुप्रयोग बंद करा.", Draft),
    (Msg::CircleBusy, "टर्मिनल व्यस्त आहे; लवकरच पुन्हा प्रयत्न करा.", Draft),
    (Msg::PowerCancel, "रद्द करा", Draft),
    (Msg::SetSpeedMode, "वेग मोड", Draft),
    (Msg::SpeedPeak, "उच्च वेग", Draft),
    (Msg::SpeedTogether, "सर्व सोबत चालवा", Draft),
    (Msg::AdviserTitle, "वेग: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "इतर कामे थांबवा?", Draft),
    (Msg::SetCloud, "क्लाउड", Draft),
    (Msg::CloudTitle, "क्लाउड", Draft),
    (Msg::CloudBack, "मागे", Draft),
    (Msg::CloudEnable, "क्लाउड मोड", Draft),
    (Msg::CloudPeers, "सक्रिय समवयस्क: {0}", Draft),
    (Msg::CloudServices, "सेवा", Draft),
    (Msg::CloudAiWorker, "AI कामगार", Draft),
    (Msg::CloudAiJobs, "AI कामे: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "सक्रिय", Draft),
    (Msg::CloudOff, "बंद", Draft),
    (Msg::CloudStandby, "तयार", Draft),
    (Msg::CloudSetup, "सर्व्हर सेटअप", Draft),
    (Msg::CloudSetupTitle, "सर्व्हर सेटअप", Draft),
    (Msg::CloudConfirm, "पुष्टी करा", Draft),
    (Msg::CloudCancel, "रद्द करा", Draft),
    (Msg::CloudRollback, "मागे घ्या", Draft),
    (Msg::CloudSetupPreview, "पूर्वावलोकन तयार (0 लेखन)", Draft),
    (Msg::CloudSetupApplied, "सुरक्षितपणे लागू", Draft),
    (Msg::CloudSetupRolledBack, "सुरक्षितपणे मागे घेतले", Draft),
    (Msg::CloudSetupRefused, "नाकारले (केवळ वाचन)", Draft),
    (Msg::CloudTabOverview, "सारांश", Draft),
    (Msg::CloudTabPairSync, "जोडा", Draft),
    (Msg::CloudTabWebMail, "वेब", Draft),
    (Msg::CloudTabNetAi, "नेट व AI", Draft),
    (Msg::CloudPairNow, "नवीन PC जोडा", Draft),
    (Msg::CloudSyncNow, "स्टोरेज सिंक करा", Draft),
    (Msg::CloudOpenMail, "वेबमेल उघडा", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "शेल रांगेत ठेवले", Draft),
    (Msg::SetScale, "प्रमाण", Draft),
    (Msg::SetScaleAuto, "ऑटो", Draft),
    (Msg::SetLook, "दिसणे", Draft),
    (Msg::SetLookCut, "कट", Draft),
    (Msg::SetLookRound, "गोल", Draft),
    (Msg::SetLookGlass, "काच", Draft),
    (Msg::CloudBusy, "प्रथम चालू ऐप बंद करा", Draft),
    (Msg::CloudAiStatus, "AI क्लस्टर", Draft),
    (Msg::CloudMailStatus, "मेल तपासा", Draft),
]);
static NE: [(&str, Status); COUNT] = table(&[
    // ne, machine drafts by google/madlad400-3b-mt at fa184c675da0 (apache-2.0). Picked by the stage 7 checks: no stray Latin words or marks,
    // plural markers kept, names kept as written, and fit (desk lang fit). Every one Draft until a fluent speaker
    // checks it; the ids left out, and why, are on the speakers' sheet.
    (Msg::AppFiles, "फाइलहरू", Draft),
    (Msg::AppSettings, "सेटिङ", Draft),
    (Msg::AppAbout, "यसका बारेमा", Draft),
    (Msg::SetDisplay, "प्रदर्शन गर्नुहोस्", Draft),
    (Msg::SetInput, "आगत", Draft),
    (Msg::SetPointer, "सङ्केतक", Draft),
    (Msg::SetDesktop, "डेस्कटप", Draft),
    (Msg::SetWallpaper, "स्मारक वालपेपर", Draft),
    (Msg::SetClock24, "२४-घण्टा घडी", Draft),
    (Msg::SetMotion, "चाल", Draft),
    (Msg::SetNetwork, "सञ्जाल", Draft),
    (Msg::SetNoDevice, "सञ्जाल यन्त्र छैन", Draft),
    (Msg::SetNoAddress, "लिङ्क माथि, अझै ठेगाना छैन", Draft),
    (Msg::SetConnected, "   जडान गरिएको {0}", Draft),
    (Msg::SetSystem, "प्रणाली", Draft),
    (Msg::AboutDesktop, "डेस्कटप", Draft),
    (Msg::AboutDevice, "यन्त्र", Draft),
    (Msg::AboutMemory, "स्मृति", Draft),
    (Msg::FilesNone, "अझै फाइल छैन", Draft),
    (Msg::FilesWasm, "वेब एसेम्बली कार्यक्रम", Draft),
    (Msg::FilesRunIt, "टर्मिनलबाट चलाउनुहोस्:", Draft),
    (Msg::FilesBinary, "बाइनरी डेटा", Draft),
    (Msg::FilesSelect, "फाइल चयन गर्नुहोस्", Draft),
    (Msg::CircleNoNet, "सञ्जाल छैन", Draft),
    (Msg::CircleNoAddress, "लिङ्क माथि, ठेगाना छैन", Draft),
    (Msg::CircleDevice, "यो यन्त्र", Draft),
    (Msg::NotesTitle, "सूचना", Draft),
    (Msg::NotesNone, "नयाँ केही छैन", Draft),
    (Msg::NoteWelcome, "AfriSovera मा स्वागत छ", Draft),
    (Msg::TitleUnsigned, "हस्ताक्षर नगरिएको", Draft),
    (Msg::TitleAnyway, "जसरी पनि बन्द गर्नुहोस्", Draft),
    (Msg::SetLanguage, "भाषा", Draft),
    (Msg::SetDraft, "ड्राफ्ट", Draft),
    (Msg::TermBack, "one:{0#} रेखा पछाडि, कुनै कुञ्जी फर्काउँछ|other:{0#} रेखा पछाडि, कुनै कुञ्जी फर्काउँछ", Draft),
    (Msg::PowerTitle, "शक्ति", Draft),
    (Msg::PowerOff, "बन्द गर्नुहोस्", Draft),
    (Msg::PowerRestart, "पुन: सुरु गर्नुहोस्", Draft),
    (Msg::PowerOffAsk, "अहिले बन्द गर्नुहुन्छ?", Draft),
    (Msg::PowerRestartAsk, "अहिले पुन: सुरु गर्नुहुन्छ?", Draft),
    (Msg::PowerUnsaved, "बचत नगरी अनुप्रयोग बन्द गर्नुहोस् ।", Draft),
    (Msg::CircleBusy, "टर्मिनल व्यस्त छ; चाँडै फेरि प्रयास गर्नुहोस् ।", Draft),
    (Msg::PowerCancel, "रद्द गर्नुहोस्", Draft),
    (Msg::SetSpeedMode, "गति मोड", Draft),
    (Msg::SpeedPeak, "उच्च गति", Draft),
    (Msg::SpeedTogether, "सबै सँगै चलाउने", Draft),
    (Msg::AdviserTitle, "गति: {0}% RAM, {1} ms", Draft),
    (Msg::AdviserBody, "अन्य ऐप रोक्ने?", Draft),
    (Msg::SetCloud, "क्लाउड", Draft),
    (Msg::CloudTitle, "क्लाउड", Draft),
    (Msg::CloudBack, "पछाडि", Draft),
    (Msg::CloudEnable, "क्लाउड मोड", Draft),
    (Msg::CloudPeers, "सक्रिय सहकर्मी: {0}", Draft),
    (Msg::CloudServices, "सेवाहरू", Draft),
    (Msg::CloudAiWorker, "AI कर्मी", Draft),
    (Msg::CloudAiJobs, "AI काम: {0}", Draft),
    (Msg::CloudSvcHost, "AfriHost", Draft),
    (Msg::CloudSvcWall, "AfriWall", Draft),
    (Msg::CloudSvcLink, "AfriLink", Draft),
    (Msg::CloudSvcSync, "AfriSync", Draft),
    (Msg::CloudOn, "सक्रिय", Draft),
    (Msg::CloudOff, "बंद", Draft),
    (Msg::CloudStandby, "तयार", Draft),
    (Msg::CloudSetup, "सर्भर सेटअप", Draft),
    (Msg::CloudSetupTitle, "सर्भर सेटअप", Draft),
    (Msg::CloudConfirm, "पुष्टि", Draft),
    (Msg::CloudCancel, "रद्द", Draft),
    (Msg::CloudRollback, "फिर्ता", Draft),
    (Msg::CloudSetupPreview, "पूर्वावलोकन तयार (0 लेखन)", Draft),
    (Msg::CloudSetupApplied, "सुरक्षित लागू भयो", Draft),
    (Msg::CloudSetupRolledBack, "सुरक्षित फिर्ता भयो", Draft),
    (Msg::CloudSetupRefused, "अस्वीकृत (पढ्न मात्र)", Draft),
    (Msg::CloudTabOverview, "सारांश", Draft),
    (Msg::CloudTabPairSync, "जोड्नुहोस्", Draft),
    (Msg::CloudTabWebMail, "वेब", Draft),
    (Msg::CloudTabNetAi, "नेट र AI", Draft),
    (Msg::CloudPairNow, "नयाँ PC जोड्नुहोस्", Draft),
    (Msg::CloudSyncNow, "भण्डारण सिंक", Draft),
    (Msg::CloudOpenMail, "वेबमेल खोल्नुहोस्", Draft),
    (Msg::CloudSvcSpot, "AfriSpot", Draft),
    (Msg::CloudQueued, "शेल लाइनमा राखियो", Draft),
    (Msg::SetScale, "मापन", Draft),
    (Msg::SetScaleAuto, "ऑटो", Draft),
    (Msg::SetLook, "रूप", Draft),
    (Msg::SetLookCut, "कट", Draft),
    (Msg::SetLookRound, "गोलो", Draft),
    (Msg::SetLookGlass, "सिसा", Draft),
    (Msg::CloudBusy, "पहिले चलिरहेको ऐप बन्द", Draft),
    (Msg::CloudAiStatus, "AI क्लस्टर", Draft),
    (Msg::CloudMailStatus, "मेल जाँच", Draft),
]);

// BEGIN qps: generated by tools/lang/pseudo.py from the English; do not edit by hand
/// The test language qps: never listed, never saved; its safety words draw in pseudo form (the architect,
/// 15 Nov). Made from the English by tools/lang/pseudo.py.
static QPS: [(&str, Status); COUNT] = table(&[
    (Msg::AppFiles, "[Fîléš ~]", Draft),
    (Msg::AppTerminal, "[Térmîñàl ~~]", Draft),
    (Msg::AppSettings, "[Šéttîñĝš ~~]", Draft),
    (Msg::AppAbout, "[Àböüt ~]", Draft),
    (Msg::AppCell, "[Çéll ~]", Draft),
    (Msg::SetDisplay, "[Dîšplàý ~~]", Draft),
    (Msg::SetPixels, "[{0} x {1} löĝîçàl pîxélš ~~~~~~~~]", Draft),
    (Msg::SetScale, "[Šçàlé ~]", Draft),
    (Msg::SetScaleAuto, "[Àütö ~]", Draft),
    (Msg::SetLook, "[Löök ~]", Draft),
    (Msg::SetLookCut, "[Çüt ~]", Draft),
    (Msg::SetLookRound, "[Röüñd ~]", Draft),
    (Msg::SetLookGlass, "[Ĝlàšš ~]", Draft),
    (Msg::SetInput, "[Îñpüt ~]", Draft),
    (Msg::SetPointer, "[Pöîñtér ~~]", Draft),
    (Msg::SetTouch, "[Töüçh ~]", Draft),
    (Msg::SetDesktop, "[Déšktöp ~~]", Draft),
    (Msg::SetWallpaper, "[Möñüméñt wàllpàpér ~~~~~~]", Draft),
    (Msg::SetClock24, "[24-höür çlöçk ~~~~]", Draft),
    (Msg::SetMotion, "[Mötîöñ ~~]", Draft),
    (Msg::SetNetwork, "[Ñétwörk ~~]", Draft),
    (Msg::SetNoDevice, "[Ñö ñétwörk dévîçé ~~~~~]", Draft),
    (Msg::SetNoAddress, "[Lîñk üp, ñö àddréšš ýét ~~~~~~~]", Draft),
    (Msg::SetConnected, "   [Çöññéçtéd  {0} ~~~~]", Draft),
    (Msg::SetSystem, "[Šýštém ~~]", Draft),
    (Msg::SetCores, "one:[{0#} çöré, {1} mémörý ~~~~~~~]|other:[{0#} çöréš, {1} mémörý ~~~~~~~]", Draft),
    (Msg::SetBooted, "one:[Böötéd {0#} tîmé, üp {1} š ~~~~~~~~]|other:[Böötéd {0#} tîméš, üp {1} š ~~~~~~~~~]", Draft),
    (Msg::AboutMotto, "[Öwñ ýöür dévîçé - öwñ ýöür fütüré ~~~~~~~~~~~]", Draft),
    (Msg::AboutKernel, "[Kérñél ~~]", Draft),
    (Msg::AboutDesktop, "[Déšktöp ~~]", Draft),
    (Msg::AboutDevice, "[Dévîçé ~~]", Draft),
    (Msg::AboutMemory, "[Mémörý ~~]", Draft),
    (Msg::AboutKernelIs, "[Màñšà mîçrökérñél, Rüšt ~~~~~~~]", Draft),
    (Msg::AboutDesktopIs, "[Töñĝà, Šövéréîĝñ ÜÎ ~~~~~~]", Draft),
    (Msg::AboutArm, "[ÀRM64 (phöñé) ~~~~]", Draft),
    (Msg::AboutPc, "[x86-64 (PÇ) ~~~]", Draft),
    (Msg::AboutDeviceIs, "one:[{0}, {1#} çöré ~~~~]|other:[{0}, {1#} çöréš ~~~~~]", Draft),
    (Msg::AboutMemoryIs, "[{0}, üp {1} š ~~~~]", Draft),
    (Msg::FilesName, "[Ñàmé ~]", Draft),
    (Msg::FilesSize, "[Šîžé ~]", Draft),
    (Msg::FilesNone, "[Ñö fîléš ýét ~~~~]", Draft),
    (Msg::FilesBytes, "one:[{0#} býté ~~~]|other:[{0#} býtéš ~~~]", Draft),
    (Msg::FilesWasm, "[WébÀššémblý pröĝràm ~~~~~~]", Draft),
    (Msg::FilesRunIt, "[Rüñ ît fröm Térmîñàl: ~~~~~~~]", Draft),
    (Msg::FilesBinary, "[Bîñàrý dàtà ~~~]", Draft),
    (Msg::FilesSelect, "[Šéléçt à fîlé ~~~~]", Draft),
    (Msg::FilesOpen, "[Öpéñ ~]", Draft),
    (Msg::FilesDelete, "[Délété ~~]", Draft),
    (Msg::FilesLeftOver, "[léft övér ~~~]", Draft),
    (Msg::FilesUsed, "one:[{0} öf {1#} fîlé üšéd ~~~~~~~]|other:[{0} öf {1#} fîléš üšéd ~~~~~~~]", Draft),
    (Msg::FilesNoApp, "[Ñö àpp öpéñš {0} fîléš ýét ~~~~~~~~]", Draft),
    (Msg::FilesNoEnding, "[Ñö àpp öpéñš thîš fîlé: ît hàš ñö .md, .çšv ör .txt éñdîñĝ ~~~~~~~~~~~~~~~~~~~]", Draft),
    (Msg::FilesDamaged, "[{0} wàš dàmàĝéd bý à pöwér çüt; ñöt öpéñéd ~~~~~~~~~~~~~~]", Draft),
    (Msg::FilesNotAvailable, "[{0} îš ñöt àvàîlàblé ~~~~~~]", Draft),
    (Msg::FilesBusy, "[Ñöt öpéñéd: thé šhéll îš büšý ~~~~~~~~~]", Draft),
    (Msg::FilesNameBad, "[Thîš fîlé'š ñàmé çàññöt bé öpéñéd ~~~~~~~~~~~]", Draft),
    (Msg::FilesDeleteAsk, "[Préšš Délété àĝàîñ tö délété {0} ~~~~~~~~~~]", Draft),
    (Msg::FilesDeleted, "[Délétéd {0} ~~~]", Draft),
    (Msg::FilesSystem, "[{0} îš thé šýštém'š fîlé; ñöt délétéd ~~~~~~~~~~~~]", Draft),
    (Msg::ClockUtc, "[ÜTÇ ~]", Draft),
    (Msg::PowerAc, "[ÀÇ ~]", Draft),
    (Msg::CircleNoNet, "[Ñö ñétwörk ~~~]", Draft),
    (Msg::CircleNoAddress, "[Lîñk üp, ñö àddréšš ~~~~~~]", Draft),
    (Msg::CircleSummary, "one:[{0},  {1},  {2#} fîlé ~~~~~~~]|other:[{0},  {1},  {2#} fîléš ~~~~~~~]", Draft),
    (Msg::CircleDevice, "[Thîš dévîçé ~~~]", Draft),
    (Msg::CircleUp, "[Üp {0} š.  Šüpér ör Éšç çlöšéš thé Çîrçlé. ~~~~~~~~~~~~~~]", Draft),
    (Msg::NotesTitle, "[Ñötîfîçàtîöñš ~~~~]", Draft),
    (Msg::NotesNone, "[Ñöthîñĝ ñéw ~~~]", Draft),
    (Msg::NoteWelcome, "[Wélçömé tö ÀfrîŠövérà ~~~~~~~]", Draft),
    (Msg::TitleUnsigned, "[üñšîĝñéd ~~]", Draft),
    (Msg::TitleAnyway, "[Çlöšé àñýwàý ~~~~]", Draft),
    (Msg::SetLanguage, "[Làñĝüàĝé ~~]", Draft),
    (Msg::SetDraft, "[dràft ~]", Draft),
    (Msg::TermBack, "one:[{0#} lîñé bàçk, àñý kéý rétürñš ~~~~~~~~~~]|other:[{0#} lîñéš bàçk, àñý kéý rétürñš ~~~~~~~~~~]", Draft),
    (Msg::PowerTitle, "[Pöwér ~]", Draft),
    (Msg::PowerOff, "[Šhüt döwñ ~~~]", Draft),
    (Msg::PowerRestart, "[Réštàrt ~~]", Draft),
    (Msg::PowerOffAsk, "[Šhüt döwñ ñöw? ~~~~]", Draft),
    (Msg::PowerRestartAsk, "[Réštàrt ñöw? ~~~~]", Draft),
    (Msg::PowerUnsaved, "[Öpéñ àppš çlöšé wîthöüt šàvîñĝ. ~~~~~~~~~~]", Draft),
    (Msg::CircleBusy, "[Thé Térmîñàl îš büšý; trý àĝàîñ šööñ. ~~~~~~~~~~~~]", Draft),
    (Msg::PowerCancel, "[Çàñçél ~~]", Draft),
    (Msg::TrialMark, "[TRÎÀL ~]", Draft),
    (Msg::TrialPhrase, "[TRÎÀL üñšàvéd ~~~~]", Draft),
    (Msg::TrialNotice, "[Trîàl: ñöthîñĝ ýöü çhàñĝé îš šàvéd üñtîl véršîöñ {0} îš képt (üpdàtékéép). ~~~~~~~~~~~~~~~~~~~~~~~~]", Draft),
    (Msg::SetSpeedMode, "[Špééd mödé ~~~]", Draft),
    (Msg::SpeedPeak, "[Péàk Špééd ~~~]", Draft),
    (Msg::SpeedTogether, "[Rüñ Àll Töĝéthér ~~~~~]", Draft),
    (Msg::AdviserTitle, "[Špééd: {0}% RÀM, {1} mš ~~~~~~~]", Draft),
    (Msg::AdviserBody, "[Pàüšé îdlé àppš? ~~~~~]", Draft),
    (Msg::SetCloud, "[Çlöüd ~]", Draft),
    (Msg::CloudTitle, "[Çlöüd ~]", Draft),
    (Msg::CloudBack, "[Bàçk ~]", Draft),
    (Msg::CloudEnable, "[Çlöüd mödé ~~~]", Draft),
    (Msg::CloudPeers, "[Àçtîvé péérš: {0} ~~~~~]", Draft),
    (Msg::CloudServices, "[Šérvîçéš ~~]", Draft),
    (Msg::CloudAiWorker, "[ÀÎ wörkér ~~~]", Draft),
    (Msg::CloudAiJobs, "[ÀÎ jöbš: {0} ~~~~]", Draft),
    (Msg::CloudSvcHost, "[ÀfrîHöšt ~~]", Draft),
    (Msg::CloudSvcWall, "[ÀfrîWàll ~~]", Draft),
    (Msg::CloudSvcLink, "[ÀfrîLîñk ~~]", Draft),
    (Msg::CloudSvcSync, "[ÀfrîŠýñç ~~]", Draft),
    (Msg::CloudOn, "[Àçtîvé ~~]", Draft),
    (Msg::CloudOff, "[Öff ~]", Draft),
    (Msg::CloudStandby, "[Réàdý ~]", Draft),
    (Msg::CloudSetup, "[Šétüp Šérvér ~~~~]", Draft),
    (Msg::CloudSetupTitle, "[Šétüp Šérvér ~~~~]", Draft),
    (Msg::CloudConfirm, "[Çöñfîrm ~~]", Draft),
    (Msg::CloudCancel, "[Çàñçél ~~]", Draft),
    (Msg::CloudRollback, "[Röllbàçk ~~]", Draft),
    (Msg::CloudSetupPreview, "[Prévîéw réàdý (0 wrîtéš) ~~~~~~~~]", Draft),
    (Msg::CloudSetupApplied, "[Àpplîéd àtömîçàllý ~~~~~~]", Draft),
    (Msg::CloudSetupRolledBack, "[Rölléd bàçk šàfélý ~~~~~~]", Draft),
    (Msg::CloudSetupRefused, "[Réfüšéd (réàd-öñlý) ~~~~~~]", Draft),
    (Msg::CloudTabOverview, "[Övérvîéw ~~]", Draft),
    (Msg::CloudTabPairSync, "[Pàîr ~]", Draft),
    (Msg::CloudTabWebMail, "[Wéb ~]", Draft),
    (Msg::CloudTabNetAi, "[Ñét & ÀÎ ~~]", Draft),
    (Msg::CloudPairNow, "[Pàîr Ñéw PÇ ~~~]", Draft),
    (Msg::CloudSyncNow, "[Šýñç Štöràĝé ~~~~]", Draft),
    (Msg::CloudOpenMail, "[Öpéñ Wébmàîl ~~~~]", Draft),
    (Msg::CloudSvcSpot, "[ÀfrîŠpöt ~~]", Draft),
    (Msg::CloudQueued, "[Qüéüéd för šhéll prömpt ~~~~~~~]", Draft),
    (Msg::CloudBusy, "[Çlöšé rüññîñĝ àpp fîršt ~~~~~~~]", Draft),
    (Msg::CloudAiStatus, "[ÀÎ Çlüštér ~~~]", Draft),
    (Msg::CloudMailStatus, "[Çhéçk Màîl ~~~]", Draft),
    (Msg::ShotSaved, "[Šàvéd {0} ~~~]", Draft),
    (Msg::ShotNone, "[Öpéñ thé déšktöp fîršt ~~~~~~~]", Draft),
    (Msg::RecBadgeShort, "[RÉÇ]", Draft),
    (Msg::KaziTitle, "[Kàžî Tàškš ~~~]", Draft),
    (Msg::KaziAll, "[Àll ~]", Draft),
    (Msg::KaziOpen, "[Öpéñ ~]", Draft),
    (Msg::KaziDone, "[Döñé ~]", Draft),
    (Msg::KaziNone, "[Ñö tàškš ýét ~~~~]", Draft),
    (Msg::KaziClose, "[Çlöšé ~]", Draft),
    (Msg::PichaTitle, "[Pîçhà ~]", Draft),
    (Msg::PichaBrush, "[Brüšh ~]", Draft),
    (Msg::PichaBox, "[Böx ~]", Draft),
    (Msg::PichaRedact, "[Rédàçt ~~]", Draft),
    (Msg::PichaFlipShort, "[FlîpH]", Draft),
    (Msg::PichaInvertShort, "[Îñv]", Draft),
    (Msg::PichaSave, "[Šàvé ~]", Draft),
    (Msg::PichaClose, "[Çlöšé ~]", Draft),
    (Msg::PichaSaved, "[Šàvéd {0} ~~~]", Draft),
    (Msg::CloudSvcVpn, "[ÀfrîVPÑ ~~]", Draft),
    (Msg::AfrifindLocked, "[Dévîçé löçkéd ~~~~]", Draft),
    (Msg::StudioTitle, "[ÀfrîŠövérà Štüdîö ~~~~~]", Draft),
    (Msg::StudioBuildShort, "[Büîld]", Draft),
    (Msg::StudioRunShort, "[Rüñ]", Draft),
    (Msg::StudioSave, "[Šàvé ~]", Draft),
    (Msg::StudioClose, "[Çlöšé ~]", Draft),
    (Msg::StudioOutShort, "[Öütpüt]", Draft),
    (Msg::StudioReady, "[Réàdý ~]", Draft),
    (Msg::KaziAddShort, "[+ Àdd]", Draft),
    (Msg::KaziHintShort, "[Ñéw tàšk]", Draft),
    (Msg::FilesSearchShort, "[Šéàrçh]", Draft),
]);
// END qps

/// One value for a gap in a sentence.
#[derive(Clone, Copy)]
pub enum Arg<'a> {
    /// A number in plain digits (screen sizes, addresses' parts): never grouped.
    N(u64),
    /// A count or an amount, grouped the language's way (65,536 / 65 536 / 65.536).
    G(u64),
    /// A memory size in MiB, written as MiB or GiB (locale::memory).
    Mem(u64),
    S(&'a [u8]),
}

/// Plural forms (stage 5): a text that starts with a form name and a colon holds one text per form, split by `|`:
/// "one:{0#} core|other:{0#} cores". The gap marked `#` is the count that picks the form. A text without forms reads
/// the same for every number.
pub fn has_forms(s: &[u8]) -> bool {
    match s.iter().position(|&b| b == b':') {
        Some(i) => Form::from_name(&s[..i]).is_some(),
        None => false,
    }
}

/// The forms of a text with forms, in order: (form, its text), up to 6; a part that does not start with a known form
/// name and a colon is (None, the part), which `check` reports.
pub fn forms(s: &[u8]) -> ([(Option<Form>, &[u8]); 6], usize) {
    let mut out: [(Option<Form>, &[u8]); 6] = [(None, &[]); 6];
    let mut n = 0;
    for part in s.split(|&b| b == b'|') {
        if n == out.len() {
            break;
        }
        out[n] = match part.iter().position(|&b| b == b':') {
            Some(i) => match Form::from_name(&part[..i]) {
                Some(f) => (Some(f), &part[i + 1..]),
                None => (None, part),
            },
            None => (None, part),
        };
        n += 1;
    }
    (out, n)
}

fn form_text(s: &[u8], f: Form) -> Option<&[u8]> {
    let (fs, n) = forms(s);
    fs[..n].iter().find(|x| x.0 == Some(f)).map(|x| x.1)
}

/// The gaps marked `#` in a text, as a bit set (one bit when it is well made).
pub fn marks(s: &[u8]) -> u16 {
    let mut g = 0u16;
    let mut i = 0;
    while i + 3 < s.len() {
        if s[i] == b'{' && s[i + 1].is_ascii_digit() && s[i + 2] == b'#' && s[i + 3] == b'}' {
            g |= 1 << (s[i + 1] - b'0');
        }
        i += 1;
    }
    g
}

/// How often a plural form was missing and another stood in (the language's "other", then English).
static STAND_INS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn stand_ins() -> u32 {
    STAND_INS.load(Ordering::Relaxed)
}

/// The text for one number: the form `n` takes in language `l` (or "other" when there is no count), else the
/// language's "other" (counted); None when neither is there.
fn pick<'s>(l: Lang, s: &'s [u8], args: &[Arg]) -> Option<&'s [u8]> {
    if !has_forms(s) {
        return Some(s);
    }
    let mk = marks(s);
    let d = if mk == 0 { 99 } else { mk.trailing_zeros() as usize };
    let f = match args.get(d) {
        Some(Arg::N(v)) | Some(Arg::G(v)) | Some(Arg::Mem(v)) => super::locale::plural(l, *v),
        _ => Form::Other,
    };
    form_text(s, f).or_else(|| {
        STAND_INS.fetch_add(1, Ordering::Relaxed);
        form_text(s, Form::Other)
    })
}

/// Write the sentence for `m` in the desk's language, in the form its count needs, with its gaps filled through
/// `put`. A missing form falls back to the language's "other", then to the English.
pub fn fill_with(m: Msg, args: &[Arg], put: &mut dyn FnMut(&[u8])) {
    let (l, s) = source(current(), m);
    match pick(l, s, args) {
        Some(t) => fill_text_in(l, t, args, put),
        None => {
            STAND_INS.fetch_add(1, Ordering::Relaxed);
            let e = EN[m as usize].as_bytes();
            fill_text_in(Lang::En, pick(Lang::En, e, args).unwrap_or(e), args, put)
        }
    }
}

/// How many texts an id has in language `l` (its forms, or 1), for `desk lang fit`, which measures every one.
pub fn form_count(l: Lang, m: Msg) -> usize {
    let s = text_in(l, m);
    if has_forms(s) {
        forms(s).1
    } else {
        1
    }
}

/// Fill the `i`th form of an id's text in language `l` (`desk lang fit`).
pub fn fill_form_in(l: Lang, m: Msg, i: usize, args: &[Arg], put: &mut dyn FnMut(&[u8])) {
    let (src, s) = source(l, m);
    let t = if has_forms(s) { forms(s).0[i.min(5)].1 } else { s };
    fill_text_in(src, t, args, put)
}

/// Fill the gaps of a template the English way (the filler's selftest).
pub fn fill_text(s: &[u8], args: &[Arg], put: &mut dyn FnMut(&[u8])) {
    fill_text_in(Lang::En, s, args, put)
}

/// Fill the gaps of a template, numbers written the way of language `l`. `{d}` or `{d#}` (one digit) takes
/// `args[d]`; a gap with no argument writes nothing; any other byte, a lone `{` included, is copied as it is. Never
/// reads past the template.
pub fn fill_text_in(l: Lang, s: &[u8], args: &[Arg], put: &mut dyn FnMut(&[u8])) {
    let mut i = 0;
    let mut from = 0;
    while i < s.len() {
        let gap = if s[i] == b'{' && i + 2 < s.len() && s[i + 1].is_ascii_digit() {
            if s[i + 2] == b'}' {
                3
            } else if s[i + 2] == b'#' && i + 3 < s.len() && s[i + 3] == b'}' {
                4
            } else {
                0
            }
        } else {
            0
        };
        if gap > 0 {
            put(&s[from..i]);
            match args.get((s[i + 1] - b'0') as usize) {
                Some(Arg::N(v)) => {
                    let mut d = [0u8; 20];
                    let mut k = d.len();
                    let mut v = *v;
                    loop {
                        k -= 1;
                        d[k] = b'0' + (v % 10) as u8;
                        v /= 10;
                        if v == 0 {
                            break;
                        }
                    }
                    put(&d[k..]);
                }
                Some(Arg::G(v)) => super::locale::group(l, *v, put),
                Some(Arg::Mem(v)) => super::locale::memory(l, *v, put),
                Some(Arg::S(b)) => put(b),
                None => {}
            }
            i += gap;
            from = i;
        } else {
            i += 1;
        }
    }
    put(&s[from..]);
}

/// The language codes, for the `desk lang` usage line.
pub fn codes() -> &'static str {
    "en tw es fr pt id de tr hi mr ne"
}

/// For a language: (ids, drafts, checked, shown in English because there is no text yet). English counts its own
/// strings as checked.
pub fn counts(l: Lang) -> (usize, usize, usize, usize) {
    let t = match l {
        Lang::En => return (COUNT, 0, COUNT, 0),
        Lang::Tw => &TW,
        Lang::Es => &ES,
        Lang::Fr => &FR,
        Lang::Pt => &PT,
        Lang::Id => &ID,
        Lang::De => &DE,
        Lang::Tr => &TR,
        Lang::Hi => &HI,
        Lang::Mr => &MR,
        Lang::Ne => &NE,
        Lang::Qps => &QPS,
    };
    let (mut draft, mut checked, mut english) = (0, 0, 0);
    for (k, &(s, st)) in t.iter().enumerate() {
        // a safety word not yet checked is drawn in English, so it counts as English until checked
        if s.is_empty() || (is_safety(ALL[k]) && st != Status::Checked && !l.is_test()) {
            english += 1;
        } else if st == Status::Checked {
            checked += 1;
        } else {
            draft += 1;
        }
    }
    (COUNT, draft, checked, english)
}

/// Check every language's strings: the same gaps as the English, no combining marks (U+0300 to U+036F; the desk does
/// not place them over a letter yet), no em or en dashes, no ellipsis character and no double hyphen (the owner's
/// writing law). Each problem goes to `bad(code, id, why)`.
pub fn check(bad: &mut dyn FnMut(&str, &str, &str)) {
    // the test language too: its gaps and forms must hold like any language's
    for &l in LANGS.iter().chain([Lang::Qps].iter()) {
        for k in 0..COUNT {
            let s = text_in(l, ALL[k]);
            let en = EN[k].as_bytes();
            let (src, _) = source(l, ALL[k]);
            let count = marks(en);
            if has_forms(s) {
                let (fs, n) = forms(s);
                if fs[..n].iter().any(|f| f.0.is_none()) {
                    bad(l.code(), IDS[k], "a part without a form name");
                }
                for &f in [Form::Zero, Form::One, Form::Two, Form::Few, Form::Many, Form::Other].iter() {
                    let has = fs[..n].iter().any(|x| x.0 == Some(f));
                    if super::locale::uses(src, f) && !has {
                        bad(l.code(), IDS[k], "a plural form the language uses is missing");
                    } else if has && !super::locale::uses(src, f) {
                        bad(l.code(), IDS[k], "a plural form the language never uses");
                    }
                }
                let m = marks(s);
                if m.count_ones() != 1 || (count != 0 && m != count) {
                    bad(l.code(), IDS[k], "the counted gap {d#} is not the English one");
                }
                for x in fs[..n].iter() {
                    // a form may leave out its count ("one core" spelled out), never another gap
                    if gaps(x.1) & !m != gaps(en) & !m {
                        bad(l.code(), IDS[k], "gaps differ from the English");
                    }
                }
            } else if gaps(s) != gaps(en) {
                bad(l.code(), IDS[k], "gaps differ from the English");
            } else if marks(s) != 0 {
                bad(l.code(), IDS[k], "a counted gap {d#} without plural forms");
            }
            // stage 7 (the architect's ruling, 15 Nov): the string shaped through the desk's own face chain, as it is
            // drawn; no box or .notdef, and no dotted circle the shaper put before a broken cluster
            let (notdef, circles) = super::paint::shape::coverage(s);
            if notdef > 0 {
                bad(l.code(), IDS[k], "a character the desk's faces cannot draw");
            }
            if circles > 0 {
                bad(l.code(), IDS[k], "a broken cluster (the shaper put a dotted circle before it)");
            }
            let st = core::str::from_utf8(s).unwrap_or("");
            if st.is_empty() && !s.is_empty() {
                bad(l.code(), IDS[k], "not UTF-8");
            }
            if st.chars().any(|c| ('\u{300}'..='\u{36F}').contains(&c)) {
                bad(l.code(), IDS[k], "a combining mark");
            }
            if st.chars().any(|c| c == '\u{2013}' || c == '\u{2014}' || c == '\u{2026}') || st.contains("--") {
                bad(l.code(), IDS[k], "a dash or ellipsis the writing law bans");
            }
            // a safety word is never drawn from a draft
            let (own, status) = entry(l, ALL[k]);
            if is_safety(ALL[k]) && status != Status::Checked && !own.is_empty() && own != EN[k] && s == own.as_bytes() && l != Lang::En && !l.is_test() {
                bad(l.code(), IDS[k], "a safety word drawn from a draft");
            }
        }
    }
}

/// The gaps a template uses, as a bit set (bit d for `{d}`), so a test can check every language uses the same gaps
/// as its English.
#[allow(dead_code)]
pub fn gaps(s: &[u8]) -> u16 {
    let mut g = 0u16;
    let mut i = 0;
    while i + 2 < s.len() {
        if s[i] == b'{' && s[i + 1].is_ascii_digit() && s[i + 2] == b'}' {
            g |= 1 << (s[i + 1] - b'0');
            i += 3;
        } else if s[i] == b'{' && s[i + 1].is_ascii_digit() && s[i + 2] == b'#' && i + 3 < s.len() && s[i + 3] == b'}' {
            g |= 1 << (s[i + 1] - b'0');
            i += 4;
        } else {
            i += 1;
        }
    }
    g
}
