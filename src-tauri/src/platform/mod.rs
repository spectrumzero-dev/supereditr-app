//! Operating-system integration: reading the user's selection, replacing it, and noticing new
//! selections. Everything above this module is platform-independent.
//!
//! macOS is implemented with the Accessibility API, Core Graphics events and NSPasteboard, Linux
//! with AT-SPI in `linux/`, and Windows with UI Automation in `windows/`. Other systems get
//! `unsupported.rs`, which reads and writes nothing.
//!
//! # What every platform module provides
//!
//! The module for the system being built is chosen below by `cfg` and re-exported whole, so the
//! rest of the app calls `platform::name` without a `cfg` of its own. Each module (`macos`, `linux`,
//! `windows` and `unsupported`) provides these, with the same names and signatures:
//!
//! - **Capture**: [`Capture`] (with `protected`, `same_field` and `copy_only_hint`), `capture`,
//!   `playground_capture`, `focused_app_identity`, and `selection_app_switched`.
//! - **Replace**: `replace`, which returns a [`ReplaceOutcome`]; `return_to_field` and
//!   `return_focus`, which give focus back to the app the text came from; and `copy_to_clipboard`.
//!   Windows also has `replace_anyway`, which the panel offers after a `ClipboardUnrestorable`, and
//!   its own `clipboard_version` and `copy_unless_newer`, which this file provides elsewhere.
//! - **Panel**: `init_overlay`, once at start-up; `take_review_keys`; `mouse_location`; and
//!   `watch_window` with [`WindowWatch`], `pressed_on_window` and `mouse_button_down`, which this
//!   file provides for a platform that can't watch another app's window.
//! - **Hotkeys**: `pause_double_presses` and `start_double_press_tap`, which also passes the panel
//!   its keys; and, on every system but Linux, `set_double_presses`.
//! - **App info and start-up**: `frontmost_pid`, `app_identity`, `accessibility_trusted`,
//!   `set_in_dock`, `lasting_app_path`, `reload_autostart`, `desktop_set_up`,
//!   `run_helper_command`, and the log: `log_path`, `set_trace` and `trace`. `own_pid` is the same
//!   everywhere, so this file provides it; `own_bundle`, `open_accessibility_settings` and
//!   `SettingsWindow` with `system_settings_window` come from `macos`, and from this file on every
//!   other system.
//!
//! A module also has functions of its own that the app calls only inside a `cfg` for that system:
//! the selection watcher on macOS, Linux and Windows (`start_selection_watcher`, and on Linux and
//! Windows `watch_selections`), macOS's window glide, Linux's desktop setup and panel placement
//! (`place_overlay`, `focus_overlay`), Windows's `hotkey`, `keyboard`, `overlay`, `webview` and
//! `login`, and `set_review_app`, which macOS and Windows provide for their keyboard hooks.
//! The `const` items after the module selection check the signatures of some of the shared
//! functions at compile time.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Locks `mutex` even if a thread panicked while holding it. The platform's statics hold plain
/// values that stay usable after a panic, so one panic mustn't make every later use panic too.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Waits for the actual clipboard write off the panel and async runtime threads.
pub async fn copy_suggestion(text: String) -> bool {
    let copied = tauri::async_runtime::spawn_blocking(move || copy_to_clipboard(&text)).await.unwrap_or(false);
    if !copied {
        trace(format_args!("copy: couldn’t write the suggestion to the clipboard"));
    }
    copied
}

/// Which copy is on the clipboard: any copy changes it.
pub type ClipboardVersion = u32;

/// What became of a refused replacement's suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copied {
    /// It's on the clipboard.
    Yes,
    /// Something was copied since the refusal, and stays on the clipboard.
    #[cfg_attr(not(windows), allow(dead_code))]
    Newer,
    Failed,
}

/// Puts a refused replacement's suggestion on the clipboard, off the calling thread, unless
/// something was copied since `seen`, the clipboard's version at the refusal. With None it goes there
/// whatever the clipboard holds.
pub async fn copy_refused(text: String, seen: Option<ClipboardVersion>) -> Copied {
    let copied = tauri::async_runtime::spawn_blocking(move || copy_unless_newer(&text, seen)).await;
    let copied = copied.unwrap_or(Copied::Failed);
    match copied {
        Copied::Yes => {}
        Copied::Newer => trace(format_args!("copy: something newer was copied, so the suggestion wasn’t")),
        Copied::Failed => trace(format_args!("copy: couldn’t write the suggestion to the clipboard")),
    }
    copied
}

/// The clipboard's version now. Only Windows says.
#[cfg(not(windows))]
pub fn clipboard_version() -> Option<ClipboardVersion> {
    None
}

