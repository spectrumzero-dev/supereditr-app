//! Windows: the platform interface.
//!
//! A review reads the selection through UI Automation, or with a guarded copy on a shortcut press
//! (`capture`), and writes a fix back only by a checked paste into a field UI Automation confirmed
//! (`replace`). Shortcuts are `RegisterHotKey` chords (`hotkey`), and double presses are watched by a
//! low-level keyboard hook (`keyboard`). The same hook passes the panel its keys during a review
//! started with the shortcut, so the reviewed window keeps the keyboard; until the hook is installed,
//! the panel takes keyboard focus instead and gives it back when it closes (`overlay`). While
//! automatic suggestions are on, UI Automation's selection reports start a review too
//! (`selections`). Windows needs
//! no permission to read other apps, so Accessibility always counts as granted.
//!
//! Positions are physical pixels on the virtual desktop, as UI Automation reports them.

mod apps;
mod capture;
mod clipboard;
mod formatting;
pub mod hotkey;
mod input;
pub mod keyboard;
mod log;
pub mod login;
pub mod overlay;
mod replace;
mod selections;
#[cfg(test)]
mod testing;
mod uia;
mod watch;
pub mod webview;
mod window;

pub use super::diagnostic_log::{log_path, set_trace, trace};
pub(in crate::platform) use log::log_dir;
pub use selections::{start_selection_watcher, watch_selections};
pub use watch::{WindowWatch, mouse_button_down, pressed_on_window, watch_window};

use super::{PlatformError, Rect, ReplaceOutcome};
use capture::{Class, Desktop, Key, Services};
use clipboard::Clipboard;
use std::sync::{LazyLock, Mutex};
use uia::{Field, PxRect};
use window::WindowRef;

/// Where a capture's text came from. Only a UI Automation capture can be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Uia,
    Copy,
    /// Settings' "Try it now" box.
    Playground,
}

#[derive(Debug, Clone)]
pub struct Capture {
    pub pid: i32,
    /// The program's file name, such as `notepad.exe`: how settings name apps on Windows.
    pub bundle_id: String,
    pub app_name: String,
    pub text: String,
    /// The selection in physical pixels.
    pub bounds: Option<Rect>,
    pub editable: bool,
    pub playground: bool,
    pub code: Vec<(usize, usize)>,
    pub source: Source,
    /// The window the text came from.
    pub window: Option<WindowRef>,
    /// The field as read, which a replacement checks hasn't changed.
    pub field: Option<Field>,
    pub class: Option<Class>,
}

impl Capture {
    /// Ranges of `text` a review leaves as written: code, as a web field's formatting shows it.
    /// No Windows read finds code in other fields.
    pub fn protected(&self) -> Vec<(usize, usize)> {
        supereditr_core::policy::protected_ranges(&self.code, &[])
    }

    /// Whether `other` was read from the same place as this capture, as far as UI Automation can
    /// tell: the same window of the same process, the same field (its runtime ID, which Windows can
    /// reuse only after the field is destroyed), and the same selection in it with the same text on
    /// either side, read the same way and classed the same. A copied selection has no field to
    /// compare, and a field whose runtime ID couldn't be read never counts as the same.
    pub fn same_field(&self, other: &Capture) -> bool {
        let same_field = match (&self.field, &other.field) {
            (Some(a), Some(b)) => {
                a.pid == b.pid
                    && !a.runtime_id.is_empty()
                    && a.runtime_id == b.runtime_id
                    && (a.start, a.end) == (b.start, b.end)
                    && a.before == b.before
                    && a.after == b.after
            }
            (None, None) => true,
            _ => false,
        };
        self.source == other.source && self.window == other.window && self.class == other.class && same_field
    }

    /// How to make a copy-only app replaceable. Linux's hint; Windows has none to give.
    pub fn copy_only_hint(&self) -> Option<String> {
        None
    }

    fn read(window: WindowRef, image: &str, field: Field, class: Class, bounds: Option<Rect>) -> Self {
        Capture {
            pid: window.pid as i32,
            bundle_id: image.to_string(),
            app_name: apps::display_name(image),
            text: String::from_utf16_lossy(&field.text),
            bounds,
            editable: class == Class::KnownSafe,
            playground: false,
            code: field.rich.as_ref().map(|rich| rich.code()).unwrap_or_default(),
            source: Source::Uia,
            window: Some(window),
            field: Some(field),
            class: Some(class),
        }
    }

