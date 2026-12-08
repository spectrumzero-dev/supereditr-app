//! The keyboard: the current layout's key codes, posting keys, and the event tap that watches for
//! double-press shortcuts and passes the review panel its keys.

use super::ax::{AXUIElementCreateSystemWide, Element};
use super::{accessibility_trusted, own_pid, trace};
use crate::double_press::{self, Chord};
use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
use core_foundation::data::CFData;
use core_foundation::string::CFStringRef;
use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: CFStringRef) -> *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: CFStringRef;
    fn UCKeyTranslate(
        layout: *const u8,
        key_code: u16,
        action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        unicode: *mut u16,
    ) -> i32;
    fn LMGetKbdType() -> u8;
}

// --- Keyboard -------------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Key {
    C,
    V,
}

static KEY_C: AtomicU16 = AtomicU16::new(8);
static KEY_V: AtomicU16 = AtomicU16::new(9);
/// What each key types with ⌘ held in the current layout.
static COMMAND_KEYS: Mutex<Vec<(u16, char)>> = Mutex::new(Vec::new());

/// Finds the key codes that type "c" and "v" in the current layout, so ⌘C/⌘V work on Dvorak,
/// AZERTY and others, and what each key means with ⌘ held. Text Input Sources must be queried on
/// the main thread.
pub fn refresh_keyboard_layout() {
    unsafe {
        let mut source = TISCopyCurrentKeyboardLayoutInputSource();
        let mut data = if source.is_null() {
            std::ptr::null()
        } else {
            TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData)
        };
        if data.is_null() {
            if !source.is_null() {
                CFRelease(source as CFTypeRef);
            }
            source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
            if source.is_null() {
                return;
            }
            data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        }
        if !data.is_null() {
            let layout = CFData::wrap_under_get_rule(data as _);
            let ptr = layout.bytes().as_ptr();
            let kbd = LMGetKbdType() as u32;
            let typed = |code: u16, modifiers: u32| {
                let mut dead = 0u32;
                let mut buf = [0u16; 4];
                let mut len = 0usize;
                let result =
                    UCKeyTranslate(ptr, code, 3, modifiers, kbd, 1, &mut dead, buf.len(), &mut len, buf.as_mut_ptr());
                (result == 0 && len == 1).then_some(buf[0])
            };
            let mut command_keys = Vec::new();
            for code in 0u16..128 {
                match typed(code, 0) {
                    Some(0x63) => KEY_C.store(code, Ordering::Relaxed),
                    Some(0x76) => KEY_V.store(code, Ordering::Relaxed),
                    _ => {}
                }
                // 1 is ⌘ in the form UCKeyTranslate takes modifiers. Some layouts, such as Dvorak's
                // "QWERTY ⌘", change their keys while it is held.
                if let Some(key) = typed(code, 1).and_then(|unit| char::from_u32(unit.into())) {
                    command_keys.push((code, key));
                }
            }
            *crate::platform::lock(&COMMAND_KEYS) = command_keys;
        }
        CFRelease(source as CFTypeRef);
    }
}

pub(super) fn post_command_key(pid: i32, key: Key) {
    let code = match key {
        Key::C => KEY_C.load(Ordering::Relaxed),
        Key::V => KEY_V.load(Ordering::Relaxed),
    };
    post_key(pid, code, CGEventFlags::CGEventFlagCommand);
}

/// Sends one key press with exactly `flags`, to `pid`, or as a keystroke to the front app when 0.
pub(super) fn post_key(pid: i32, code: u16, flags: CGEventFlags) -> bool {
    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else { return false };
    for down in [true, false] {
        let Ok(event) = CGEvent::new_keyboard_event(source.clone(), code, down) else { return false };
        // Explicit flags so modifiers still held from the hotkey don't leak into the key.
        event.set_flags(flags);
        if !accessibility_trusted(false) {
            return false;
        }
        if pid > 0 {
            event.post_to_pid(pid);
        } else {
            event.post(CGEventTapLocation::HID);
        }
    }
    true
}

// --- Double-press shortcuts ---------------------------------------------------------------