/// `copy_to_clipboard`, on a system that doesn't say whether anything was copied since `_seen`.
#[cfg(not(windows))]
pub fn copy_unless_newer(text: &str, _seen: Option<ClipboardVersion>) -> Copied {
    if copy_to_clipboard(text) { Copied::Yes } else { Copied::Failed }
}

pub mod gesture;
pub mod log_lines;
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
mod own_changes;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod selection_reports;

// The UI Automation tree is plain data. Exercise its conversion even without Windows.
#[cfg(all(test, not(windows)))]
#[path = "windows/formatting.rs"]
#[allow(dead_code)]
mod formatting;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod diagnostic_log;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub use unsupported::*;

// The contract's signatures, checked against whichever module was chosen above.
const _: fn(Option<CaptureTarget>, bool, bool) -> Result<Capture, PlatformError> = capture;
const _: fn(&Capture, &str, bool, ReplaceMode<'_>) -> ReplaceOutcome = replace;
#[cfg(windows)]
const _: fn(&Capture, &str) -> ReplaceOutcome = replace_anyway;
const _: fn(&tauri::WebviewWindow) = init_overlay;
const _: fn(&tauri::AppHandle, bool) = set_in_dock;
const _: fn(&str) -> bool = lasting_app_path;
const _: fn() = reload_autostart;
const _: fn() -> bool = desktop_set_up;
const _: fn() -> Option<i32> = run_helper_command;

/// SuperEditr's own process ID.
pub fn own_pid() -> i32 {
    std::process::id() as i32
}

/// Opens the system's Accessibility permission settings. Only macOS has them, so elsewhere this
/// does nothing.
#[cfg(not(target_os = "macos"))]
pub fn open_accessibility_settings() {}

/// System Settings is macOS's; every other system only ever reports it closed.
#[cfg(not(target_os = "macos"))]
pub enum SettingsWindow {
    #[allow(dead_code)]
    Front(Rect, i64),
    #[allow(dead_code)]
    Prompt,
    #[allow(dead_code)]
    Behind,
    Closed,
}

#[cfg(not(target_os = "macos"))]
pub fn system_settings_window() -> SettingsWindow {
    SettingsWindow::Closed
}

/// The app bundle SuperEditr runs from. Only macOS has bundles.
#[cfg(not(target_os = "macos"))]
pub fn own_bundle() -> Option<std::path::PathBuf> {
    None
}

/// The app approved for capture before the capture worker starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTarget {
    pub pid: i32,
    pub bundle_id: String,
}

/// Screen rectangle, origin at the top-left of the primary display: in points on macOS, in
/// physical pixels on Windows.
#[derive(Debug, Clone, Copy, Serialize, serde::Deserialize, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[error("SuperEditr needs Accessibility permission to read and replace text.")]
    NotTrusted,
    #[error("Select some text first.")]
    NoSelection,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
    #[error("SuperEditr doesn’t read password fields.")]
    SecureField,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
    #[error("The text changed since it was checked. Select it again.")]
    Stale,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    #[error("Couldn’t replace the text in this app. The suggestion is on your clipboard.")]
    ReplaceFailed,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
    #[cfg_attr(
        target_os = "macos",
        error(
            "SuperEditr can’t confirm where text goes in this app, so the suggestion is on your clipboard. Paste it with ⌘V."
        )
    )]
    #[cfg_attr(
        not(target_os = "macos"),
        error(
            "SuperEditr can’t confirm where text goes in this app, so the suggestion is on your clipboard. Paste it with Ctrl+V."
        )
    )]
    CopyOnly,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
    #[error("SuperEditr couldn’t confirm the change. Check the text before copying the suggestion.")]
    Unverified,
    /// A web field's text is formatted, but its formatting couldn't be read as the selected text, so
    /// a paste would turn it into plain paragraphs. The suggestion is copied instead.
    #[cfg_attr(not(windows), allow(dead_code))]
    #[error(
        "SuperEditr couldn’t read how this text is formatted, so it didn’t replace it and lose the formatting. The suggestion is on your clipboard."
    )]
    FormattingUnread,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
    #[error(
        "SuperEditr applied {applied} of {total} fixes, then stopped because the text no longer matched. Check the text before copying the full suggestion."
    )]
    Partial { applied: usize, total: usize },
    /// Keyboard focus didn't go back to the field the text came from after the panel had it, so
    /// nothing was written: a paste could have landed somewhere else.
    #[error("SuperEditr couldn’t get back to the text you selected, so the suggestion is on your clipboard.")]
    FocusNotReturned,
    /// The Quick Fix expired or a newer request cancelled it before the write.
    #[error("Quick Fix ended before the write.")]
    Cancelled,
    /// An input method is still composing text in the field. Taking focus from it would commit the
    /// composition, so the panel doesn't.
    #[cfg_attr(not(windows), allow(dead_code))]
    #[error("Finish what you’re typing first: your input method is still composing it.")]
    Composing,
    /// The clipboard couldn't be put aside to paste through, so nothing was written.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    #[error("{0}")]
    ClipboardNotKept(String),
    /// Like `ClipboardNotKept`, from a platform whose panel then offers to replace anyway, leaving
    /// the fix on the clipboard (Windows). The message is for where no panel can offer that.
    #[cfg_attr(not(windows), allow(dead_code))]
    #[error("{0}")]
    ClipboardUnrestorable(String),
    #[error("{0}")]
    Other(String),
}