    fn copied(window: WindowRef, image: &str, text: String, bounds: Option<Rect>) -> Self {
        Capture {
            pid: window.pid as i32,
            bundle_id: image.to_string(),
            app_name: apps::display_name(image),
            text,
            bounds,
            editable: false,
            playground: false,
            code: Vec::new(),
            source: Source::Copy,
            window: Some(window),
            field: None,
            class: None,
        }
    }
}

/// `bounds` is the "Try it now" box on screen, in physical pixels.
pub fn playground_capture(text: String, bounds: Rect) -> Capture {
    Capture {
        pid: own_pid(),
        bundle_id: String::new(),
        app_name: "SuperEditr".into(),
        text,
        bounds: Some(bounds),
        editable: true,
        playground: true,
        code: Vec::new(),
        source: Source::Playground,
        window: None,
        field: None,
        class: None,
    }
}

/// The desktop through Win32.
struct System;

impl Desktop for System {
    fn foreground(&self) -> Option<WindowRef> {
        window::foreground()
    }
    fn image_name(&self, pid: u32) -> Option<String> {
        window::image_name(pid)
    }
    fn window_class(&self, window: WindowRef) -> String {
        window::class_name(window.hwnd)
    }
    fn elevated(&self, pid: u32) -> bool {
        window::elevated(pid)
    }
    fn alive(&self, window: WindowRef) -> bool {
        window::alive(window)
    }
    fn window_state(&self, window: WindowRef) -> &'static str {
        window::state(window)
    }
    fn bring_to_front(&self, window: WindowRef) -> Vec<(bool, std::time::Duration)> {
        overlay::request_front(window::hwnd(window.hwnd))
    }
    fn release_modifiers(&self) {
        input::wait_for_modifiers(std::time::Duration::from_millis(500));
    }
    fn send_ctrl(&self, key: Key) -> bool {
        match key {
            Key::C => input::ctrl(b'C'),
            Key::V => input::ctrl(b'V'),
            Key::Insert => input::ctrl(0x2D),
        }
    }
    fn caret(&self, window: WindowRef) -> Option<PxRect> {
        window::caret_rect(window).map(|r| PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
    }
    fn cursor(&self) -> Option<(i32, i32)> {
        window::cursor().map(|p| (p.x, p.y))
    }
    fn watch_copy_keys(&self) -> capture::InputWatch {
        input::watch_copy_keys()
    }
    fn acting(&self) -> capture::Acting {
        Box::new(selections::Acting::begin())
    }
}

static UIA: LazyLock<uia::system::System> = LazyLock::new(uia::system::System::new);
static CLIPBOARD: LazyLock<Clipboard<clipboard::system::System>> =
    LazyLock::new(|| Clipboard::new(clipboard::system::System));
/// The window in front when the latest review began, which the panel gives focus back to.
static TARGET: Mutex<Option<WindowRef>> = Mutex::new(None);
/// Held while a capture or replacement runs: each is a clipboard transaction.
static CHAIN: Mutex<()> = Mutex::new(());

fn services() -> Services<'static, clipboard::system::System> {
    Services { desktop: &System, fields: &*UIA, clipboard: &CLIPBOARD }
}

/// At launch: the shortcut thread (which also follows the window in front), and a first contact
/// with UI Automation, so the first review doesn't pay for it.
pub fn start(on_event: impl Fn(hotkey::Event) + Send + 'static) {
    hotkey::start(move |event| {
        if let hotkey::Event::Foreground(_) = event {
            std::thread::spawn(|| UIA.touch());
        }
        on_event(event)
    });
    std::thread::spawn(|| UIA.warm());
}

/// Windows lets any app at the same integrity level read other apps through UI Automation, with no
/// permission to grant.
pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}

pub fn open_accessibility_settings() {}

/// System Settings is macOS's; this platform only ever reports it closed.
pub enum SettingsWindow {
    #[allow(dead_code)]
    Front(Rect, i64),
    #[allow(dead_code)]
    Prompt,
    #[allow(dead_code)]
    Behind,
    Closed,
}