/// Marks events SuperEditr replays, so its own tap lets them through.
const REPLAY_MARK: i64 = 0x5345_4454; // "SEDT"
static DOUBLE_CHORDS: Mutex<Vec<Chord>> = Mutex::new(Vec::new());
static TAP_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Which keys the tap takes from the app for the panel (see `crate::review_keys`): none, esc alone
/// for a suggestion that opened by itself, or all the panel's keys for a review the user opened.
static REVIEW_KEYS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(TAP_OFFLINE);
const TAKE_NONE: u8 = 0;
const TAKE_ESCAPE: u8 = 1;
const TAKE_ALL: u8 = 2;
const TAP_OFFLINE: u8 = 3;

unsafe extern "C" {
    fn CGEventKeyboardGetUnicodeString(event: *const c_void, max: usize, actual: *mut usize, chars: *mut u16);
}

/// Physical keys a double press can use, by macOS virtual key code (ANSI positions, matching the
/// physical key codes that shortcut settings record).
const KEY_CODES: [(&str, u16); 36] = [
    ("A", 0),
    ("S", 1),
    ("D", 2),
    ("F", 3),
    ("H", 4),
    ("G", 5),
    ("Z", 6),
    ("X", 7),
    ("C", 8),
    ("V", 9),
    ("B", 11),
    ("Q", 12),
    ("W", 13),
    ("E", 14),
    ("R", 15),
    ("Y", 16),
    ("T", 17),
    ("1", 18),
    ("2", 19),
    ("3", 20),
    ("4", 21),
    ("6", 22),
    ("5", 23),
    ("9", 25),
    ("7", 26),
    ("8", 28),
    ("0", 29),
    ("O", 31),
    ("U", 32),
    ("I", 34),
    ("P", 35),
    ("L", 37),
    ("J", 38),
    ("K", 40),
    ("N", 45),
    ("M", 46),
];

/// Replaces the double-press shortcuts the tap watches for.
pub fn set_double_presses(chords: Vec<Chord>) {
    *crate::platform::lock(&DOUBLE_CHORDS) = chords;
}

/// Lets every key through, for example while Settings records a new shortcut.
pub fn pause_double_presses(paused: bool) {
    TAP_PAUSED.store(paused, Ordering::Relaxed);
}

/// Starts or stops passing the review panel's keys to it instead of the app. Returns false when
/// the tap isn't running (it waits for Accessibility access), so the keys can't be taken.
pub fn take_review_keys(take: bool) -> bool {
    set_review_keys(if take { TAKE_ALL } else { TAKE_NONE })
}

fn set_review_keys(keys: u8) -> bool {
    REVIEW_KEYS.try_update(Ordering::Relaxed, Ordering::Relaxed, |state| (state != TAP_OFFLINE).then_some(keys)).is_ok()
}

/// The app under review, or 0 for none: the tap takes the panel's keys only while this app has the
/// keyboard.
static REVIEW_APP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The app that has the keyboard, as last read by `watch_keyboard_app`, or 0 when it isn't known.
static KEYBOARD_APP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// How often the app with the keyboard is read while the panel takes keys. Short, so the first
/// key typed into a launcher that has just opened already goes to it.
const KEYBOARD_APP_EVERY: Duration = Duration::from_millis(40);

/// Names the app whose review the panel shows, or 0 for a notice, which belongs to no app.
pub fn set_review_app(pid: i32) {
    static WATCHING: std::sync::Once = std::sync::Once::new();
    REVIEW_APP.store(pid, Ordering::Relaxed);
    KEYBOARD_APP.store(0, Ordering::Relaxed);
    WATCHING.call_once(|| {
        let _ = std::thread::Builder::new().name("keyboard-app".into()).spawn(watch_keyboard_app);
    });
}