/// What happened to the window a review belongs to (see `crate::follow`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowChange {
    /// It started moving or being resized. The panel stays where it is meanwhile.
    Moving,
    /// It moved or was resized and has settled; its frame is now this. The panel glides after it.
    Moved(Rect),
    /// It was minimised, hidden or closed.
    Gone,
}

/// Watches the window a capture's text is in, until dropped. A platform without a way to watch
/// another app's window has none, and the panel stays where it opened.
#[cfg(not(any(target_os = "macos", windows)))]
#[allow(dead_code)]
pub struct WindowWatch;

#[cfg(not(any(target_os = "macos", windows)))]
#[allow(dead_code)]
impl WindowWatch {
    /// The window's frame now, when the platform can read it cheaply.
    pub fn frame(&self) -> Option<Rect> {
        None
    }
}

/// Starts watching the window `capture` came from, calling `on_change` when it moves or goes, and
/// returns the watch with the window's frame now.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn watch_window(
    _capture: &Capture,
    _on_change: impl Fn(WindowChange) + Send + 'static,
) -> Option<(WindowWatch, Rect)> {
    None
}

/// Whether the mouse press the selection watcher just reported landed on the window at `frame` of
/// app `pid`. Asked once per press.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn pressed_on_window(_pid: i32, _frame: Rect) -> bool {
    false
}

/// Whether the left mouse button is down.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn mouse_button_down() -> bool {
    false
}

/// Something the selection watcher noticed in another app.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEvent {
    /// A selection may be finished: review it if nothing else happens within `settle`.
    MaybeSelection { settle: Duration, gesture: SelectionGesture },
    /// The user typed or clicked elsewhere; transient UI should get out of the way.
    Interaction,
    /// The user may be about to continue a selection: hold off a review that hasn't started.
    Wait,
}

/// How the user made a selection, for capture.log. After Select All, a capture that finds no
/// selection is tried again briefly.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionGesture {
    // The Mac's watcher sees the gesture itself; Linux's and Windows's only hear that the selection
    // changed.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Drag,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    DoubleClick,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SelectAll,
    /// Shift with the arrow keys, Home/End or Page Up/Down, or a Shift-click.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Shift,
    /// The app reported that its selection changed (AT-SPI on Linux, UI Automation on Windows),
    /// without saying how.
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    Reported,
}

impl std::fmt::Display for SelectionGesture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Drag => "drag",
            Self::DoubleClick => "double-click",
            Self::SelectAll => "⌘A",
            Self::Shift => "Shift selection",
            Self::Reported => "selection change",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplaceMethod {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Accessibility,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Paste,
    /// Typed as key events, for a proofread applied in place in a web field.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Typing,
}

/// Whether the user asked to return focus or to fix the current selection in place.
#[derive(Clone, Copy)]
pub enum ReplaceMode<'a> {
    /// The user accepted the result in the panel. Return focus to the original field if needed.
    Apply,
    /// The shortcut only writes in the originally focused window and field.
    QuickFix(&'a QuickFix),
}

impl ReplaceMode<'_> {
    pub fn is_quick_fix(self) -> bool {
        matches!(self, Self::QuickFix(_))
    }

    /// Check on the worker, where a newer review can have arrived while this write was queued.
    pub fn check(self) -> Result<(), PlatformError> {
        self.check_at(Instant::now())
    }

    fn check_at(self, now: Instant) -> Result<(), PlatformError> {
        if let Self::QuickFix(run) = self
            && (run.is_cancelled() || run.expired_at(now))
        {
            return Err(PlatformError::Cancelled);
        }
        Ok(())
    }

    pub fn refusal(self, error: PlatformError) -> ReplaceOutcome {
        match error {
            PlatformError::Cancelled => ReplaceOutcome::Cancelled,
            PlatformError::Stale | PlatformError::FocusNotReturned if self.is_quick_fix() => ReplaceOutcome::FocusMoved,
            error => ReplaceOutcome::CopyOnly(error),
        }
    }
}

/// The current Quick Fix, shared by the review and its native worker.
pub struct QuickFix {
    pub deadline: Instant,
    cancelled: AtomicBool,
    changed: tokio::sync::Notify,
}