pub fn system_settings_window() -> SettingsWindow {
    SettingsWindow::Closed
}

pub fn own_bundle() -> Option<std::path::PathBuf> {
    None
}

pub use keyboard::{pause_double_presses, set_double_presses, set_review_app, take_review_keys};

/// Starts the keyboard hook (`keyboard`), which watches for double presses and passes the panel its
/// keys. Call `keyboard::set_never_read` and `keyboard::set_on_click` first.
pub fn start_double_press_tap(
    on_fire: impl Fn(usize) + Send + Sync + 'static,
    on_review_key: impl Fn(crate::review_keys::Key) + Send + Sync + 'static,
) {
    keyboard::start(on_fire, on_review_key);
}

/// Gives the keyboard back to the window the review started in.
pub fn focus_target() {
    let target = *super::lock(&TARGET);
    if let Some(target) = target.filter(|&t| window::alive(t)) {
        overlay::bring_to_front(window::hwnd(target.hwnd));
    }
}

/// Gives the keyboard back to the window the review started in, if it's still `pid`'s. Not while the
/// panel shows, as after an instruction typed into it: the panel takes its keys only with the
/// keyboard, and that window coming to the front would close the panel. Closing it gives the
/// keyboard back (`overlay::hide`).
pub fn return_focus(pid: i32) {
    if overlay::showing() {
        return;
    }
    let target = *super::lock(&TARGET);
    if target.is_some_and(|t| t.pid as i32 == pid) {
        focus_target();
    }
}

/// After the panel closes and before `replace`: the window comes back to the front and its field has
/// focus again, or nothing is written.
pub fn return_to_field(capture: &Capture) -> bool {
    match (capture.window, &capture.field) {
        (Some(window), Some(field)) if capture.editable => {
            let _acting = selections::Acting::begin();
            let started = std::time::Instant::now();
            let returned = replace::hand_back(&services(), &capture.bundle_id, window, field);
            let why = returned.err();
            trace(format_args!(
                "{}",
                super::log_lines::FocusReturned { why_not: why.as_deref(), took: started.elapsed() }
            ));
            why.is_none()
        }
        _ => {
            focus_target();
            true
        }
    }
}

pub fn own_pid() -> i32 {
    std::process::id() as i32
}

/// How long since the user last typed or moved the mouse in this session.
pub fn input_idle() -> std::time::Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return std::time::Duration::ZERO;
    }
    // Both are milliseconds since startup, wrapping every 49.7 days.
    std::time::Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(info.dwTime)))
}

/// Reads the selection in the window in front: through UI Automation, or, with `allow_clipboard` (a
/// shortcut press), a guarded copy. Selecting the sentence before the caret isn't done on Windows
/// yet. Runs on a worker thread.
pub fn capture(
    _target: Option<super::CaptureTarget>,
    allow_clipboard: bool,
    _select_sentence: bool,
) -> Result<Capture, PlatformError> {
    let _one_at_a_time = CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *super::lock(&TARGET) = window::foreground().filter(|w| w.pid as i32 != own_pid());
    capture::capture(&services(), allow_clipboard)
}

pub fn focused_app_identity() -> Option<(i32, String, String)> {
    let front = window::foreground()?;
    let image = window::image_name(front.pid)?;
    let name = apps::display_name(&image);
    Some((front.pid as i32, image, name))
}

/// Pastes `text` over the captured selection. `proofread` says it is a proofread of the selection:
/// in a web field with formatting, a few changes are pasted one by one over only the words they
/// fix. Runs on a worker thread.
pub fn replace(capture: &Capture, text: &str, proofread: bool, mode: super::ReplaceMode<'_>) -> ReplaceOutcome {
    replace_with(capture, text, proofread, replace::Clip::Restore, mode)
}

/// Pastes `text` over the captured selection without putting the clipboard aside, after a
/// replacement that couldn't (`PlatformError::ClipboardUnrestorable`): the fix stays on the
/// clipboard. Every other check runs as for [`replace`]. Runs on a worker thread.
pub fn replace_anyway(capture: &Capture, text: &str) -> ReplaceOutcome {
    replace_with(capture, text, false, replace::Clip::Leave, super::ReplaceMode::Apply)
}

