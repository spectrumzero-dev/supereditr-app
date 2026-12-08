//! The low-level keyboard hook (`WH_KEYBOARD_LL`), which watches for double-press shortcuts and
//! passes the review panel its keys, so the panel never needs the keyboard and the reviewed window
//! stays in front.
//!
//! What the hook does with each key is decided by `crate::key_hook`, over plain data. This module
//! is the part only Windows runs:
//!
//! - **The hook's thread** installs the hook and runs a message loop, since Windows calls the hook
//!   on the thread that installed it. Windows removes a hook that takes too long to answer
//!   (`LowLevelHooksTimeout`) without saying so, so the callback only decides and hands anything
//!   slow, such as running an action or a key for the panel, to a worker thread. While the user is
//!   active, the thread sends itself a tagged probe key every few seconds; a probe the hook never
//!   saw means Windows removed it, and it is installed again (`key_hook::own_hook`).
//! - **A guard thread** follows the window in front and the focused control, and turns the hook's
//!   decisions off while an excluded app or a password field is in front, so not one key there is
//!   looked at for SuperEditr.
//! - **A mouse hook** runs only while the panel takes keys. A click outside SuperEditr's windows is
//!   the user moving on, which the panel can't see by focus, since it never had it.
//!
//! Until the hook is installed, `take_review_keys` returns false, and the panel takes keyboard
//! focus instead, as it did before the hook.

use super::{input, own_pid, trace, window};
use crate::double_press::{self, ALT, COMMAND, CONTROL, SHIFT};
use crate::key_hook::{self, Context, Event, HookOwner, Keyboard, Origin, Probe, Wake};
use crate::platform::log_lines::KeyboardHookInstalled;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{VARIANT, VariantToInt32};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromEvent, HWINEVENTHOOK, IAccessible, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, GetLastInputInfo, LASTINPUTINFO, ToUnicodeEx, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG,
    MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
    PostThreadMessageW, QS_ALLINPUT, STATE_SYSTEM_PROTECTED, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WindowFromPoint,
};

/// The double-press shortcuts, as modifiers and a virtual key, in the order `on_fire` numbers them.
static CHORDS: Mutex<Vec<(u8, u16)>> = Mutex::new(Vec::new());
/// Settings is recording a shortcut.
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The panel wants its keys.
static TAKING: AtomicBool = AtomicBool::new(false);
/// The panel shows, so a click elsewhere closes it (`watch_clicks`).
static CLICKS: AtomicBool = AtomicBool::new(false);
/// The hook is installed, so the panel's keys can be taken.
static ONLINE: AtomicBool = AtomicBool::new(false);
/// The app under review, or 0 for a notice.
static REVIEW_APP: AtomicI32 = AtomicI32::new(0);
/// An excluded app is in front.
static EXCLUDED: AtomicBool = AtomicBool::new(false);
/// A password field has the keyboard.
static PASSWORD: AtomicBool = AtomicBool::new(false);
/// The hook's thread, for messages to it; 0 until it runs.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
/// When the hook last saw a key, in the tick count Windows stamps input with.
static LAST_SEEN: AtomicU32 = AtomicU32::new(0);
/// The hook saw the probe key.
static PROBE_SEEN: AtomicBool = AtomicBool::new(false);
/// The copy keys the user pressed into an app (`key_hook::is_copy_key`), counted by the hook.
static USER_COPIES: AtomicU64 = AtomicU64::new(0);
/// When the hook last saw a copy key from anyone (`GetTickCount`), or 0 for never.
static COPY_KEY_SEEN: AtomicU32 = AtomicU32::new(0);
/// Whether SuperEditr never reads an app, by its program file name (`review::never_read`).
type Rule = Box<dyn Fn(&str) -> bool + Send + Sync>;
/// Which apps SuperEditr never reads.
static NEVER_READ: OnceLock<Rule> = OnceLock::new();
/// What a click outside SuperEditr's windows does while the panel takes keys.
static ON_CLICK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
/// What the hook hands off: everything that could take a while.
static WORK: OnceLock<Sender<Work>> = OnceLock::new();
/// Set by the Windows UI driver: the hook removes itself on F24, as Windows removes a hook, without
/// telling the rest of SuperEditr, so the driver can watch the probe notice and the hook come back.
/// Nothing else sets it. A slow hook would be closer to the real thing, but Windows doesn't remove a
/// hook the first time it is slow, and how many times it takes isn't documented. Set by anyone else,
/// it does no more than make SuperEditr install its hook again.
const DROP_VARIABLE: &str = "SUPEREDITR_TEST_DROP_HOOK_ON_F24";
const VK_F24: u16 = 0x87;