/// Keeps `KEYBOARD_APP` current while the panel takes keys for a review. The keyboard tap must
/// answer at once: a tap that waits on Accessibility stalls typing, and macOS turns off a tap that
/// is slow. So the question is asked here, and the tap reads the last answer.
fn watch_keyboard_app() {
    loop {
        let taking = matches!(REVIEW_KEYS.load(Ordering::Relaxed), TAKE_ALL | TAKE_ESCAPE)
            && REVIEW_APP.load(Ordering::Relaxed) != 0;
        if !taking {
            KEYBOARD_APP.store(0, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let pid = Element::from_create(unsafe { AXUIElementCreateSystemWide() })
            .and_then(|system| system.element("AXFocusedApplication"))
            .and_then(|app| app.pid())
            .unwrap_or(0);
        KEYBOARD_APP.store(pid, Ordering::Relaxed);
        std::thread::sleep(KEYBOARD_APP_EVERY);
    }
}

/// Whether something other than the app under review has the keyboard (see
/// `review_keys::keyboard_is_elsewhere`), from the last read.
fn keyboard_is_elsewhere() -> bool {
    crate::review_keys::keyboard_is_elsewhere(
        REVIEW_APP.load(Ordering::Relaxed),
        KEYBOARD_APP.load(Ordering::Relaxed),
        own_pid(),
    )
}

/// A suggestion that opened by itself shows: the tap takes esc alone from the app, to close the
/// panel, and every other key still reaches the app. Without the tap, esc reaches the app too.
pub fn take_escape_key() {
    set_review_keys(TAKE_ESCAPE);
}

/// Names a key press the panel takes while it takes all its keys (`all`) or esc alone, or `None`
/// for a key it leaves to the app or has no name for (F-keys, Home).
fn review_key(event: &CGEvent, code: u16, all: bool) -> Option<crate::review_keys::Key> {
    use foreign_types::ForeignType;
    let named = match code {
        36 | 76 => Some("Enter"),
        48 => Some("Tab"),
        49 => Some(" "),
        51 => Some("Backspace"),
        53 => Some("Escape"),
        117 => Some("Delete"),
        123 => Some("ArrowLeft"),
        124 => Some("ArrowRight"),
        125 => Some("ArrowDown"),
        126 => Some("ArrowUp"),
        _ => None,
    };
    let shortcut = || {
        // ⌘ alone is named by what the key types with ⌘ held. The event's own text can't be relied
        // on: a ⌘C posted to the session arrived without its "c", so it went to the app.
        let command_keys = crate::platform::lock(&COMMAND_KEYS);
        let key = command_keys.iter().find(|(c, _)| *c == code).map(|(_, key)| key.to_string());
        key.filter(|_| modifiers(event.get_flags()) == double_press::COMMAND)
    };
    let key = match named.map(str::to_string).or_else(shortcut) {
        Some(key) => key,
        None => {
            // The character the key types in the current layout, with ⇧ and ⌥ applied, as the web's
            // KeyboardEvent.key gives it.
            let mut chars = [0u16; 4];
            let mut len = 0;
            unsafe { CGEventKeyboardGetUnicodeString(event.as_ptr() as _, chars.len(), &mut len, chars.as_mut_ptr()) };
            let typed = String::from_utf16_lossy(&chars[..len.min(chars.len())]);
            // Control characters (⌃C) and the private-use codes of function keys aren't text.
            if typed.chars().any(|c| c.is_control() || ('\u{E000}'..='\u{F8FF}').contains(&c)) {
                return None;
            }
            typed
        }
    };
    let flags = event.get_flags();
    Some(crate::review_keys::Key {
        key,
        meta_key: flags.contains(CGEventFlags::CGEventFlagCommand),
        ctrl_key: flags.contains(CGEventFlags::CGEventFlagControl),
        alt_key: flags.contains(CGEventFlags::CGEventFlagAlternate),
        shift_key: flags.contains(CGEventFlags::CGEventFlagShift),
    })
    .filter(|key| if all { key.for_panel() } else { key.closes_panel() })
}

fn modifiers(flags: CGEventFlags) -> u8 {
    [
        (CGEventFlags::CGEventFlagCommand, double_press::COMMAND),
        (CGEventFlags::CGEventFlagControl, double_press::CONTROL),
        (CGEventFlags::CGEventFlagAlternate, double_press::ALT),
        (CGEventFlags::CGEventFlagShift, double_press::SHIFT),
    ]
    .into_iter()
    .filter(|(flag, _)| flags.contains(*flag))
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// Sends a held chord on to the app, as a press and release.
fn replay(chord: &Chord, proxy: Option<core_graphics::event::CGEventTapProxy>) {
    let Some(&(_, code)) = KEY_CODES.iter().find(|(key, _)| *key == chord.key) else { return };
    let mut flags = CGEventFlags::empty();
    for (bit, flag) in [
        (double_press::COMMAND, CGEventFlags::CGEventFlagCommand),
        (double_press::CONTROL, CGEventFlags::CGEventFlagControl),
        (double_press::ALT, CGEventFlags::CGEventFlagAlternate),
        (double_press::SHIFT, CGEventFlags::CGEventFlagShift),
    ] {
        if chord.modifiers & bit != 0 {
            flags |= flag;
        }
    }
    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else { return };
    for down in [true, false] {
        let Ok(event) = CGEvent::new_keyboard_event(source.clone(), code, down) else { continue };
        event.set_flags(flags);
        event.set_integer_value_field(core_graphics::event::EventField::EVENT_SOURCE_USER_DATA, REPLAY_MARK);
        // On the tap's thread, asking the system would hold up every key; use the last answer.
        let trusted = if proxy.is_some() { tap_trusted() } else { accessibility_trusted(false) };
        if !trusted {
            return;
        }
        match proxy {
            Some(proxy) => event.post_from_tap(proxy),
            None => event.post(CGEventTapLocation::Session),
        }
    }
}

/// The last answer to whether SuperEditr has Accessibility access, for the tap's thread, which
/// must not ask the system itself: until `AXIsProcessTrusted` returns, no key reaches any app.
static TAP_TRUSTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// When `TAP_TRUSTED` was last answered, in milliseconds since `trust_clock`'s start.
static TRUST_CHECKED_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The installed tap's run loop, which `watch_trust` stops when access is lost.
static TAP_RUN_LOOP: Mutex<Option<core_foundation::runloop::CFRunLoop>> = Mutex::new(None);
/// How often `watch_trust` asks.
const TRUST_EVERY: Duration = Duration::from_secs(1);
/// An answer this old is no answer: the tap comes out until the system answers again.
const TRUST_STALE: Duration = Duration::from_secs(5);

fn trust_clock() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Asks the system, and records the answer for `tap_trusted`. Never call this on the tap's thread
/// while the tap is on.
fn check_trust() -> bool {
    let trusted = accessibility_trusted(false);
    TAP_TRUSTED.store(trusted, Ordering::Relaxed);
    TRUST_CHECKED_AT.store(trust_clock(), Ordering::Relaxed);
    trusted
}

/// The last recorded answer, if it's recent. Doesn't ask the system.
fn tap_trusted() -> bool {
    trusted_now(TAP_TRUSTED.load(Ordering::Relaxed), TRUST_CHECKED_AT.load(Ordering::Relaxed), trust_clock())
}

fn trusted_now(trusted: bool, checked_at: u64, now: u64) -> bool {
    trusted && now.saturating_sub(checked_at) < TRUST_STALE.as_millis() as u64
}

/// Asks about Accessibility access once a second, off the tap's thread. When access is gone, it
/// wakes the tap's thread to remove the tap. If an answer is slow, only this thread waits for it.
fn watch_trust() {
    loop {
        std::thread::sleep(TRUST_EVERY);
        if !check_trust()
            && let Some(run_loop) = crate::platform::lock(&TAP_RUN_LOOP).as_ref()
        {
            run_loop.stop();
        }
    }
}

/// Starts watching for double-press shortcuts on a thread of its own. The tap needs Accessibility
/// access, so this waits for it; `on_fire` gets the index of the chord that was pressed twice.
/// While `take_review_keys` is on, the same tap takes the review panel's keys from the app and
/// gives them to `on_review_key`.
pub fn start_double_press_tap(
    on_fire: impl Fn(usize) + Send + Sync + 'static,
    on_review_key: impl Fn(crate::review_keys::Key) + Send + Sync + 'static,
) {
    std::thread::Builder::new().name("tap-trust".into()).spawn(watch_trust).expect("thread spawns");
    std::thread::Builder::new()
        .name("double-press".into())
        .spawn(move || {
            // The tap and its run loop belong to this thread.
            let mut owner =
                LiveTaps { on_fire: Arc::new(on_fire), on_review_key: Arc::new(on_review_key), installed: None };
            loop {
                own_tap(&mut owner);
            }
        })
        .expect("thread spawns");
}

/// Why the tap's run loop returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// macOS turned the tap off (a timeout or user-input notification), so no key can wait on it.
    TurnedOff,
    /// Something else stopped the loop: `watch_trust` on a no, the callback on a stale answer, or a
    /// stop meant for an earlier tap. The tap may still be on.
    Stopped,
    TimedOut,
    /// The run loop has nothing left to run.
    Finished,
}

/// What the double-press thread does to the system, so the order of its trust checks and tap
/// changes can be tested against a pretend one (`tests`). `LiveTaps` is the real one.
trait TapOwner {
    /// `watch_trust`'s last answer, if recent (`tap_trusted`). Doesn't ask the system.
    fn recorded_trust(&mut self) -> bool;
    /// Asks the system and records the answer (`check_trust`).
    fn ask_trust(&mut self) -> bool;
    /// Waits, with no tap installed, before trying again.
    fn wait(&mut self);
    /// Installs a tap on this thread's run loop. False when macOS refused it.
    fn install(&mut self) -> bool;
    /// Turns the installed tap on.
    fn enable(&mut self);
    /// Runs this thread's run loop for a while.
    fn run(&mut self) -> Wake;
    /// Removes the installed tap.
    fn remove(&mut self);
}

/// One pass of the double-press thread: waits for access, installs a tap, keeps it while access
/// lasts, and removes it. The thread runs this forever, so a later yes installs a new tap.
fn own_tap(owner: &mut impl TapOwner) {
    // No tap is installed here, so asking holds up no key.
    if !owner.ask_trust() || !owner.install() {
        owner.wait();
        return;
    }
    // While the tap is on, this thread only reads `watch_trust`'s answers.
    let mut enable = true;
    while owner.recorded_trust() {
        if enable {
            owner.enable();
        }
        match owner.run() {
            // Only when macOS turned the tap off, so that no key can wait on it, ask afresh before
            // turning it back on; on a no, remove the tap that's off rather than keep it. Any other
            // stop rereads the last answer.
            Wake::TurnedOff => {
                if !(owner.recorded_trust() && owner.ask_trust()) {
                    break;
                }
                enable = true;
            }
            Wake::Stopped | Wake::TimedOut => enable = false,
            Wake::Finished => break,
        }
    }
    owner.remove();
}

/// The real system: an event tap on the double-press thread's run loop.
struct LiveTaps {
    on_fire: Arc<dyn Fn(usize) + Send + Sync>,
    on_review_key: Arc<dyn Fn(crate::review_keys::Key) + Send + Sync>,
    installed: Option<InstalledTap>,
}

struct InstalledTap {
    tap: core_graphics::event::CGEventTap<'static>,
    source: core_foundation::runloop::CFRunLoopSource,
    run_loop: core_foundation::runloop::CFRunLoop,
    detector: Arc<double_press::Shared>,
    /// Set when macOS turns the tap off, the one stop after which the tap is known to be off. Any
    /// other stop may come while it's on, even from a stop meant for the last tap.
    turned_off: Arc<std::sync::atomic::AtomicBool>,
}

impl TapOwner for LiveTaps {
    fn recorded_trust(&mut self) -> bool {
        tap_trusted()
    }

    fn ask_trust(&mut self) -> bool {
        check_trust()
    }

    fn wait(&mut self) {
        std::thread::sleep(Duration::from_secs(2));
    }

    fn install(&mut self) -> bool {
        use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
        let detector = Arc::new(double_press::Shared::default());
        let turned_off = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tap = new_tap(detector.clone(), turned_off.clone(), self.on_fire.clone(), self.on_review_key.clone());
        let Ok(tap) = tap else { return false };
        let Ok(source) = tap.mach_port().create_runloop_source(0) else { return false };
        let run_loop = CFRunLoop::get_current();
        run_loop.add_source(&source, unsafe { kCFRunLoopDefaultMode });
        *crate::platform::lock(&TAP_RUN_LOOP) = Some(CFRunLoop::get_current());
        REVIEW_KEYS.store(TAKE_NONE, Ordering::Relaxed);
        self.installed = Some(InstalledTap { tap, source, run_loop, detector, turned_off });
        true
    }

    fn enable(&mut self) {
        if let Some(installed) = &self.installed {
            installed.tap.enable();
        }
    }

    fn run(&mut self) -> Wake {
        use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode};
        match CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::from_secs(1), false) {
            CFRunLoopRunResult::Stopped
                if self
                    .installed
                    .as_ref()
                    .is_some_and(|installed| installed.turned_off.swap(false, Ordering::Relaxed)) =>
            {
                Wake::TurnedOff
            }
            CFRunLoopRunResult::Stopped => Wake::Stopped,
            CFRunLoopRunResult::TimedOut => Wake::TimedOut,
            _ => Wake::Finished,
        }
    }

    fn remove(&mut self) {
        let Some(InstalledTap { tap, source, run_loop, detector, .. }) = self.installed.take() else { return };
        *crate::platform::lock(&TAP_RUN_LOOP) = None;
        REVIEW_KEYS.store(TAP_OFFLINE, Ordering::Relaxed);
        run_loop.remove_source(&source, unsafe { core_foundation::runloop::kCFRunLoopDefaultMode });
        drop(tap); // Invalidates its Mach port.
        // A pending timeout belongs to this tap. Cancel it before installing another one, and pass a
        // press it still held on to the app now. `replay` asks first, and with no tap installed,
        // asking holds up no key.
        let held = detector.retire();
        let chord = held.and_then(|i| crate::platform::lock(&DOUBLE_CHORDS).get(i).cloned());
        if let Some(chord) = chord {
            replay(&chord, None);
        }
    }
}