impl QuickFix {
    pub fn new(deadline: Instant) -> Self {
        Self { deadline, cancelled: AtomicBool::new(false), changed: tokio::sync::Notify::new() }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn expired_at(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub async fn cancelled(&self) {
        if !self.is_cancelled() {
            self.changed.notified().await;
        }
    }
}

/// How an attempt to replace the selection ended. Every attempt ends in exactly one of these, and
/// each tells the caller what to do with the suggestion.
#[derive(Debug)]
pub enum ReplaceOutcome {
    /// The field now holds the new text.
    Applied,
    /// Nothing was written. The suggestion goes on the clipboard, and the message says so.
    CopyOnly(PlatformError),
    /// A write may have landed but couldn't be confirmed. The suggestion stays on screen to copy;
    /// the clipboard is left alone and nothing is tried again, so the text is never written twice.
    Uncertain(PlatformError),
    /// Nothing was written, because the user's clipboard couldn't be put aside and restored. The
    /// suggestion stays on screen to copy; the clipboard is left alone.
    ClipboardKept(PlatformError),
    /// The captured window or selection lost focus during Quick Fix. Offer an explicit copy.
    FocusMoved,
    /// A Quick Fix was superseded or ran out of time before it wrote.
    Cancelled,
}

/// How a write that reports only success or an error ends, for a platform whose replacement returns
/// a `Result` (macOS): a write that may have landed is uncertain, a clipboard that couldn't be put
/// aside is kept, and any other error is a refusal before writing.
impl From<Result<ReplaceMethod, PlatformError>> for ReplaceOutcome {
    fn from(result: Result<ReplaceMethod, PlatformError>) -> Self {
        match result {
            Ok(_) => Self::Applied,
            Err(error @ (PlatformError::Unverified | PlatformError::Partial { .. })) => Self::Uncertain(error),
            Err(PlatformError::Cancelled) => Self::Cancelled,
            Err(error @ (PlatformError::ClipboardNotKept(_) | PlatformError::ClipboardUnrestorable(_))) => {
                Self::ClipboardKept(error)
            }
            Err(error) => Self::CopyOnly(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_quick_fixes_expire_at_the_deadline_or_on_cancellation() {
        let deadline = Instant::now();
        let before = deadline - std::time::Duration::from_nanos(1);
        let run = QuickFix::new(deadline);
        let queued = ReplaceMode::QuickFix(&run);
        assert!(queued.check_at(before).is_ok());
        assert!(matches!(queued.check_at(deadline), Err(PlatformError::Cancelled)));
        run.cancel();
        assert!(matches!(queued.check_at(before), Err(PlatformError::Cancelled)));
        assert!(ReplaceMode::Apply.check_at(deadline).is_ok());
    }

    #[test]
    fn a_lock_poisoned_by_a_panic_is_still_usable() {
        let target = std::sync::Arc::new(Mutex::new(Some(7)));
        let held = std::sync::Arc::clone(&target);
        let panicked = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            panic!("a panic while the lock is held");
        })
        .join();
        assert!(panicked.is_err());
        assert!(target.is_poisoned());
        assert_eq!(*lock(&target), Some(7));
        *lock(&target) = None;
        assert_eq!(*lock(&target), None);
    }

    #[test]
    fn a_write_that_may_have_landed_is_uncertain() {
        assert!(matches!(ReplaceOutcome::from(Err(PlatformError::Unverified)), ReplaceOutcome::Uncertain(_)));
        assert!(matches!(
            ReplaceOutcome::from(Err(PlatformError::Partial { applied: 2, total: 3 })),
            ReplaceOutcome::Uncertain(_)
        ));
    }

    #[test]
    fn a_clipboard_that_couldnt_be_put_aside_is_kept() {
        let error = PlatformError::ClipboardNotKept("image/png".into());
        assert!(matches!(ReplaceOutcome::from(Err(error)), ReplaceOutcome::ClipboardKept(_)));
        let error = PlatformError::ClipboardUnrestorable("Notes isn’t answering".into());
        assert!(matches!(
            ReplaceOutcome::from(Err(error)),
            ReplaceOutcome::ClipboardKept(PlatformError::ClipboardUnrestorable(_))
        ));
    }

    #[test]
    fn a_refusal_before_writing_is_copy_only() {
        for error in [
            PlatformError::NotTrusted,
            PlatformError::Stale,
            PlatformError::CopyOnly,
            PlatformError::ReplaceFailed,
            PlatformError::FocusNotReturned,
            PlatformError::Other("Brynlee’s editor closed.".into()),
        ] {
            assert!(matches!(ReplaceOutcome::from(Err(error)), ReplaceOutcome::CopyOnly(_)));
        }
    }

    #[test]
    fn a_verified_write_is_applied() {
        assert!(matches!(ReplaceOutcome::from(Ok(ReplaceMethod::Paste)), ReplaceOutcome::Applied));
    }
}