/// Posted to the hook's thread: install or remove the mouse hook, as [`clicks_wanted`] now says.
const MOUSE: u32 = WM_APP + 0x4B;

enum Work {
    Fire(usize),
    Key(crate::review_keys::Key),
    /// Replay this held press after `double_press::WINDOW` unless a second press came.
    Hold(u64, Arc<double_press::Shared>),
    Click(POINT),
}

/// What the hook's thread keeps: the callback runs on it, so it needs no lock.
struct Hooked {
    keyboard: Keyboard,
    detector: Arc<double_press::Shared>,
    /// The hook, when it removes itself on F24 (`DROP_VARIABLE`).
    drop_on_f24: Option<HHOOK>,
}

thread_local! {
    static HOOKED: RefCell<Option<Hooked>> = const { RefCell::new(None) };
    static MOUSE_HOOK: RefCell<Option<HHOOK>> = const { RefCell::new(None) };
}

/// Replaces the double-press shortcuts the hook watches for.
pub fn set_double_presses(chords: Vec<double_press::Chord>) {
    let chords = chords.iter().filter_map(|chord| Some((chord.modifiers, crate::keys::vk(&chord.key)?))).collect();
    *crate::platform::lock(&CHORDS) = chords;
}

/// Lets every key through, for example while Settings records a new shortcut.
pub fn pause_double_presses(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

/// Starts or stops passing the review panel's keys to it instead of the app. Returns false when the
/// hook isn't installed, so the keys can't be taken and the panel takes focus instead.
pub fn take_review_keys(take: bool) -> bool {
    TAKING.store(take, Ordering::SeqCst);
    update_mouse_hook();
    ONLINE.load(Ordering::Relaxed)
}

/// Starts or stops telling the click callback (`set_on_click`) about clicks outside SuperEditr's
/// windows: on while the panel shows, so a click elsewhere closes an automatic suggestion, which
/// takes no keys, as it closes a review that does.
pub fn watch_clicks(on: bool) {
    CLICKS.store(on, Ordering::SeqCst);
    update_mouse_hook();
}

/// Whether the mouse hook is wanted: while the panel takes keys or shows.
fn clicks_wanted() -> bool {
    TAKING.load(Ordering::SeqCst) || CLICKS.load(Ordering::SeqCst)
}

/// Has the hook's thread install or remove the mouse hook, as [`clicks_wanted`] now says.
fn update_mouse_hook() {
    // Before the hook's thread runs, its first install asks `clicks_wanted` itself.
    let thread = HOOK_THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: the message carries no pointers.
        let _ = unsafe { PostThreadMessageW(thread, MOUSE, WPARAM(0), LPARAM(0)) };
    }
}

/// How many copy keys the user has pressed into an app that the hook saw: it tells the user's keys
/// from SuperEditr's own by their tag, which the key state can't. The count only grows, and only
/// while the hook is installed, so a change between two readings is a copy key the user pressed,
/// even if the hook was installed or removed in between.
pub fn user_copies() -> u64 {
    USER_COPIES.load(Ordering::Relaxed)
}

/// Whether the hook saw a copy key, from anyone, within `within`. The hook sees each key before
/// Windows marks it down, so a copy key down now that it didn't see means Windows removed it.
pub fn saw_copy_key(within: Duration) -> bool {
    let at = COPY_KEY_SEEN.load(Ordering::Relaxed);
    // SAFETY: takes no arguments.
    let now = unsafe { GetTickCount() };
    at != 0 && ONLINE.load(Ordering::Relaxed) && now.wrapping_sub(at) < within.as_millis() as u32
}

/// Names the app whose review the panel shows, or 0 for a notice, which belongs to no app.
pub fn set_review_app(pid: i32) {
    REVIEW_APP.store(pid, Ordering::Relaxed);
}

