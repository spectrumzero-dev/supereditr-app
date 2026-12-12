//! Placeholder for platforms without an integration yet. On Windows, this interface could be
//! implemented with UI Automation (TextPattern2 for selection and bounds, ValuePattern or
//! SendInput Ctrl+V for replacement, and a WinEvent hook for selection changes).

use super::{PlatformError, Rect, ReplaceOutcome};

#[derive(Debug, Clone)]
pub struct Capture {
    pub pid: i32,
    pub bundle_id: String,
    pub app_name: String,
    pub text: String,
    pub bounds: Option<Rect>,
    pub editable: bool,
    pub playground: bool,
    pub code: Vec<(usize, usize)>,
}

impl Capture {
    pub fn protected(&self) -> Vec<(usize, usize)> {
        supereditr_core::policy::protected_ranges(&self.code, &[])
    }

    /// This platform reads no fields, so the app alone says where text came from.
    pub fn same_field(&self, _other: &Capture) -> bool {
        true
    }

    pub fn copy_only_hint(&self) -> Option<String> {
        None
    }
}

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
    }
}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    false
}

pub fn open_accessibility_settings() {}

pub fn run_helper_command() -> Option<i32> {
    None
}

pub fn set_in_dock(_app: &tauri::AppHandle, _in_dock: bool) {}

/// Whether an autostart entry pointing at this executable keeps working after a restart, as on
/// Linux: it's installed, not in a temporary folder or a build folder, and needs no quoting.
pub fn lasting_app_path(exe: &str) -> bool {
    let plain = exe.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c));
    let temporary = ["/tmp/", "/var/tmp/", "/run/", "/dev/shm/"].iter().any(|dir| exe.starts_with(dir));
    let build = exe.contains("/target/debug/") || exe.contains("/target/release/");
    exe.starts_with('/') && plain && !temporary && !build
}

pub fn reload_autostart() {}

pub fn desktop_set_up() -> bool {
    false
}

pub fn init_overlay(_window: &tauri::WebviewWindow) {}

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

pub fn set_double_presses(_chords: Vec<crate::double_press::Chord>) {}

pub fn pause_double_presses(_paused: bool) {}

pub fn start_double_press_tap(
    _on_fire: impl Fn(usize) + Send + Sync + 'static,
    _on_review_key: impl Fn(crate::review_keys::Key) + Send + Sync + 'static,
) {
}

pub fn take_review_keys(_take: bool) -> bool {
    false
}

pub fn return_focus(_pid: i32) {}

pub fn return_to_field(_capture: &Capture) -> bool {
    true
}

pub fn own_pid() -> i32 {
    std::process::id() as i32
}

pub fn capture(
    _target: Option<super::CaptureTarget>,
    _allow_clipboard: bool,
    _select_sentence: bool,
) -> Result<Capture, PlatformError> {
    Err(PlatformError::Other("This platform isn’t supported yet.".into()))
}

pub fn log_path() -> Option<std::path::PathBuf> {
    None
}

pub fn set_trace(_on: bool) {}

pub fn trace(_message: std::fmt::Arguments) {}

pub fn focused_app_identity() -> Option<(i32, String, String)> {
    None
}

pub fn replace(_capture: &Capture, _text: &str, _proofread: bool, _mode: super::ReplaceMode<'_>) -> ReplaceOutcome {
    ReplaceOutcome::CopyOnly(PlatformError::ReplaceFailed)
}

pub fn copy_to_clipboard(_text: &str) -> bool {
    false
}

pub fn mouse_location() -> (f64, f64) {
    (0.0, 0.0)
}

pub fn frontmost_pid() -> Option<i32> {
    None
}

pub fn app_identity(_pid: i32) -> (String, String) {
    (String::new(), "this app".into())
}

pub fn selection_app_switched() {}