fn replace_with(
    capture: &Capture,
    text: &str,
    proofread: bool,
    clip: replace::Clip,
    mode: super::ReplaceMode<'_>,
) -> ReplaceOutcome {
    let _one_at_a_time = CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let _acting = selections::Acting::begin();
    replace::replace(&services(), capture, text, proofread, clip, mode)
}

/// Puts `text` on the clipboard for the user to paste. The copy is made on a thread of its own, one
/// at a time and between clipboard transactions: emptying the clipboard waits up to 5 s for an owner
/// that isn't answering, and the panel's Ctrl+C would otherwise wait on the main thread.
pub fn copy_to_clipboard(text: &str) {
    static COPIES: LazyLock<Option<std::sync::mpsc::Sender<String>>> = LazyLock::new(|| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let copier = std::thread::Builder::new().name("clipboard copy".into()).spawn(move || {
            for text in rx {
                let _one_at_a_time = CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if !CLIPBOARD.copy(&text) {
                    trace(format_args!("copy: the clipboard stayed open in another app"));
                }
            }
        });
        copier.is_ok().then_some(tx)
    });
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let text = match COPIES.as_ref() {
        Some(copies) => match copies.send(text) {
            Ok(()) => return,
            Err(unsent) => unsent.0,
        },
        None => text,
    };
    if !CLIPBOARD.copy(&text) {
        trace(format_args!("copy: the clipboard stayed open in another app"));
    }
}

/// The program's clipboard-snapshot mode ([`CLIPBOARD_SNAPSHOT_COMMAND`]): reads the clipboard
/// with the limits in `args` and writes it to standard output for SuperEditr, which started it and
/// kills it at its deadline. Returns the exit code.
pub fn serve_clipboard_snapshot(args: &[String]) -> i32 {
    let mut out = std::io::stdout().lock();
    clipboard::serve_snapshot(&clipboard::system::System, args, &mut out)
}

pub use clipboard::SNAPSHOT_COMMAND as CLIPBOARD_SNAPSHOT_COMMAND;

/// A mode of the program that runs instead of the app, named by its first argument: the clipboard
/// snapshot a replacement reads the clipboard through ([`serve_clipboard_snapshot`]), a short-lived
/// copy of the program that can be stopped if the app that owns the clipboard stalls. Returns its
/// exit code.
pub fn run_helper_command() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    (args.get(1).map(String::as_str) == Some(CLIPBOARD_SNAPSHOT_COMMAND)).then(|| serve_clipboard_snapshot(&args[2..]))
}

/// SuperEditr's place in a Dock is macOS's; Windows has nothing to change.
pub fn set_in_dock(_app: &tauri::AppHandle, _in_dock: bool) {}