/// Tells the hook which apps SuperEditr never reads, by program file name. Call once, before
/// [`start`].
pub fn set_never_read(never_read: impl Fn(&str) -> bool + Send + Sync + 'static) {
    let _ = NEVER_READ.set(Box::new(never_read));
}

/// Tells the hook what a click outside SuperEditr's windows does while the panel shows: the
/// user has moved on, which the panel can't tell by losing focus, since it never had it. Call once,
/// before [`start`].
pub fn set_on_click(on_click: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CLICK.set(Box::new(on_click));
}

/// Starts the hook's thread, its worker and the guard thread. `on_fire` gets the index of the
/// double press that was pressed twice, and `on_review_key` each key for the panel.
pub fn start(
    on_fire: impl Fn(usize) + Send + Sync + 'static,
    on_review_key: impl Fn(crate::review_keys::Key) + Send + Sync + 'static,
) {
    let (work, inbox) = channel();
    if WORK.set(work).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("keyboard work".into()).spawn(move || {
        for work in inbox {
            match work {
                Work::Fire(index) => on_fire(index),
                Work::Key(key) => on_review_key(key),
                Work::Hold(generation, detector) => {
                    let _ = std::thread::Builder::new().name("double press".into()).spawn(move || {
                        std::thread::sleep(double_press::WINDOW);
                        // Keys typed meanwhile don't wait for this replay (`Shared`).
                        detector.expire(generation, replay);
                    });
                }
                Work::Click(point) => {
                    if let Some(on_click) = ON_CLICK.get().filter(|_| !on_own_window(point)) {
                        on_click();
                    }
                }
            }
        }
    });
    let _ = std::thread::Builder::new().name("keyboard guard".into()).spawn(guard);
    let drop_on_f24 = std::env::var_os(DROP_VARIABLE).is_some();
    let _ = std::thread::Builder::new().name("keyboard hook".into()).spawn(move || {
        // Windows gives a thread its message queue the first time it asks for a message, and
        // `PostThreadMessageW` to a thread without one fails: ask before telling anyone the thread.
        let mut message = MSG::default();
        // SAFETY: `message` is a live local; PM_NOREMOVE leaves any message where it is.
        let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
        // SAFETY: takes no arguments.
        HOOK_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
        let mut owner = LiveHook { hook: None, again: false, last_probed: 0, quit: false, drop_on_f24 };
        while key_hook::own_hook(&mut owner) {}
    });
}

/// Whether a click at `point` landed on one of SuperEditr's own windows: the panel or Settings.
fn on_own_window(point: POINT) -> bool {
    // SAFETY: takes and returns plain values; a window gone meanwhile leaves `pid` 0.
    unsafe {
        let root = GetAncestor(WindowFromPoint(point), GA_ROOT);
        let mut pid = 0;
        GetWindowThreadProcessId(root, Some(&mut pid));
        pid as i32 == own_pid()
    }
}

/// The modifier keys held now, as `double_press` bits, each with the key that holds it.
fn held_modifiers() -> Vec<(u8, u16)> {
    [
        (CONTROL, [VK_LCONTROL, VK_RCONTROL]),
        (ALT, [VK_LMENU, VK_RMENU]),
        (SHIFT, [VK_LSHIFT, VK_RSHIFT]),
        (COMMAND, [VK_LWIN, VK_RWIN]),
    ]
    .into_iter()
    .filter_map(|(bit, sides)| sides.into_iter().find(|&vk| input::held(vk)).map(|vk| (bit, vk.0)))
    .collect()
}

fn modifiers() -> u8 {
    [(CONTROL, VK_CONTROL), (ALT, VK_MENU), (SHIFT, VK_SHIFT), (COMMAND, VK_LWIN), (COMMAND, VK_RWIN)]
        .into_iter()
        .filter(|&(_, vk)| input::held(vk))
        .fold(0, |bits, (bit, _)| bits | bit)
}

/// Sends a held chord on to the app.
fn replay(index: usize) {
    let chord = crate::platform::lock(&CHORDS).get(index).copied();
    if let Some(chord) = chord {
        input::send_keys(&key_hook::replay_keys(chord, &held_modifiers()));
    }
}