/// Creates the event tap that watches for double presses and takes the review
/// panel's keys.
fn new_tap(
    detector: Arc<double_press::Shared>,
    turned_off: Arc<std::sync::atomic::AtomicBool>,
    on_fire: Arc<dyn Fn(usize) + Send + Sync>,
    on_review_key: Arc<dyn Fn(crate::review_keys::Key) + Send + Sync>,
) -> Result<core_graphics::event::CGEventTap<'static>, ()> {
    use core_foundation::runloop::CFRunLoop;
    use core_graphics::event::{
        CGEventTap, CGEventTapOptions, CGEventTapPlacement, CGEventType, CallbackResult, EventField,
    };
    CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        vec![CGEventType::KeyDown],
        move |proxy, kind, event| {
            if matches!(kind, CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput) {
                // Return to the owner loop to recheck trust before enabling the tap.
                // macOS has turned the tap off, so that check holds up no key.
                turned_off.store(true, Ordering::Relaxed);
                CFRunLoop::get_current().stop();
                return CallbackResult::Keep;
            }
            if !tap_trusted() {
                // No recent answer: take nothing, and have the owner remove the tap.
                CFRunLoop::get_current().stop();
                return CallbackResult::Keep;
            }
            if !matches!(kind, CGEventType::KeyDown)
                || TAP_PAUSED.load(Ordering::Relaxed)
                || event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == REPLAY_MARK
            {
                return CallbackResult::Keep;
            }
            let chords = crate::platform::lock(&DOUBLE_CHORDS).clone();
            let code = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            let key = KEY_CODES.iter().find(|(_, c)| *c == code).map(|(key, _)| *key);
            let mods = modifiers(event.get_flags());
            let matched = key.and_then(|key| chords.iter().position(|c| c.key == key && c.modifiers == mods));
            // A double-press shortcut still works during a review (⌘E E starts a new one).
            let taking = REVIEW_KEYS.load(Ordering::Relaxed);
            if matched.is_none() && taking != TAKE_NONE {
                let key = review_key(event, code, taking == TAKE_ALL).filter(|_| !keyboard_is_elsewhere());
                // Shortcuts are what can reach the wrong place. A key code, so never text.
                if taking == TAKE_ALL && mods & (double_press::COMMAND | double_press::CONTROL) != 0 {
                    let to = if key.is_some() { "the panel" } else { "the app" };
                    trace(format_args!("review: ⌘ or ⌃ with key code {code} goes to {to}"));
                }
                if let Some(key) = key {
                    on_review_key(key);
                    return CallbackResult::Drop;
                }
            }
            if chords.is_empty() {
                return CallbackResult::Keep;
            }
            let autorepeat = event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0;
            let step = detector.press(matched, autorepeat, Instant::now());
            if let Some(held) = step.replay.and_then(|i| chords.get(i)) {
                replay(held, Some(proxy));
            }
            if let Some(generation) = step.hold {
                let detector = detector.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(double_press::WINDOW);
                    // Keys typed meanwhile don't wait for this replay (`Shared`).
                    detector.expire(generation, |held| {
                        // Not in the `if let`, which would hold the lock through the replay.
                        let chord = crate::platform::lock(&DOUBLE_CHORDS).get(held).cloned();
                        if let Some(chord) = chord {
                            replay(&chord, None);
                        }
                    });
                });
            }
            if let Some(index) = step.fire {
                on_fire(index);
            }
            if step.pass { CallbackResult::Keep } else { CallbackResult::Drop }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tap_trusts_only_a_recent_yes() {
        let stale = TRUST_STALE.as_millis() as u64;
        assert!(trusted_now(true, 10_000, 10_000 + TRUST_EVERY.as_millis() as u64));
        assert!(!trusted_now(false, 10_000, 10_000), "access was revoked");
        // `watch_trust` is stuck waiting for the system: the tap comes out rather than outlive a
        // revocation nobody could see.
        assert!(!trusted_now(true, 10_000, 10_000 + stale));
    }

    /// What the double-press thread did, in order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        /// Read `watch_trust`'s last answer and got this.
        Read(bool),
        /// Asked the system and got this.
        Ask(bool),
        Wait,
        /// Installed tap number n, counting from 1.
        Install(usize),
        Enable(usize),
        Run(usize),
        Remove(usize),
    }
    use Call::*;

    /// A pretend system for `own_tap`. The system answers from a list, the run loop wakes from a
    /// list, and `watch_trust`, on its own thread, records a new answer right after any chosen step
    /// of the double-press thread, so a test can change the answer between any two steps.
    struct PretendSystem {
        /// What the system answers each time it's asked, in order.
        system: std::collections::VecDeque<bool>,
        /// Why each run of the run loop returns, in order; `Finished` once the list runs out.
        wakes: std::collections::VecDeque<Wake>,
        /// `watch_trust`'s answers: after the first step equal to the step given, it records the
        /// answer given. A recorded no also stands for an answer gone stale.
        watcher: std::collections::VecDeque<(Call, bool)>,
        /// The answer `watch_trust` last recorded, recent.
        recorded: bool,
        installed: Option<usize>,
        taps: usize,
        calls: Vec<Call>,
    }

    impl PretendSystem {
        fn new(system: &[bool], wakes: &[Wake], watcher: &[(Call, bool)]) -> Self {
            PretendSystem {
                system: system.iter().copied().collect(),
                wakes: wakes.iter().copied().collect(),
                watcher: watcher.iter().copied().collect(),
                recorded: false,
                installed: None,
                taps: 0,
                calls: Vec::new(),
            }
        }

        fn step(&mut self, call: Call) {
            self.calls.push(call);
            if self.watcher.front().is_some_and(|(after, _)| *after == call) {
                self.recorded = self.watcher.pop_front().expect("checked").1;
            }
        }

        fn tap(&self) -> usize {
            self.installed.expect("a tap is installed")
        }

        /// The calls that ask the system or change the tap, without reads of the recorded answer.
        fn changes(&self) -> Vec<Call> {
            self.calls.iter().copied().filter(|call| !matches!(call, Read(_))).collect()
        }
    }

    impl TapOwner for PretendSystem {
        fn recorded_trust(&mut self) -> bool {
            let trusted = self.recorded;
            self.step(Read(trusted));
            trusted
        }

        fn ask_trust(&mut self) -> bool {
            let trusted = self.system.pop_front().expect("the test says what the system answers");
            self.recorded = trusted;
            self.step(Ask(trusted));
            trusted
        }

        fn wait(&mut self) {
            assert_eq!(self.installed, None, "waits only with no tap installed");
            self.step(Wait);
        }

        fn install(&mut self) -> bool {
            assert_eq!(self.installed, None, "one tap at a time");
            self.taps += 1;
            self.installed = Some(self.taps);
            self.step(Install(self.taps));
            true
        }

        fn enable(&mut self) {
            let tap = self.tap();
            self.step(Enable(tap));
        }

        fn run(&mut self) -> Wake {
            let tap = self.tap();
            self.step(Run(tap));
            self.wakes.pop_front().unwrap_or(Wake::Finished)
        }

        fn remove(&mut self) {
            let tap = self.tap();
            self.installed = None;
            self.step(Remove(tap));
        }
    }

    #[test]
    fn a_tap_macos_turned_off_is_removed_when_the_recheck_says_no() {
        // The recheck says no, and `watch_trust` records a yes before the loop reads its answer
        // again, as it does when access comes back at once or the system's answers disagree.
        let mut system = PretendSystem::new(&[true, false, false, true], &[Wake::TurnedOff], &[(Ask(false), true)]);
        own_tap(&mut system);
        assert_eq!(
            system.changes(),
            [Ask(true), Install(1), Enable(1), Run(1), Ask(false), Remove(1)],
            "the tap that's off comes out, rather than stay installed and off while the recorded answer says yes"
        );
        // No while the system says no, then a later yes installs a new tap in the same process.
        own_tap(&mut system);
        own_tap(&mut system);
        assert_eq!(system.changes()[6..], [Ask(false), Wait, Ask(true), Install(2), Enable(2), Run(2), Remove(2)]);
    }

    #[test]
    fn a_tap_macos_turned_off_is_removed_when_the_recorded_answer_is_stale() {
        // The recorded answer goes stale while the tap is off, so the recheck doesn't ask; then
        // `watch_trust` records a yes before the loop reads its answer again.
        let mut system = PretendSystem::new(&[true, true], &[Wake::TurnedOff], &[(Run(1), false), (Read(false), true)]);
        own_tap(&mut system);
        assert_eq!(
            system.changes(),
            [Ask(true), Install(1), Enable(1), Run(1), Remove(1)],
            "with no recent answer, the tap that's off comes out without asking the system"
        );
        own_tap(&mut system);
        assert_eq!(system.changes()[5..], [Ask(true), Install(2), Enable(2), Run(2), Remove(2)]);
    }

    #[test]
    fn a_tap_macos_turned_off_is_turned_back_on_when_the_recheck_says_yes() {
        let mut system = PretendSystem::new(&[true, true], &[Wake::TurnedOff, Wake::TimedOut], &[]);
        own_tap(&mut system);
        assert_eq!(
            system.changes(),
            [Ask(true), Install(1), Enable(1), Run(1), Ask(true), Enable(1), Run(1), Run(1), Remove(1)],
            "the same tap goes back on; a timeout leaves it as it is, and only a recheck asks the system"
        );
    }

    #[test]
    fn a_no_from_the_watcher_removes_the_tap_without_asking_the_system() {
        // `watch_trust` records a no and stops the run loop, a stop that says nothing of the tap.
        let mut system = PretendSystem::new(&[true], &[Wake::Stopped], &[(Run(1), false)]);
        own_tap(&mut system);
        assert_eq!(system.changes(), [Ask(true), Install(1), Enable(1), Run(1), Remove(1)]);
    }
}