/// Whether a Run key entry pointing at this executable keeps working after a restart: an installed
/// copy on a local drive, such as the installer's `%LOCALAPPDATA%\SuperEditr`, not a build folder or
/// a temporary folder (a downloaded copy run from an archive). A copy in `WindowsApps`, where
/// Windows installs packaged apps, doesn't count either: a packaged app's Run key entries stay in its
/// package's own registry, which Windows doesn't read at sign-in.
pub fn lasting_app_path(exe: &str) -> bool {
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(exe).to_lowercase();
    let on_drive = exe.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && exe.get(1..3) == Some(r":\");
    let temp = std::env::temp_dir().display().to_string().to_lowercase();
    let temporary = [r"\appdata\local\temp\", r":\windows\temp\"].iter().any(|dir| exe.contains(dir))
        || (temp.len() > 3 && exe.starts_with(temp.trim_end_matches('\\')));
    let build = exe.contains(r"\target\debug\") || exe.contains(r"\target\release\");
    on_drive && !temporary && !build && !exe.contains(r"\windowsapps\")
}

/// After the login item is turned on. The Run key value needs nothing more.
pub fn reload_autostart() {}

/// Whether the desktop setup is done, so Settings needn't open at launch. Windows has no setup page.
pub fn desktop_set_up() -> bool {
    false
}

/// Once at start-up: the panel never activates on a click (`overlay::init`).
pub fn init_overlay(window: &tauri::WebviewWindow) {
    overlay::init(window);
}

/// The pointer, in physical pixels.
pub fn mouse_location() -> (f64, f64) {
    window::cursor().map_or((0.0, 0.0), |p| (f64::from(p.x), f64::from(p.y)))
}

pub fn frontmost_pid() -> Option<i32> {
    window::foreground().map(|w| w.pid as i32)
}

pub fn app_identity(pid: i32) -> (String, String) {
    match window::image_name(pid as u32) {
        Some(image) => {
            let name = apps::display_name(&image);
            (image, name)
        }
        None => (String::new(), "this app".into()),
    }
}

/// Another app came to the front: the selection watcher forgets a selection under way.
pub fn selection_app_switched() {
    selections::switched();
}

/// What each key saved by virtual key types on the keyboard layout of the window in front (Settings,
/// when it asks), upper-cased: "VkBA" is "Ü" on a German layout and ";" on a US one. Named keys
/// keep SuperEditr's own names.
pub fn key_labels() -> std::collections::HashMap<String, String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_VSC_EX, MapVirtualKeyExW, ToUnicodeEx,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), None) };
    let layout = unsafe { GetKeyboardLayout(thread) };
    let mut labels = std::collections::HashMap::new();
    let state = [0u8; 256];
    for vk in (0xBAu16..=0xC0).chain(0xDB..=0xDF).chain(0xE1..=0xE2) {
        let scan = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, Some(layout)) };
        if scan == 0 {
            continue;
        }
        let mut buffer = [0u16; 8];
        // Flag 4 leaves the keyboard state alone, so a dead key isn't left pending.
        let n = unsafe { ToUnicodeEx(u32::from(vk), scan & 0xFF, &state, &mut buffer, 4, Some(layout)) };
        let typed = String::from_utf16_lossy(&buffer[..(n.unsigned_abs() as usize).min(buffer.len())]);
        let label = typed.trim().to_uppercase();
        if label.is_empty() {
            continue;
        }
        let name = crate::keys::name(vk);
        for (named, code) in [
            ("Semicolon", 0xBA),
            ("Equal", 0xBB),
            ("Comma", 0xBC),
            ("Minus", 0xBD),
            ("Period", 0xBE),
            ("Slash", 0xBF),
            ("Backquote", 0xC0),
            ("BracketLeft", 0xDB),
            ("Backslash", 0xDC),
            ("BracketRight", 0xDD),
            ("Quote", 0xDE),
        ] {
            if code == vk {
                labels.insert(named.to_string(), label.clone());
            }
        }
        labels.insert(name, label);
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_field_is_the_same_window_element_and_selection() {
        let window = WindowRef { hwnd: 0x5A0B12, pid: 4242 };
        let read = || {
            Capture::read(window, "notepad.exe", testing::field("Rhyan sent the KPI report."), Class::KnownSafe, None)
        };
        assert!(read().same_field(&read()));
        let mut other_window = read();
        other_window.window = Some(WindowRef { hwnd: 0x5A0C40, pid: 4242 });
        assert!(!read().same_field(&other_window), "another window");
        let mut other_element = read();
        other_element.field.as_mut().unwrap().runtime_id = vec![42, 0x1_0000, 8];
        assert!(!read().same_field(&other_element), "another field in the window");
        let mut moved = read();
        let field = moved.field.as_mut().unwrap();
        (field.start, field.end) = (4, 30);
        assert!(!read().same_field(&moved), "the same text elsewhere in the field");
        let mut duplicate = read();
        duplicate.field.as_mut().unwrap().before = "Brynlee wrote: ".encode_utf16().collect();
        assert!(!read().same_field(&duplicate), "an identical sentence with other text around it");
        let mut unknown = read();
        unknown.field.as_mut().unwrap().runtime_id.clear();
        assert!(!unknown.same_field(&unknown.clone()), "a field with no runtime ID is never known to be the same");
        let copied = || Capture::copied(window, "notepad.exe", "Rhyan sent the KPI report.".into(), None);
        assert!(copied().same_field(&copied()), "two copies from the same window");
        assert!(!read().same_field(&copied()), "read by copying");
        let mut classed = read();
        classed.class = Some(Class::CopyOnly(capture::Why::ReadOnly));
        assert!(!read().same_field(&classed), "classed differently");
    }
}