/// What `vk` types in the layout of the window in front, with Shift and AltGr as given.
fn typed(vk: u16, scan: u32, shift: bool, altgr: bool) -> Option<String> {
    // SAFETY: takes and returns plain values.
    let layout = unsafe { GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), None)) };
    let mut state = [0u8; 256];
    if shift {
        state[usize::from(VK_SHIFT.0)] = 0x80;
    }
    if altgr {
        for vk in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU] {
            state[usize::from(vk.0)] = 0x80;
        }
    }
    let mut buffer = [0u16; 8];
    // Flag 4 leaves the keyboard's state alone, so a dead key the app is waiting on isn't lost.
    // SAFETY: the buffers are live locals of the sizes passed.
    let n = unsafe { ToUnicodeEx(u32::from(vk), scan, &state, &mut buffer, 4, Some(layout)) };
    let n = (n.unsigned_abs() as usize).min(buffer.len());
    (n > 0).then(|| String::from_utf16_lossy(&buffer[..n]))
}

/// The process whose window is in front, or 0.
fn foreground_pid() -> i32 {
    let mut pid = 0;
    // SAFETY: `pid` is a live local.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid as i32
}

/// Decides what to do with one key, does what can be done at once, and hands the rest to the
/// worker. Returns whether to keep the key from every app.
fn on_key(info: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    LAST_SEEN.store(info.time, Ordering::Relaxed);
    let origin = match info.dwExtraInfo {
        input::TAG => Origin::Ours,
        input::PROBE_TAG => Origin::Probe,
        _ => Origin::User,
    };
    let vk = info.vkCode as u16;
    let modifiers = modifiers();
    let event = Event { vk, down, origin, modifiers, altgr: modifiers & CONTROL != 0 && input::held(VK_RMENU) };
    let taking = TAKING.load(Ordering::Relaxed);
    // 0, not SuperEditr's own process as on macOS: here the panel never has the keyboard, so one of
    // SuperEditr's windows in front (the panel focused after `/`, or Settings) has it itself, and
    // its keys must reach it. The Playground's review, whose app is SuperEditr, still takes them.
    let elsewhere =
        taking && crate::review_keys::keyboard_is_elsewhere(REVIEW_APP.load(Ordering::Relaxed), foreground_pid(), 0);
    let paused = PAUSED.load(Ordering::Relaxed);
    let off = EXCLUDED.load(Ordering::Relaxed) || PASSWORD.load(Ordering::Relaxed);
    // The lock is let go before a replay, which takes it again.
    let decided = HOOKED.with_borrow_mut(|hooked| {
        let chords = crate::platform::lock(&CHORDS);
        let context = Context { paused, off, taking, elsewhere, chords: &chords };
        let hooked = hooked.as_mut()?;
        if vk == VK_F24
            && down
            && origin == Origin::User
            && let Some(hook) = hooked.drop_on_f24.take()
        {
            // SAFETY: the hook this thread installed. Windows calls it no more after this key.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
        let typed = |vk, shift, altgr| typed(vk, info.scanCode, shift, altgr);
        let outcome = hooked.keyboard.decide(&event, &context, typed, &hooked.detector, Instant::now());
        Some((outcome, hooked.detector.clone()))
    });
    let Some((outcome, detector)) = decided else { return false };
    if key_hook::is_copy_key(&event) {
        // SAFETY: takes no arguments.
        COPY_KEY_SEEN.store(unsafe { GetTickCount() }.max(1), Ordering::Relaxed);
        if key_hook::is_user_copy(&event, &outcome) {
            USER_COPIES.fetch_add(1, Ordering::Relaxed);
        }
    }
    if outcome.probe {
        PROBE_SEEN.store(true, Ordering::Relaxed);
    }
    if let Some(key) = key_hook::selection_key(&event, &outcome, off) {
        super::selections::key(key);
    }
    let work = WORK.get();
    if let Some(key) = outcome.panel
        && let Some(work) = work
    {
        let _ = work.send(Work::Key(key));
    }
    if let Some(step) = &outcome.step {
        // Sent from here, before this key's copy, so the app sees them in the order typed.
        if let Some(held) = step.replay {
            replay(held);
        }
        if outcome.resend {
            input::press_again(vk, info.scanCode as u16, info.flags.contains(LLKHF_EXTENDED));
        }
        if let Some(work) = work {
            if let Some(generation) = step.hold {
                let _ = work.send(Work::Hold(generation, detector));
            }
            if let Some(index) = step.fire {
                let _ = work.send(Work::Fire(index));
            }
        }
    }
    if outcome.mask {
        input::nudge();
    }
    outcome.swallow
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for `HC_ACTION`, `lparam` points to the key's `KBDLLHOOKSTRUCT`.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if on_key(info, down) {
            return LRESULT(1);
        }
    }
    // SAFETY: passes on, unchanged, what Windows gave this hook.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
        && let Some(work) = WORK.get()
    {
        // SAFETY: for `HC_ACTION`, `lparam` points to the click's `MSLLHOOKSTRUCT`.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let _ = work.send(Work::Click(info.pt));
    }
    // SAFETY: passes on, unchanged, what Windows gave this hook.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Installs or removes the mouse hook, on the hook's thread.
fn set_mouse_hook(on: bool) {
    MOUSE_HOOK.with_borrow_mut(|hook| match (on, hook.take()) {
        (true, None) => {
            // SAFETY: `mouse_hook` is a `'static` function with the hook procedure's signature.
            *hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0) }.ok();
        }
        (true, Some(installed)) => *hook = Some(installed),
        (false, Some(installed)) => {
            // SAFETY: a hook this thread installed.
            let _ = unsafe { UnhookWindowsHookEx(installed) };
        }
        (false, None) => {}
    });
}

/// The real system: the hook on this thread.
struct LiveHook {
    hook: Option<HHOOK>,
    /// The next install follows a hook Windows removed.
    again: bool,
    /// When the last probe was sent (`GetTickCount`).
    last_probed: u32,
    /// The thread was asked to end while a probe ran.
    quit: bool,
    drop_on_f24: bool,
}

impl LiveHook {
    /// Runs the message loop until `until`, or until `done` says so. Returns false when asked to
    /// end.
    fn pump(&mut self, until: Instant, done: impl Fn() -> bool) -> bool {
        let mut message = MSG::default();
        loop {
            // SAFETY: `message` is a live local the loop fills and reads.
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                match message.message {
                    WM_QUIT => {
                        self.quit = true;
                        return false;
                    }
                    // The latest word, whichever message it came with.
                    MOUSE if message.hwnd.is_invalid() => set_mouse_hook(clicks_wanted()),
                    _ => unsafe {
                        // SAFETY: a message this thread's queue gave it.
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    },
                }
            }
            if done() {
                return true;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            // SAFETY: waits on no handles. The hook's calls arrive as sent messages, which wake it.
            unsafe { MsgWaitForMultipleObjectsEx(None, left.as_millis() as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        }
    }
}

impl HookOwner for LiveHook {
    fn install(&mut self) -> bool {
        // SAFETY: `keyboard_hook` is a `'static` function with the hook procedure's signature, in
        // this program's own module.
        let hook = unsafe {
            let module = GetModuleHandleW(None).ok();
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module.map(Into::into), 0)
        };
        let Ok(hook) = hook else { return false };
        HOOKED.set(Some(Hooked {
            keyboard: Keyboard::default(),
            detector: Arc::new(double_press::Shared::default()),
            drop_on_f24: self.drop_on_f24.then_some(hook),
        }));
        self.hook = Some(hook);
        // SAFETY: takes no arguments.
        let (seen, probed) = key_hook::probe_clock_at_install(unsafe { GetTickCount() });
        LAST_SEEN.store(seen, Ordering::Relaxed);
        self.last_probed = probed;
        ONLINE.store(true, Ordering::Relaxed);
        set_mouse_hook(clicks_wanted());
        trace(format_args!("{}", KeyboardHookInstalled { again: std::mem::take(&mut self.again) }));
        true
    }

    fn wait(&mut self) {
        std::thread::sleep(Duration::from_secs(2));
    }

    fn run(&mut self) -> Wake {
        if self.quit || !self.pump(Instant::now() + Duration::from_secs(1), || false) {
            Wake::Quit
        } else {
            Wake::TimedOut
        }
    }

    fn probe_due(&mut self) -> bool {
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: `info` is a live local with its size set.
        if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
            return false;
        }
        // SAFETY: takes no arguments.
        let now = unsafe { GetTickCount() };
        key_hook::should_probe(now, info.dwTime, LAST_SEEN.load(Ordering::Relaxed), self.last_probed)
    }

    fn probe(&mut self) -> Probe {
        // SAFETY: takes no arguments.
        self.last_probed = unsafe { GetTickCount() };
        // A window run as administrator, or none (the sign-in screen), gets no key from a hook of a
        // program that isn't: the probe would look missed. So would one of SuperEditr's own windows:
        // on a Windows test machine, the hook never saw a probe sent while one was in front, even
        // seconds later, and saw them while another app was. Such a window has the keyboard itself,
        // so the check can wait for another app to come to the front.
        let front = window::foreground();
        if front.is_none_or(|front| window::elevated(front.pid) || front.pid as i32 == own_pid()) {
            return Probe::Unsure;
        }
        PROBE_SEEN.store(false, Ordering::Relaxed);
        if !input::probe() {
            return Probe::Unsure;
        }
        let seen = || PROBE_SEEN.load(Ordering::Relaxed);
        if !self.pump(Instant::now() + Duration::from_millis(500), seen) {
            return Probe::Unsure;
        }
        if seen() { Probe::Seen } else { Probe::Missed }
    }

    fn missed(&mut self) {
        // Logged once it's back, so the line says it worked.
        self.again = true;
    }

    fn remove(&mut self) {
        ONLINE.store(false, Ordering::Relaxed);
        set_mouse_hook(false);
        if let Some(hook) = self.hook.take() {
            // SAFETY: the hook this thread installed; one Windows removed already fails harmlessly.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
        if let Some(hooked) = HOOKED.take() {
            // A press still held belongs to the app: pass it on now.
            if let Some(index) = hooked.detector.retire() {
                replay(index);
            }
        }
    }
}

// --- The guard: excluded apps and password fields -------------------------------------------

/// Follows the window in front and the focused control, on a thread of its own.
fn guard() {
    // SAFETY: MSAA needs COM on this thread; the callbacks are `'static` functions with the
    // callback's signature, and `message` is a live local the loop fills and reads.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // SuperEditr's own windows coming to the front count too: Settings in front of an excluded
        // app or a password field is neither, and its Playground's review takes the panel's keys.
        let _foreground = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let _focus = SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, None, Some(focus_changed), 0, 0, flags);
        check_foreground(foreground_pid());
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn check_foreground(pid: i32) {
    let never_read =
        || window::image_name(pid as u32).is_some_and(|image| NEVER_READ.get().is_some_and(|never| never(&image)));
    EXCLUDED.store(key_hook::excluded_in_front(pid, own_pid(), never_read), Ordering::Relaxed);
}

unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let mut pid = 0;
    // SAFETY: `pid` is a live local; a window destroyed meanwhile leaves it 0.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    // The new window's focus event says whether a password field has the keyboard.
    PASSWORD.store(false, Ordering::Relaxed);
    check_foreground(pid as i32);
}

unsafe extern "system" fn focus_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    // SAFETY: takes and returns plain values.
    let in_front = !window.is_invalid() && unsafe { GetAncestor(window, GA_ROOT) == GetForegroundWindow() };
    // SAFETY: the event's own window, object and child, and live locals for what comes back.
    let protected = in_front
        && unsafe {
            let mut accessible: Option<IAccessible> = None;
            let mut which = VARIANT::default();
            AccessibleObjectFromEvent(window, object as u32, child as u32, &mut accessible, &mut which).is_ok()
                && accessible.is_some_and(|accessible| {
                    accessible
                        .get_accState(&which)
                        .ok()
                        .and_then(|state| VariantToInt32(&state).ok())
                        .is_some_and(|state| state as u32 & STATE_SYSTEM_PROTECTED != 0)
                })
        };
    let was = PASSWORD.load(Ordering::Relaxed);
    PASSWORD.store(key_hook::password_after_focus(was, protected, in_front), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_key_the_hook_counted_counts_though_the_hook_came_or_went_meanwhile() {
        for installed_after in [false, true] {
            ONLINE.store(!installed_after, Ordering::Relaxed);
            let user_copied = input::watch_copy_keys();
            USER_COPIES.fetch_add(1, Ordering::Relaxed);
            ONLINE.store(installed_after, Ordering::Relaxed);
            assert!(user_copied(), "hook installed by the end: {installed_after}");
        }
        ONLINE.store(false, Ordering::Relaxed);
        let user_copied = input::watch_copy_keys();
        assert!(!user_copied(), "no copy key");
    }
}
